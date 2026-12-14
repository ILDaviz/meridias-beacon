//! All 11 Fase 3 argument transformation/sanitization directives and their
//! deterministic recursive execution pipeline (`apply_arg_directives`).

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use apollo_compiler::ast;
use apollo_compiler::schema::InputObjectType;
use apollo_compiler::{Node, Schema};
use serde_json::{Map as JsonMap, Value as JsonValue};

use crate::ast::ASTHelper;
use crate::directives::contracts::{
    ArgDirective, ArgSanitizerDirective, ArgTransformerDirective, Directive, TransformArgsDirective,
};
use crate::directives::upload::UploadDirective;
use crate::error::{MeridiasBeaconError, Result};
use crate::execution::context::{GraphQLContext, UploadedPart};
use crate::scalars::UploadedFile;

/// `@trim` directive removing leading and trailing whitespace from strings.
#[derive(Debug, Clone, Copy, Default)]
pub struct TrimDirective;

impl TrimDirective {
    /// Recursively trims string values (including inside arrays and objects).
    #[must_use]
    pub fn apply(value: JsonValue) -> JsonValue {
        map_strings_recursive(value, |s| JsonValue::String(s.trim().to_owned()))
    }
}

impl Directive for TrimDirective {
    fn name(&self) -> &str {
        "trim"
    }

    fn definition(&self) -> &str {
        "directive @trim on ARGUMENT_DEFINITION | INPUT_FIELD_DEFINITION | FIELD_DEFINITION | INPUT_OBJECT"
    }
}

impl ArgDirective for TrimDirective {}

impl ArgTransformerDirective for TrimDirective {
    fn transform(&self, value: JsonValue) -> Result<JsonValue> {
        Ok(Self::apply(value))
    }
}

/// Supported sanitization modes for [`SanitizeDirective`].
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum SanitizeMode {
    /// Trim whitespace.
    #[default]
    Trim,
    /// Convert to lowercase (after trimming).
    Lowercase,
    /// Convert to uppercase (after trimming).
    Uppercase,
    /// Strip simple `<...>` HTML/XML tags and trim whitespace.
    StripTags,
    /// Collapse runs of whitespace into single spaces and trim.
    CollapseWhitespace,
    /// Custom/unknown mode name.
    Custom(String),
}

impl SanitizeMode {
    /// Parses a mode string from `@sanitize(mode: "...")`.
    #[must_use]
    pub fn parse(mode: &str) -> Self {
        match mode {
            "trim" => Self::Trim,
            "lowercase" => Self::Lowercase,
            "uppercase" => Self::Uppercase,
            "strip_tags" => Self::StripTags,
            "collapse_whitespace" => Self::CollapseWhitespace,
            other => Self::Custom(other.to_owned()),
        }
    }
}

/// `@sanitize(mode: String = "trim")` directive cleaning string argument values.
#[derive(Debug, Clone, Default)]
pub struct SanitizeDirective {
    /// Sanitization mode.
    pub mode: SanitizeMode,
}

impl SanitizeDirective {
    /// Builds a [`SanitizeDirective`] from an SDL `@sanitize` directive node.
    #[must_use]
    pub fn from_directive(directive: &ast::Directive) -> Self {
        let mode = ASTHelper::directive_arg_string(directive, "mode")
            .map_or(SanitizeMode::Trim, |m| SanitizeMode::parse(&m));
        Self { mode }
    }

    /// Sanitizes `value` recursively according to `self.mode`.
    pub fn apply(&self, value: JsonValue) -> Result<JsonValue> {
        match &self.mode {
            SanitizeMode::Trim => Ok(TrimDirective::apply(value)),
            SanitizeMode::Lowercase => Ok(map_strings_recursive(value, |s| {
                JsonValue::String(s.trim().to_lowercase())
            })),
            SanitizeMode::Uppercase => Ok(map_strings_recursive(value, |s| {
                JsonValue::String(s.trim().to_uppercase())
            })),
            SanitizeMode::StripTags => Ok(map_strings_recursive(value, |s| {
                JsonValue::String(strip_html_tags(&s).trim().to_owned())
            })),
            SanitizeMode::CollapseWhitespace => Ok(map_strings_recursive(value, |s| {
                let collapsed = s.split_whitespace().collect::<Vec<_>>().join(" ");
                JsonValue::String(collapsed)
            })),
            SanitizeMode::Custom(other) => Err(MeridiasBeaconError::directive(format!(
                "Unsupported @sanitize mode `{other}`"
            ))),
        }
    }
}

impl Directive for SanitizeDirective {
    fn name(&self) -> &str {
        "sanitize"
    }

    fn definition(&self) -> &str {
        r#"directive @sanitize(mode: String = "trim") on ARGUMENT_DEFINITION | INPUT_FIELD_DEFINITION | FIELD_DEFINITION | INPUT_OBJECT"#
    }
}

impl ArgDirective for SanitizeDirective {}

impl ArgSanitizerDirective for SanitizeDirective {
    fn sanitize(&self, value: JsonValue) -> Result<JsonValue> {
        self.apply(value)
    }
}

/// `@hash` directive hashing string values via `laravel::hash::make`.
#[derive(Debug, Clone, Copy, Default)]
pub struct HashDirective;

impl HashDirective {
    /// Hashes a string value (or strings inside an array) via `laravel::hash::make`.
    pub async fn apply(value: JsonValue) -> Result<JsonValue> {
        match value {
            JsonValue::Null => Ok(JsonValue::Null),
            JsonValue::String(plain) => {
                if laravel::context::Context::current().is_none() {
                    return Err(MeridiasBeaconError::definition(
                        "@hash requires an active Laravel application context (`laravel::hash::make`)",
                    ));
                }
                let hashed = laravel::hash::make(&plain)
                    .await
                    .map_err(|err| MeridiasBeaconError::internal(format!("Hashing failed: {err}")))?;
                Ok(JsonValue::String(hashed.into_string()))
            }
            JsonValue::Array(items) => {
                let mut out = Vec::with_capacity(items.len());
                for item in items {
                    out.push(Box::pin(Self::apply(item)).await?);
                }
                Ok(JsonValue::Array(out))
            }
            other => Ok(other),
        }
    }
}

impl Directive for HashDirective {
    fn name(&self) -> &str {
        "hash"
    }

    fn definition(&self) -> &str {
        "directive @hash on ARGUMENT_DEFINITION | INPUT_FIELD_DEFINITION"
    }
}

impl ArgDirective for HashDirective {}

/// `@convertEmptyStringsToNull` directive converting `""` into `null`.
#[derive(Debug, Clone, Copy, Default)]
pub struct ConvertEmptyStringsToNullDirective;

impl ConvertEmptyStringsToNullDirective {
    /// Converts empty strings (`""`) recursively into `JsonValue::Null`.
    #[must_use]
    pub fn apply(value: JsonValue) -> JsonValue {
        map_strings_recursive(value, |s| {
            if s.is_empty() {
                JsonValue::Null
            } else {
                JsonValue::String(s)
            }
        })
    }
}

impl Directive for ConvertEmptyStringsToNullDirective {
    fn name(&self) -> &str {
        "convertEmptyStringsToNull"
    }

    fn definition(&self) -> &str {
        "directive @convertEmptyStringsToNull on ARGUMENT_DEFINITION | INPUT_FIELD_DEFINITION | FIELD_DEFINITION | INPUT_OBJECT"
    }
}

impl ArgDirective for ConvertEmptyStringsToNullDirective {}

impl ArgTransformerDirective for ConvertEmptyStringsToNullDirective {
    fn transform(&self, value: JsonValue) -> Result<JsonValue> {
        Ok(Self::apply(value))
    }
}

/// `@rename(attribute: String!)` directive renaming an argument or input field key.
#[derive(Debug, Clone, Default)]
pub struct RenameDirective {
    /// Target Rust/column key name.
    pub attribute: String,
}

impl RenameDirective {
    /// Extracts [`RenameDirective`] from an AST `@rename` node.
    #[must_use]
    pub fn from_directive(directive: &ast::Directive) -> Option<Self> {
        ASTHelper::directive_arg_string(directive, "attribute")
            .map(|attribute| Self { attribute })
    }
}

impl Directive for RenameDirective {
    fn name(&self) -> &str {
        "rename"
    }

    fn definition(&self) -> &str {
        "directive @rename(attribute: String!) on FIELD_DEFINITION | ARGUMENT_DEFINITION | INPUT_FIELD_DEFINITION"
    }
}

impl ArgDirective for RenameDirective {}

/// `@renameArgs(case: String, map: String)` directive renaming keys of an argument map.
#[derive(Debug, Clone, Default)]
pub struct RenameArgsDirective {
    /// Optional case conversion (`"snake_case"` or `"camelCase"`).
    pub case: Option<String>,
    /// Explicit `from:to,foo:bar` key mapping.
    pub map: BTreeMap<String, String>,
}

impl RenameArgsDirective {
    /// Extracts [`RenameArgsDirective`] from an AST `@renameArgs` node.
    #[must_use]
    pub fn from_directive(directive: &ast::Directive) -> Self {
        let case = ASTHelper::directive_arg_string(directive, "case");
        let mut map = BTreeMap::new();
        if let Some(raw_map) = ASTHelper::directive_arg_string(directive, "map") {
            for pair in raw_map.split(',') {
                if let Some((from, to)) = pair.split_once(':') {
                    let from = from.trim();
                    let to = to.trim();
                    if !from.is_empty() && !to.is_empty() {
                        map.insert(from.to_owned(), to.to_owned());
                    }
                }
            }
        }
        Self { case, map }
    }

    /// Renames keys of `args` according to `self.map` and `self.case`.
    pub fn apply_map(&self, args: JsonMap<String, JsonValue>) -> Result<JsonMap<String, JsonValue>> {
        let mut out = JsonMap::new();
        for (key, value) in args {
            let renamed = if let Some(explicit) = self.map.get(&key) {
                explicit.clone()
            } else if let Some(case) = &self.case {
                match case.as_str() {
                    "snake_case" => to_snake_case(&key),
                    "camelCase" => to_camel_case(&key),
                    other => {
                        return Err(MeridiasBeaconError::directive(format!(
                            "Unsupported @renameArgs case `{other}`"
                        )));
                    }
                }
            } else {
                key
            };
            out.insert(renamed, value);
        }
        Ok(out)
    }
}

impl Directive for RenameArgsDirective {
    fn name(&self) -> &str {
        "renameArgs"
    }

    fn definition(&self) -> &str {
        "directive @renameArgs(case: String, map: String) on FIELD_DEFINITION | INPUT_OBJECT"
    }
}

impl TransformArgsDirective for RenameArgsDirective {
    fn transform_args(
        &self,
        args: BTreeMap<String, JsonValue>,
    ) -> Result<BTreeMap<String, JsonValue>> {
        let map: JsonMap<String, JsonValue> = args.into_iter().collect();
        Ok(self.apply_map(map)?.into_iter().collect())
    }
}

/// `@drop` directive excluding an argument or input field before resolution.
#[derive(Debug, Clone, Copy, Default)]
pub struct DropDirective;

impl Directive for DropDirective {
    fn name(&self) -> &str {
        "drop"
    }

    fn definition(&self) -> &str {
        "directive @drop on ARGUMENT_DEFINITION | INPUT_FIELD_DEFINITION"
    }
}

impl ArgDirective for DropDirective {}

/// `@dropArgs(names: [String!])` directive removing named arguments (or all if omitted).
#[derive(Debug, Clone, Default)]
pub struct DropArgsDirective {
    /// Specific argument names to drop (`None` drops all arguments in scope).
    pub names: Option<Vec<String>>,
}

impl DropArgsDirective {
    /// Extracts [`DropArgsDirective`] from an AST `@dropArgs` node.
    #[must_use]
    pub fn from_directive(directive: &ast::Directive) -> Self {
        Self {
            names: ASTHelper::directive_arg_string_list(directive, "names"),
        }
    }

    /// Removes dropped keys from `args`.
    pub fn apply_map(&self, mut args: JsonMap<String, JsonValue>) -> JsonMap<String, JsonValue> {
        match &self.names {
            Some(names) => {
                for name in names {
                    args.remove(name);
                }
            }
            None => args.clear(),
        }
        args
    }
}

impl Directive for DropArgsDirective {
    fn name(&self) -> &str {
        "dropArgs"
    }

    fn definition(&self) -> &str {
        "directive @dropArgs(names: [String!]) on FIELD_DEFINITION | INPUT_OBJECT"
    }
}

impl TransformArgsDirective for DropArgsDirective {
    fn transform_args(
        &self,
        args: BTreeMap<String, JsonValue>,
    ) -> Result<BTreeMap<String, JsonValue>> {
        let map: JsonMap<String, JsonValue> = args.into_iter().collect();
        Ok(self.apply_map(map).into_iter().collect())
    }
}

/// `@spread` directive flattening an input object argument's fields into its parent map.
#[derive(Debug, Clone, Copy, Default)]
pub struct SpreadDirective;

impl Directive for SpreadDirective {
    fn name(&self) -> &str {
        "spread"
    }

    fn definition(&self) -> &str {
        "directive @spread on ARGUMENT_DEFINITION | INPUT_FIELD_DEFINITION"
    }
}

impl ArgDirective for SpreadDirective {}

/// `@nest(into: String)` directive wrapping an argument under a sub-object key.
#[derive(Debug, Clone, Default)]
pub struct NestDirective {
    /// Target sub-object key to nest into (`None` defaults to nesting under the argument's own name).
    pub into: Option<String>,
}

impl NestDirective {
    /// Extracts [`NestDirective`] from an AST `@nest` node.
    #[must_use]
    pub fn from_directive(directive: &ast::Directive) -> Self {
        Self {
            into: ASTHelper::directive_arg_string(directive, "into"),
        }
    }
}

impl Directive for NestDirective {
    fn name(&self) -> &str {
        "nest"
    }

    fn definition(&self) -> &str {
        "directive @nest(into: String) on ARGUMENT_DEFINITION | INPUT_FIELD_DEFINITION"
    }
}

impl ArgDirective for NestDirective {}

/// `@inject(context: String!, name: String)` directive injecting values from `GraphQLContext`.
#[derive(Debug, Clone, Default)]
pub struct InjectDirective {
    /// Context key/path (e.g. `"user.id"`, `"user_id"`, `"request.method"`, or custom attribute).
    pub context_path: String,
    /// Destination argument key (`None` uses the final segment of `context_path`).
    pub name: Option<String>,
}

impl InjectDirective {
    /// Extracts [`InjectDirective`] from an AST `@inject` node.
    #[must_use]
    pub fn from_directive(directive: &ast::Directive) -> Option<Self> {
        let context_path = ASTHelper::directive_arg_string(directive, "context")?;
        let name = ASTHelper::directive_arg_string(directive, "name");
        Some(Self { context_path, name })
    }

    /// Resolves the target key name in the argument map.
    #[must_use]
    pub fn target_name(&self) -> &str {
        self.name.as_deref().unwrap_or_else(|| {
            self.context_path
                .rsplit('.')
                .next()
                .unwrap_or(&self.context_path)
        })
    }

    /// Extracts the requested value from `context` (returning `JsonValue::Null` if absent).
    #[must_use]
    pub fn resolve_from_context(&self, context: &dyn GraphQLContext) -> JsonValue {
        if let Some(attr) = context.attribute(&self.context_path) {
            return attr.clone();
        }
        match self.context_path.as_str() {
            "user.id" | "user_id" => context
                .user_id()
                .map_or(JsonValue::Null, |id| JsonValue::String(id.to_owned())),
            "request.method" => context
                .request_method()
                .map_or(JsonValue::Null, |m| JsonValue::String(m.to_owned())),
            "request.uri" => context
                .request_uri()
                .map_or(JsonValue::Null, |u| JsonValue::String(u.to_owned())),
            other => {
                if let Some((head, tail)) = other.split_once('.')
                    && let Some(JsonValue::Object(map)) = context.attribute(head)
                    && let Some(nested) = lookup_dot_path(map, tail)
                {
                    return nested.clone();
                }
                JsonValue::Null
            }
        }
    }
}

impl Directive for InjectDirective {
    fn name(&self) -> &str {
        "inject"
    }

    fn definition(&self) -> &str {
        "directive @inject(context: String!, name: String) repeatable on FIELD_DEFINITION"
    }
}

/// Execution environment passed to [`apply_arg_directives`].
#[derive(Debug, Clone)]
pub struct ArgPipelineContext<'a> {
    /// Schema used to inspect nested `InputObjectType` definitions.
    pub schema: &'a Schema,
    /// Optional execution context used by `@inject`.
    pub context: Option<&'a dyn GraphQLContext>,
    /// Multipart uploaded parts used by `@upload`.
    pub uploads: &'a BTreeMap<String, UploadedPart>,
    /// Optional local directory root override for `@upload` (testing / standalone usage).
    pub upload_local_root: Option<&'a Path>,
    /// Variable path prefix for matching multipart uploads (defaults to `"variables"`).
    pub variable_path_prefix: String,
}

impl<'a> ArgPipelineContext<'a> {
    /// Creates a new [`ArgPipelineContext`] for `schema` and `uploads`.
    #[must_use]
    pub fn new(schema: &'a Schema, uploads: &'a BTreeMap<String, UploadedPart>) -> Self {
        Self {
            schema,
            context: None,
            uploads,
            upload_local_root: None,
            variable_path_prefix: "variables".to_owned(),
        }
    }

    /// Attaches an execution [`GraphQLContext`] for `@inject`.
    #[must_use]
    pub fn with_context(mut self, context: &'a dyn GraphQLContext) -> Self {
        self.context = Some(context);
        self
    }

    /// Configures a local filesystem root override for `@upload`.
    #[must_use]
    pub fn with_upload_local_root(mut self, root: &'a Path) -> Self {
        self.upload_local_root = Some(root);
        self
    }
}

#[derive(Clone, Default)]
struct InheritedCleaning {
    convert_empty: bool,
    trim: bool,
    sanitizers: Vec<SanitizeDirective>,
}

/// Applies all Fase 3 argument directives deterministically across `args`, nested input
/// objects, and lists in canonical order:
/// `@inject` -> `@convertEmptyStringsToNull` -> `@trim`/`@sanitize` -> `@upload` ->
/// `@hash` -> `@rename`/`@renameArgs` -> `@spread`/`@nest` -> `@drop`/`@dropArgs`.
pub async fn apply_arg_directives(
    mut args: JsonMap<String, JsonValue>,
    arg_defs: &[Node<ast::InputValueDefinition>],
    field_directives: &[Node<ast::Directive>],
    ctx: &ArgPipelineContext<'_>,
) -> Result<JsonMap<String, JsonValue>> {
    // 1. @inject (field-level repeatable directives) - captured and re-applied after
    //    `@spread`/`@rename` so client arguments can never overwrite server-injected values.
    let mut injected_entries: Vec<(String, JsonValue)> = Vec::new();
    if let Some(gql_ctx) = ctx.context {
        for dir in ASTHelper::find_directives(field_directives, "inject") {
            if let Some(inject) = InjectDirective::from_directive(dir) {
                let target = inject.target_name().to_owned();
                let mut injected = inject.resolve_from_context(gql_ctx);
                if matches!(inject.context_path.as_str(), "user.id" | "user_id") {
                    let target_ty = resolve_injected_target_type_name(ctx.schema, arg_defs, None, &target);
                    injected = coerce_injected_scalar_value(injected, target_ty.as_deref());
                }
                args.insert(target.clone(), injected.clone());
                injected_entries.push((target, injected));
            }
        }
    }

    let inherited = collect_cleaning(field_directives);

    let arg_refs: Vec<(&str, &ast::Type, &[Node<ast::Directive>])> = arg_defs
        .iter()
        .map(|d| (d.name.as_str(), &*d.ty, d.directives.as_slice()))
        .collect();

    let mut transformed = apply_scope_directives(
        args,
        &arg_refs,
        field_directives,
        &inherited,
        ctx,
        &ctx.variable_path_prefix,
    )
    .await?;

    for (target, value) in injected_entries {
        if !value.is_null() {
            transformed.insert(target, value);
        } else {
            transformed.entry(target).or_insert(value);
        }
    }

    Ok(transformed)
}

async fn apply_scope_directives(
    mut map: JsonMap<String, JsonValue>,
    field_defs: &[(&str, &ast::Type, &[Node<ast::Directive>])],
    container_directives: &[Node<ast::Directive>],
    parent_inherited: &InheritedCleaning,
    ctx: &ArgPipelineContext<'_>,
    path_prefix: &str,
) -> Result<JsonMap<String, JsonValue>> {
    let local_cleaning = merge_cleaning(parent_inherited, container_directives);
    let def_by_name: BTreeMap<&str, (&ast::Type, &[Node<ast::Directive>])> = field_defs
        .iter()
        .map(|(name, ty, dirs)| (*name, (*ty, *dirs)))
        .collect();

    // First process nested input objects / lists and per-field value transforms
    let keys: Vec<String> = map.keys().cloned().collect();
    let mut dropped_keys: BTreeSet<String> = BTreeSet::new();
    let mut renames: Vec<(String, String)> = Vec::new();
    let mut spreads: Vec<String> = Vec::new();
    let mut nests: Vec<(String, String)> = Vec::new();

    for key in keys {
        let Some(mut val) = map.remove(&key) else {
            continue;
        };
        let item_path = if path_prefix.is_empty() {
            key.clone()
        } else {
            format!("{path_prefix}.{key}")
        };

        let (ty_opt, dirs): (Option<&ast::Type>, &[Node<ast::Directive>]) = def_by_name
            .get(key.as_str())
            .map_or((None, &[][..]), |(ty, dirs)| (Some(*ty), *dirs));

        // Recurse into nested InputObject / List<InputObject>
        if let Some(ty) = ty_opt {
            let named = ASTHelper::unwrap_named_type(ty);
            if let Some(input_obj) = ctx.schema.get_input_object(named) {
                val = Box::pin(apply_nested_input_value(
                    val,
                    input_obj,
                    &local_cleaning,
                    ctx,
                    &item_path,
                ))
                .await?;
            }
        }

        let item_cleaning = merge_cleaning(&local_cleaning, dirs);

        // 2. @convertEmptyStringsToNull
        if item_cleaning.convert_empty {
            val = ConvertEmptyStringsToNullDirective::apply(val);
        }

        // 3. @trim / @sanitize
        if item_cleaning.trim {
            val = TrimDirective::apply(val);
        }
        for sanitizer in &item_cleaning.sanitizers {
            val = sanitizer.apply(val)?;
        }

        // 4. @upload
        if let Some(upload_dir) = ASTHelper::find_directive(dirs, "upload") {
            let mut directive = UploadDirective::from_directive(upload_dir);
            if let Some(root) = ctx.upload_local_root {
                directive = directive.with_local_root(root);
            }
            val = apply_upload_value(val, &directive, ctx.uploads, &item_path).await?;
        }

        // 5. @hash
        if ASTHelper::has_directive(dirs, "hash") {
            val = HashDirective::apply(val).await?;
        }

        // Track structural transformations for steps 6, 7, 8
        if ASTHelper::has_directive(dirs, "drop") {
            dropped_keys.insert(key.clone());
        }
        if let Some(rename_dir) = ASTHelper::find_directive(dirs, "rename")
            && let Some(rename) = RenameDirective::from_directive(rename_dir)
        {
            renames.push((key.clone(), rename.attribute));
        }
        if ASTHelper::has_directive(dirs, "spread") {
            spreads.push(key.clone());
        }
        if let Some(nest_dir) = ASTHelper::find_directive(dirs, "nest") {
            let nest = NestDirective::from_directive(nest_dir);
            let target = nest.into.unwrap_or_else(|| key.clone());
            nests.push((key.clone(), target));
        }

        map.insert(key, val);
    }

    // 6. @rename & @renameArgs
    for (from, to) in renames {
        if let Some(v) = map.remove(&from) {
            map.insert(to, v);
        }
    }
    for dir in ASTHelper::find_directives(container_directives, "renameArgs") {
        let rename_args = RenameArgsDirective::from_directive(dir);
        map = rename_args.apply_map(map)?;
    }

    // 7. @spread & @nest
    for spread_key in spreads {
        if let Some(val) = map.remove(&spread_key) {
            if let JsonValue::Object(inner) = val {
                for (k, v) in inner {
                    map.insert(k, v);
                }
            } else if !val.is_null() {
                map.insert(spread_key, val);
            }
        }
    }
    for (src_key, target_key) in nests {
        if let Some(val) = map.remove(&src_key) {
            let entry = map
                .entry(target_key)
                .or_insert_with(|| JsonValue::Object(JsonMap::new()));
            if let JsonValue::Object(obj) = entry {
                obj.insert(src_key, val);
            }
        }
    }

    // 8. @drop & @dropArgs
    for key in dropped_keys {
        map.remove(&key);
    }
    for dir in ASTHelper::find_directives(container_directives, "dropArgs") {
        let drop_args = DropArgsDirective::from_directive(dir);
        map = drop_args.apply_map(map);
    }

    Ok(map)
}

async fn apply_nested_input_value(
    value: JsonValue,
    input_obj: &Node<InputObjectType>,
    inherited: &InheritedCleaning,
    ctx: &ArgPipelineContext<'_>,
    path_prefix: &str,
) -> Result<JsonValue> {
    match value {
        JsonValue::Object(obj) => {
            let field_refs: Vec<(&str, &ast::Type, &[Node<ast::Directive>])> = input_obj
                .fields
                .iter()
                .map(|(name, field)| (name.as_str(), &*field.ty, field.directives.as_slice()))
                .collect();
            let obj_directives: Vec<Node<ast::Directive>> = input_obj
                .directives
                .iter()
                .map(|c| c.node.clone())
                .collect();
            let transformed = apply_scope_directives(
                obj,
                &field_refs,
                &obj_directives,
                inherited,
                ctx,
                path_prefix,
            )
            .await?;
            Ok(JsonValue::Object(transformed))
        }
        JsonValue::Array(items) => {
            let mut out = Vec::with_capacity(items.len());
            for (idx, item) in items.into_iter().enumerate() {
                let elem_path = format!("{path_prefix}.{idx}");
                out.push(
                    Box::pin(apply_nested_input_value(
                        item,
                        input_obj,
                        inherited,
                        ctx,
                        &elem_path,
                    ))
                    .await?,
                );
            }
            Ok(JsonValue::Array(out))
        }
        other => Ok(other),
    }
}

async fn apply_upload_value(
    value: JsonValue,
    directive: &UploadDirective,
    uploads: &BTreeMap<String, UploadedPart>,
    fallback_path: &str,
) -> Result<JsonValue> {
    match value {
        JsonValue::Null => Ok(JsonValue::Null),
        JsonValue::Array(items) => {
            let mut out = Vec::with_capacity(items.len());
            for (idx, item) in items.into_iter().enumerate() {
                let elem_path = format!("{fallback_path}.{idx}");
                out.push(
                    Box::pin(apply_upload_value(item, directive, uploads, &elem_path)).await?,
                );
            }
            Ok(JsonValue::Array(out))
        }
        JsonValue::Object(_) => {
            let file = UploadedFile::from_json_and_uploads(&value, uploads)?;
            let stored_path = directive.store_upload(&file).await?;
            Ok(JsonValue::String(stored_path))
        }
        other => {
            if let Some(part) = uploads.get(fallback_path) {
                let file = UploadedFile::from_part(fallback_path, part);
                let stored_path = directive.store_upload(&file).await?;
                Ok(JsonValue::String(stored_path))
            } else {
                Ok(other)
            }
        }
    }
}

fn collect_cleaning(directives: &[Node<ast::Directive>]) -> InheritedCleaning {
    let mut state = InheritedCleaning::default();
    if ASTHelper::has_directive(directives, "convertEmptyStringsToNull") {
        state.convert_empty = true;
    }
    if ASTHelper::has_directive(directives, "trim") {
        state.trim = true;
    }
    for dir in ASTHelper::find_directives(directives, "sanitize") {
        state.sanitizers.push(SanitizeDirective::from_directive(dir));
    }
    state
}

fn merge_cleaning(
    parent: &InheritedCleaning,
    directives: &[Node<ast::Directive>],
) -> InheritedCleaning {
    let local = collect_cleaning(directives);
    let mut sanitizers = parent.sanitizers.clone();
    sanitizers.extend(local.sanitizers);
    InheritedCleaning {
        convert_empty: parent.convert_empty || local.convert_empty,
        trim: parent.trim || local.trim,
        sanitizers,
    }
}

fn map_strings_recursive<F>(value: JsonValue, f: F) -> JsonValue
where
    F: Fn(String) -> JsonValue + Copy,
{
    match value {
        JsonValue::String(s) => f(s),
        JsonValue::Array(items) => {
            JsonValue::Array(items.into_iter().map(|v| map_strings_recursive(v, f)).collect())
        }
        JsonValue::Object(map) => JsonValue::Object(
            map.into_iter()
                .map(|(k, v)| (k, map_strings_recursive(v, f)))
                .collect(),
        ),
        other => other,
    }
}

fn strip_html_tags(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut in_tag = false;
    for ch in input.chars() {
        match ch {
            '<' => in_tag = true,
            '>' => in_tag = false,
            _ if !in_tag => out.push(ch),
            _ => {}
        }
    }
    out
}

fn lookup_dot_path<'a>(
    mut map: &'a JsonMap<String, JsonValue>,
    path: &str,
) -> Option<&'a JsonValue> {
    let mut segments = path.split('.');
    let first = segments.next()?;
    let mut current = map.get(first)?;
    for seg in segments {
        map = current.as_object()?;
        current = map.get(seg)?;
    }
    Some(current)
}

pub(crate) fn resolve_injected_target_type_name(
    schema: &Schema,
    arg_defs: &[Node<ast::InputValueDefinition>],
    return_type_name: Option<&str>,
    target: &str,
) -> Option<String> {
    if let Some(arg) = arg_defs.iter().find(|a| a.name.as_str() == target) {
        return Some(ASTHelper::unwrap_named_type(&arg.ty).to_owned());
    }
    for arg in arg_defs {
        if ASTHelper::has_directive(&arg.directives, "spread")
            && let Some(input_obj) = schema.get_input_object(ASTHelper::unwrap_named_type(&arg.ty))
            && let Some(field) = input_obj.fields.get(target)
        {
            return Some(ASTHelper::unwrap_named_type(&field.ty).to_owned());
        }
    }
    if let Some(ret_ty) = return_type_name
        && let Some(apollo_compiler::schema::ExtendedType::Object(obj)) = schema.types.get(ret_ty)
        && let Some(field) = obj.fields.get(target)
    {
        return Some(field.ty.inner_named_type().as_str().to_owned());
    }
    None
}

pub(crate) fn coerce_injected_scalar_value(
    value: JsonValue,
    target_graphql_type: Option<&str>,
) -> JsonValue {
    let JsonValue::String(ref raw) = value else {
        return value;
    };
    let should_try_int = matches!(target_graphql_type, Some("Int") | None);
    if should_try_int
        && let Ok(parsed) = raw.parse::<i64>()
        && parsed.to_string() == *raw
    {
        return JsonValue::from(parsed);
    }
    value
}

fn to_snake_case(input: &str) -> String {
    let mut out = String::with_capacity(input.len() + 4);
    for (idx, ch) in input.chars().enumerate() {
        if ch.is_uppercase() {
            if idx > 0 && !out.ends_with('_') {
                out.push('_');
            }
            for lower in ch.to_lowercase() {
                out.push(lower);
            }
        } else {
            out.push(ch);
        }
    }
    out
}

fn to_camel_case(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut capitalize_next = false;
    for ch in input.chars() {
        if ch == '_' {
            if !out.is_empty() {
                capitalize_next = true;
            }
        } else if capitalize_next {
            for upper in ch.to_uppercase() {
                out.push(upper);
            }
            capitalize_next = false;
        } else {
            out.push(ch);
        }
    }
    out
}
