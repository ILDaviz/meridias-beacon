//! Built-in caching directives: `@cache`, `@cacheKey`, and `@clearCache`.

use std::collections::{BTreeMap, BTreeSet};
use std::time::Duration;

use apollo_compiler::Schema;
use apollo_compiler::ast;
use apollo_compiler::schema::{Component, ExtendedType};
use serde_json::Value as JsonValue;

use crate::ast::ASTHelper;
use crate::directives::Directive;
use crate::error::{MeridiasBeaconError, Result};
use crate::execution::ResolvedValue;

use super::key_and_tags::CacheKeyAndTags;
use super::query_cache::QueryCache;

/// SDL definition of `@cache`.
pub const CACHE_DIRECTIVE_SDL: &str = "directive @cache(maxAge: Int, private: Boolean = false, tags: [String!]) on FIELD_DEFINITION";

/// SDL definition of `@cacheKey`.
pub const CACHE_KEY_DIRECTIVE_SDL: &str = "directive @cacheKey on FIELD_DEFINITION";

/// SDL definition of `@clearCache`.
pub const CLEAR_CACHE_DIRECTIVE_SDL: &str = "directive @clearCache(type: String!, idSource: CacheClearIdSource, field: String, tags: [String!]) repeatable on FIELD_DEFINITION";

/// Parsed `@cache(maxAge, private, tags)` directive descriptor.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CacheDirective {
    /// Optional time-to-live in seconds (`None` caches indefinitely or uses `QueryCacheConfig::ttl`).
    pub max_age: Option<u64>,
    /// Whether cache entries are isolated per authenticated user (`true`) or shared (`false`).
    pub private: bool,
    /// Additional explicit cache tags attached to entries written by this field.
    pub tags: Vec<String>,
}

impl CacheDirective {
    /// Parses a `@cache` directive application from the schema AST.
    pub fn from_ast(directive: &ast::Directive) -> Result<Self> {
        let mut out = Self::default();

        for arg in &directive.arguments {
            match arg.name.as_str() {
                "maxAge" => match arg.value.as_ref() {
                    ast::Value::Int(i) => {
                        let parsed = i.as_str().parse::<i64>().map_err(|err| {
                            MeridiasBeaconError::directive(format!(
                                "invalid @cache(maxAge) `{}`: {err}",
                                i.as_str()
                            ))
                        })?;
                        if parsed < 0 {
                            return Err(MeridiasBeaconError::directive(
                                "@cache(maxAge) must be non-negative",
                            ));
                        }
                        out.max_age = Some(u64::try_from(parsed).unwrap_or(u64::MAX));
                    }
                    ast::Value::Null => {}
                    other => {
                        return Err(MeridiasBeaconError::directive(format!(
                            "@cache(maxAge) expects an Int, got {other:?}"
                        )));
                    }
                },
                "private" => match arg.value.as_ref() {
                    ast::Value::Boolean(b) => out.private = *b,
                    ast::Value::Null => {}
                    other => {
                        return Err(MeridiasBeaconError::directive(format!(
                            "@cache(private) expects a Boolean, got {other:?}"
                        )));
                    }
                },
                "tags" => match arg.value.as_ref() {
                    ast::Value::List(items) => {
                        let mut tags = Vec::with_capacity(items.len());
                        for item in items {
                            let s = item.as_str().ok_or_else(|| {
                                MeridiasBeaconError::directive(
                                    "@cache(tags) elements must be non-empty strings",
                                )
                            })?;
                            if s.is_empty() {
                                return Err(MeridiasBeaconError::directive(
                                    "@cache(tags) entries must not be empty",
                                ));
                            }
                            tags.push(s.to_owned());
                        }
                        out.tags = tags;
                    }
                    ast::Value::Null => {}
                    other => {
                        return Err(MeridiasBeaconError::directive(format!(
                            "@cache(tags) expects a list of strings, got {other:?}"
                        )));
                    }
                },
                _ => {}
            }
        }

        Ok(out)
    }

    /// Extracts `@cache` from an SDL field definition if present.
    pub fn from_field(field: &ast::FieldDefinition) -> Result<Option<Self>> {
        match ASTHelper::find_directive(&field.directives, "cache") {
            Some(dir) => Self::from_ast(dir).map(Some),
            None => Ok(None),
        }
    }

    /// Returns the explicit TTL [`Duration`] configured by `maxAge`, if any.
    #[must_use]
    pub fn ttl(&self) -> Option<Duration> {
        self.max_age.map(Duration::from_secs)
    }
}

impl Directive for CacheDirective {
    fn name(&self) -> &str {
        "cache"
    }

    fn definition(&self) -> &str {
        CACHE_DIRECTIVE_SDL
    }
}

/// Marker directive `@cacheKey` designating which field on a GraphQL object type
/// uniquely identifies parent instances for nested field caching.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct CacheKeyDirective;

impl Directive for CacheKeyDirective {
    fn name(&self) -> &str {
        "cacheKey"
    }

    fn definition(&self) -> &str {
        CACHE_KEY_DIRECTIVE_SDL
    }
}

/// Finds the field name annotated with `@cacheKey` on `parent_type` in `schema`,
/// returning `(graphql_field_name, rust_attribute_name)` (honoring `@rename`).
#[must_use]
pub fn find_cache_key_field(schema: &Schema, parent_type: &str) -> Option<(String, String)> {
    let fields: &apollo_compiler::collections::IndexMap<
        apollo_compiler::Name,
        Component<ast::FieldDefinition>,
    > = match schema.types.get(parent_type)? {
        ExtendedType::Object(obj) => &obj.fields,
        ExtendedType::Interface(iface) => &iface.fields,
        _ => return None,
    };

    for (field_name, field_def) in fields {
        if ASTHelper::has_directive(&field_def.directives, "cacheKey") {
            let rust_attr = ASTHelper::find_directive(&field_def.directives, "rename")
                .and_then(|dir| ASTHelper::directive_arg_string(dir, "attribute"))
                .unwrap_or_else(|| field_name.as_str().to_owned());
            return Some((field_name.as_str().to_owned(), rust_attr));
        }
    }
    None
}

/// Extracts the parent object's cache key identifier from `parent_value` by inspecting
/// `@cacheKey` on `parent_type` in `schema`.
///
/// Returns `None` when `parent_type` has no `@cacheKey` field, when `parent_value` is
/// empty/null, or when the key field resolves to `null`.
#[must_use]
pub fn extract_parent_cache_key(
    schema: &Schema,
    parent_type: &str,
    parent_value: &ResolvedValue,
) -> Option<String> {
    let (graphql_field, rust_attr) = find_cache_key_field(schema, parent_type)?;
    let resolved = match parent_value {
        ResolvedValue::Object(obj) => obj.resolve_field(&rust_attr).ok().flatten()?,
        ResolvedValue::Map(map) => map
            .get(&rust_attr)
            .or_else(|| map.get(&graphql_field))
            .cloned()?,
        _ => return None,
    };

    resolved_value_to_key_string(&resolved)
}

/// Target record ID source for `@clearCache(idSource: ...)`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CacheClearIdSource {
    /// Read the target record ID from a field argument (supports dotted paths like `"input.id"`).
    pub argument: Option<String>,
    /// Read the target record ID from a field on the resolved mutation result (supports dotted paths).
    pub field: Option<String>,
}

/// Parsed `@clearCache(type, idSource, field, tags)` directive descriptor.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClearCacheDirective {
    /// GraphQL type name whose cached entries should be invalidated.
    pub target_type: String,
    /// Optional ID source specifying a concrete record ID to invalidate.
    pub id_source: Option<CacheClearIdSource>,
    /// Optional specific field name on `target_type` to invalidate.
    pub field: Option<String>,
    /// Optional explicit custom cache tags to flush.
    pub tags: Vec<String>,
}

impl ClearCacheDirective {
    /// Parses a `@clearCache` directive application from the schema AST.
    pub fn from_ast(directive: &ast::Directive) -> Result<Self> {
        let mut target_type: Option<String> = None;
        let mut id_source: Option<CacheClearIdSource> = None;
        let mut field: Option<String> = None;
        let mut tags: Vec<String> = Vec::new();

        for arg in &directive.arguments {
            match arg.name.as_str() {
                "type" => match arg.value.as_ref() {
                    ast::Value::String(s) if !s.is_empty() => target_type = Some(s.clone()),
                    _ => {
                        return Err(MeridiasBeaconError::directive(
                            "@clearCache(type) must be a non-empty String",
                        ));
                    }
                },
                "idSource" => match arg.value.as_ref() {
                    ast::Value::Object(entries) => {
                        let mut parsed = CacheClearIdSource::default();
                        for (k, v) in entries {
                            match k.as_str() {
                                "argument" => match v.as_ref() {
                                    ast::Value::String(s) if !s.is_empty() => {
                                        parsed.argument = Some(s.clone());
                                    }
                                    ast::Value::Null => {}
                                    _ => {
                                        return Err(MeridiasBeaconError::directive(
                                            "@clearCache(idSource.argument) must be a non-empty String",
                                        ));
                                    }
                                },
                                "field" => match v.as_ref() {
                                    ast::Value::String(s) if !s.is_empty() => {
                                        parsed.field = Some(s.clone());
                                    }
                                    ast::Value::Null => {}
                                    _ => {
                                        return Err(MeridiasBeaconError::directive(
                                            "@clearCache(idSource.field) must be a non-empty String",
                                        ));
                                    }
                                },
                                _ => {}
                            }
                        }
                        if parsed.argument.is_none() && parsed.field.is_none() {
                            return Err(MeridiasBeaconError::directive(
                                "@clearCache(idSource) must specify either `argument` or `field`",
                            ));
                        }
                        if parsed.argument.is_some() && parsed.field.is_some() {
                            return Err(MeridiasBeaconError::directive(
                                "@clearCache(idSource) cannot specify both `argument` and `field`",
                            ));
                        }
                        id_source = Some(parsed);
                    }
                    ast::Value::Null => {}
                    other => {
                        return Err(MeridiasBeaconError::directive(format!(
                            "@clearCache(idSource) expects a CacheClearIdSource input object, got {other:?}"
                        )));
                    }
                },
                "field" => match arg.value.as_ref() {
                    ast::Value::String(s) if !s.is_empty() => field = Some(s.clone()),
                    ast::Value::Null => {}
                    _ => {
                        return Err(MeridiasBeaconError::directive(
                            "@clearCache(field) must be a non-empty String",
                        ));
                    }
                },
                "tags" => match arg.value.as_ref() {
                    ast::Value::List(items) => {
                        for item in items {
                            let s = item.as_str().ok_or_else(|| {
                                MeridiasBeaconError::directive(
                                    "@clearCache(tags) elements must be non-empty strings",
                                )
                            })?;
                            if s.is_empty() {
                                return Err(MeridiasBeaconError::directive(
                                    "@clearCache(tags) entries must not be empty",
                                ));
                            }
                            tags.push(s.to_owned());
                        }
                    }
                    ast::Value::Null => {}
                    other => {
                        return Err(MeridiasBeaconError::directive(format!(
                            "@clearCache(tags) expects a list of strings, got {other:?}"
                        )));
                    }
                },
                _ => {}
            }
        }

        let target_type = target_type.ok_or_else(|| {
            MeridiasBeaconError::directive("@clearCache requires a non-empty `type` argument")
        })?;

        Ok(Self {
            target_type,
            id_source,
            field,
            tags,
        })
    }

    /// Extracts all repeatable `@clearCache` directives from an SDL field definition.
    pub fn from_field(field: &ast::FieldDefinition) -> Result<Vec<Self>> {
        ASTHelper::find_directives(&field.directives, "clearCache")
            .into_iter()
            .map(|dir| Self::from_ast(dir))
            .collect()
    }

    /// Resolves the target record ID from `args` or `result` according to `idSource`.
    #[must_use]
    pub fn resolve_id(
        &self,
        args: &BTreeMap<String, JsonValue>,
        result: &ResolvedValue,
    ) -> Option<String> {
        let source = self.id_source.as_ref()?;
        if let Some(arg_path) = &source.argument {
            return lookup_json_path_in_map(args, arg_path).and_then(json_value_to_key_string);
        }
        if let Some(field_path) = &source.field {
            return lookup_resolved_path(result, field_path)
                .and_then(|val| resolved_value_to_key_string(&val));
        }
        None
    }

    /// Computes all cache tags that should be flushed for this `@clearCache` directive.
    ///
    /// - When `idSource` is present and resolves to `Some(id)`: flushes `field_tag(type, Some(id), field)`
    ///   if `field` is specified, or `parent_tag(type, Some(id))` otherwise.
    /// - When `idSource` is absent: flushes `field_tag(type, None, field)` if `field` is specified,
    ///   or `parent_tag(type, None)` otherwise.
    /// - Always includes any explicit custom `tags`.
    #[must_use]
    pub fn tags_to_flush(
        &self,
        generator: &dyn CacheKeyAndTags,
        args: &BTreeMap<String, JsonValue>,
        result: &ResolvedValue,
    ) -> Vec<String> {
        let mut out = BTreeSet::new();

        if self.id_source.is_some() {
            if let Some(id) = self.resolve_id(args, result) {
                match &self.field {
                    Some(field) => {
                        out.insert(generator.field_tag(&self.target_type, Some(&id), field));
                    }
                    None => {
                        out.insert(generator.parent_tag(&self.target_type, Some(&id)));
                    }
                }
            }
        } else {
            match &self.field {
                Some(field) => {
                    out.insert(generator.field_tag(&self.target_type, None, field));
                }
                None => {
                    out.insert(generator.parent_tag(&self.target_type, None));
                }
            }
        }

        for tag in &self.tags {
            if !tag.is_empty() {
                out.insert(tag.clone());
            }
        }

        out.into_iter().collect()
    }

    /// Computes invalidation tags and flushes matching entries from `cache`.
    pub async fn invalidate(
        &self,
        cache: &QueryCache,
        generator: &dyn CacheKeyAndTags,
        args: &BTreeMap<String, JsonValue>,
        result: &ResolvedValue,
    ) -> Result<usize> {
        self.invalidate_with_strict(cache, generator, args, result, false)
            .await
    }

    pub(crate) async fn invalidate_with_strict(
        &self,
        cache: &QueryCache,
        generator: &dyn CacheKeyAndTags,
        args: &BTreeMap<String, JsonValue>,
        result: &ResolvedValue,
        strict_override: bool,
    ) -> Result<usize> {
        let tags = self.tags_to_flush(generator, args, result);
        cache.flush_tags_with_strict(&tags, strict_override).await
    }
}

impl Directive for ClearCacheDirective {
    fn name(&self) -> &str {
        "clearCache"
    }

    fn definition(&self) -> &str {
        CLEAR_CACHE_DIRECTIVE_SDL
    }
}

fn resolved_value_to_key_string(value: &ResolvedValue) -> Option<String> {
    match value {
        ResolvedValue::Scalar(json) => json_value_to_key_string(json),
        _ => None,
    }
}

fn json_value_to_key_string(value: &JsonValue) -> Option<String> {
    match value {
        JsonValue::String(s) if !s.is_empty() => Some(s.clone()),
        JsonValue::Number(n) => Some(n.to_string()),
        JsonValue::Bool(b) => Some(b.to_string()),
        _ => None,
    }
}

fn lookup_json_path_in_map<'a>(
    map: &'a BTreeMap<String, JsonValue>,
    path: &str,
) -> Option<&'a JsonValue> {
    let mut segments = path.split('.');
    let first = segments.next()?;
    let mut current = map.get(first)?;
    for segment in segments {
        current = current.as_object()?.get(segment)?;
    }
    Some(current)
}

fn lookup_resolved_path(root: &ResolvedValue, path: &str) -> Option<ResolvedValue> {
    let mut current = root.clone();
    for segment in path.split('.') {
        current = match current {
            ResolvedValue::Object(obj) => obj.resolve_field(segment).ok().flatten()?,
            ResolvedValue::Map(map) => map.get(segment).cloned()?,
            _ => return None,
        };
    }
    Some(current)
}
