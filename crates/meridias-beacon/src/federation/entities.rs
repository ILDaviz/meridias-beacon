//! Batched and single-entity resolvers for Apollo Federation `_entities(representations: [_Any!]!)`.

use std::collections::BTreeMap;
use std::fmt;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use apollo_compiler::Schema;
use apollo_compiler::schema::ExtendedType;
use async_trait::async_trait;
use serde_json::{Map as JsonMap, Value as JsonValue};

use crate::error::{MeridiasBeaconError, Result};
#[cfg(feature = "database")]
use crate::execution::directive_string_arg;
use crate::execution::{GraphQLContext, ResolvedValue};

#[cfg(feature = "database")]
use crate::orm::{ErasedModel, ModelFilter, ModelRegistry, QuerySpec};

#[cfg(feature = "database")]
use super::helper::FederationHelper;

/// Boxed future returned by entity resolver callbacks.
pub type BoxEntityFuture<'a> = Pin<Box<dyn Future<Output = Result<ResolvedValue>> + Send + 'a>>;

/// Boxed future returned by batched entity resolver callbacks.
pub type BoxBatchedEntityFuture<'a> =
    Pin<Box<dyn Future<Output = Result<Vec<ResolvedValue>>> + Send + 'a>>;

/// Single-entity resolver trait for a federated GraphQL type (`@key`).
#[async_trait]
pub trait EntityResolver: Send + Sync + fmt::Debug {
    /// Resolves a single representation object (containing `__typename` and `@key` fields)
    /// into a [`ResolvedValue`] (`Object`, `Map`, or `Null` when missing).
    async fn resolve_entity(
        &self,
        representation: &JsonMap<String, JsonValue>,
        context: &dyn GraphQLContext,
    ) -> Result<ResolvedValue>;
}

/// Batched entity resolver trait receiving all representations of one `__typename` in a
/// single invocation (preventing N+1 lookups).
///
/// Implementations MUST return one [`ResolvedValue`] per input representation in the exact
/// same order (using [`ResolvedValue::Null`] for entities that do not exist).
#[async_trait]
pub trait BatchedEntityResolver: Send + Sync + fmt::Debug {
    /// Resolves a batch of representations for the same `__typename` in input order.
    async fn resolve_entities(
        &self,
        representations: &[JsonMap<String, JsonValue>],
        context: &dyn GraphQLContext,
    ) -> Result<Vec<ResolvedValue>>;
}

/// Type-erased single-entity async resolver closure.
pub type SingleEntityResolverFn = Arc<
    dyn Fn(JsonMap<String, JsonValue>, Arc<dyn GraphQLContext>) -> BoxEntityFuture<'static>
        + Send
        + Sync
        + 'static,
>;

/// Type-erased batched entity async resolver closure.
pub type BatchedEntityResolverFn = Arc<
    dyn Fn(
            Vec<JsonMap<String, JsonValue>>,
            Arc<dyn GraphQLContext>,
        ) -> BoxBatchedEntityFuture<'static>
        + Send
        + Sync
        + 'static,
>;

#[derive(Clone)]
enum RegisteredEntityResolver {
    SingleTrait(Arc<dyn EntityResolver>),
    SingleFn(SingleEntityResolverFn),
    BatchedTrait(Arc<dyn BatchedEntityResolver>),
    BatchedFn(BatchedEntityResolverFn),
}

impl fmt::Debug for RegisteredEntityResolver {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::SingleTrait(inner) => f.debug_tuple("SingleTrait").field(inner).finish(),
            Self::SingleFn(_) => f.write_str("SingleFn(<closure>)"),
            Self::BatchedTrait(inner) => f.debug_tuple("BatchedTrait").field(inner).finish(),
            Self::BatchedFn(_) => f.write_str("BatchedFn(<closure>)"),
        }
    }
}

/// Registry and batching dispatcher for `_entities(representations: [_Any!]!)`.
///
/// Groups incoming representations by `__typename` so that `N` representations of the
/// same type invoke that type's [`BatchedEntityResolver`] (or ORM batch lookup) **once**,
/// while reconstructing the final output vector in the exact input order.
#[derive(Debug, Clone, Default)]
pub struct EntityResolverProvider {
    resolvers: BTreeMap<String, RegisteredEntityResolver>,
}

impl EntityResolverProvider {
    /// Creates an empty [`EntityResolverProvider`].
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Registers a single-entity [`EntityResolver`] implementation for `type_name`.
    pub fn register_single(
        &mut self,
        type_name: impl Into<String>,
        resolver: Arc<dyn EntityResolver>,
    ) {
        self.resolvers.insert(
            type_name.into(),
            RegisteredEntityResolver::SingleTrait(resolver),
        );
    }

    /// Registers an async single-entity resolver closure for `type_name`.
    pub fn register_single_fn<F, Fut>(&mut self, type_name: impl Into<String>, resolver: F)
    where
        F: Fn(JsonMap<String, JsonValue>, Arc<dyn GraphQLContext>) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<ResolvedValue>> + Send + 'static,
    {
        self.resolvers.insert(
            type_name.into(),
            RegisteredEntityResolver::SingleFn(Arc::new(move |rep, ctx| {
                Box::pin(resolver(rep, ctx))
            })),
        );
    }

    /// Registers a [`BatchedEntityResolver`] implementation for `type_name`.
    pub fn register_batched(
        &mut self,
        type_name: impl Into<String>,
        resolver: Arc<dyn BatchedEntityResolver>,
    ) {
        self.resolvers.insert(
            type_name.into(),
            RegisteredEntityResolver::BatchedTrait(resolver),
        );
    }

    /// Registers an async batched entity resolver closure for `type_name`.
    pub fn register_batched_fn<F, Fut>(&mut self, type_name: impl Into<String>, resolver: F)
    where
        F: Fn(Vec<JsonMap<String, JsonValue>>, Arc<dyn GraphQLContext>) -> Fut
            + Send
            + Sync
            + 'static,
        Fut: Future<Output = Result<Vec<ResolvedValue>>> + Send + 'static,
    {
        self.resolvers.insert(
            type_name.into(),
            RegisteredEntityResolver::BatchedFn(Arc::new(move |reps, ctx| {
                Box::pin(resolver(reps, ctx))
            })),
        );
    }

    /// Returns `true` if a custom single or batched resolver is registered for `type_name`.
    #[must_use]
    pub fn has_resolver(&self, type_name: &str) -> bool {
        self.resolvers.contains_key(type_name)
    }

    /// Returns all type names with explicitly registered entity resolvers.
    #[must_use]
    pub fn registered_types(&self) -> Vec<&str> {
        self.resolvers.keys().map(String::as_str).collect()
    }

    /// Merges all entries from `other` into `self` (overwriting colliding type names).
    pub fn merge(&mut self, other: &Self) {
        for (k, v) in &other.resolvers {
            self.resolvers.insert(k.clone(), v.clone());
        }
    }

    /// Resolves `representations` grouped by `__typename` without ORM fallback.
    pub async fn resolve_entities(
        &self,
        schema: Option<&Schema>,
        representations: &[JsonValue],
        context: &Arc<dyn GraphQLContext>,
    ) -> Result<Vec<ResolvedValue>> {
        self.resolve_entities_inner(
            schema,
            representations,
            context,
            #[cfg(feature = "database")]
            None,
        )
        .await
    }

    /// Resolves `representations` grouped by `__typename`, falling back to `ModelRegistry`
    /// lookups when no custom resolver is registered for an entity type.
    #[cfg(feature = "database")]
    pub async fn resolve_entities_with_models(
        &self,
        schema: Option<&Schema>,
        representations: &[JsonValue],
        context: &Arc<dyn GraphQLContext>,
        models: Option<&ModelRegistry>,
    ) -> Result<Vec<ResolvedValue>> {
        self.resolve_entities_inner(schema, representations, context, models)
            .await
    }

    async fn resolve_entities_inner(
        &self,
        schema: Option<&Schema>,
        representations: &[JsonValue],
        context: &Arc<dyn GraphQLContext>,
        #[cfg(feature = "database")] models: Option<&ModelRegistry>,
    ) -> Result<Vec<ResolvedValue>> {
        if representations.is_empty() {
            return Ok(Vec::new());
        }

        // Preserve insertion order of distinct __typename groups for deterministic execution,
        // while tracking each element's original index in `representations`.
        type GroupedRepresentations = BTreeMap<String, Vec<(usize, JsonMap<String, JsonValue>)>>;
        let mut groups: GroupedRepresentations = BTreeMap::new();

        for (idx, raw) in representations.iter().enumerate() {
            let Some(obj) = raw.as_object() else {
                return Err(MeridiasBeaconError::Execution(format!(
                    "Federation representation at index {idx} must be a JSON object"
                )));
            };
            let Some(typename) = obj.get("__typename").and_then(JsonValue::as_str) else {
                return Err(MeridiasBeaconError::Execution(format!(
                    "Federation representation at index {idx} is missing a string `__typename` field"
                )));
            };
            if let Some(s) = schema
                && !is_federated_entity_type(s, typename)
            {
                return Err(MeridiasBeaconError::authorization(format!(
                    "Type `{typename}` is not a federated entity."
                )));
            }
            groups
                .entry(typename.to_owned())
                .or_default()
                .push((idx, obj.clone()));
        }

        let mut results = vec![ResolvedValue::Null; representations.len()];

        for (typename, group) in groups {
            let indices: Vec<usize> = group.iter().map(|(idx, _)| *idx).collect();
            let batch_reps: Vec<JsonMap<String, JsonValue>> =
                group.into_iter().map(|(_, rep)| rep).collect();

            let resolved_group = if let Some(entry) = self.resolvers.get(&typename) {
                match entry {
                    RegisteredEntityResolver::BatchedTrait(resolver) => {
                        let out = resolver
                            .resolve_entities(&batch_reps, context.as_ref())
                            .await?;
                        ensure_batch_len(&typename, batch_reps.len(), out)?
                    }
                    RegisteredEntityResolver::BatchedFn(resolver) => {
                        let out = resolver(batch_reps.clone(), Arc::clone(context)).await?;
                        ensure_batch_len(&typename, batch_reps.len(), out)?
                    }
                    RegisteredEntityResolver::SingleTrait(resolver) => {
                        let mut out = Vec::with_capacity(batch_reps.len());
                        for rep in &batch_reps {
                            out.push(resolver.resolve_entity(rep, context.as_ref()).await?);
                        }
                        out
                    }
                    RegisteredEntityResolver::SingleFn(resolver) => {
                        let mut out = Vec::with_capacity(batch_reps.len());
                        for rep in batch_reps {
                            out.push(resolver(rep, Arc::clone(context)).await?);
                        }
                        out
                    }
                }
            } else {
                #[cfg(feature = "database")]
                if let Some(model_registry) = models
                    && let Some(model) = resolve_model_for_entity(schema, model_registry, &typename)
                {
                    resolve_batch_via_orm(schema, &typename, model, &batch_reps, model_registry)
                        .await?
                } else {
                    return Err(missing_entity_resolver_error(&typename));
                }

                #[cfg(not(feature = "database"))]
                {
                    let _ = schema;
                    return Err(missing_entity_resolver_error(&typename));
                }
            };

            for (pos, val) in indices.into_iter().zip(resolved_group) {
                results[pos] = ensure_typename_on_map(val, &typename);
            }
        }

        Ok(results)
    }
}

fn is_federated_entity_type(schema: &Schema, typename: &str) -> bool {
    let is_keyed_obj = matches!(
        schema.types.get(typename),
        Some(ExtendedType::Object(obj)) if obj.directives.has("key")
    );
    if is_keyed_obj {
        return true;
    }
    matches!(
        schema.types.get("_Entity"),
        Some(ExtendedType::Union(u)) if u.members.iter().any(|m| m.name.as_str() == typename)
    )
}

fn ensure_batch_len(
    typename: &str,
    expected: usize,
    actual: Vec<ResolvedValue>,
) -> Result<Vec<ResolvedValue>> {
    if actual.len() != expected {
        return Err(MeridiasBeaconError::Execution(format!(
            "BatchedEntityResolver for `{typename}` returned {} entities, expected {expected}",
            actual.len()
        )));
    }
    Ok(actual)
}

fn ensure_typename_on_map(val: ResolvedValue, typename: &str) -> ResolvedValue {
    match val {
        ResolvedValue::Map(mut map) => {
            map.entry("__typename".to_owned())
                .or_insert_with(|| ResolvedValue::Scalar(JsonValue::String(typename.to_owned())));
            ResolvedValue::Map(map)
        }
        other => other,
    }
}

fn missing_entity_resolver_error(typename: &str) -> MeridiasBeaconError {
    MeridiasBeaconError::Execution(format!(
        "No Federation entity resolver or model registered for type `{typename}`"
    ))
}

#[cfg(feature = "database")]
fn resolve_model_for_entity<'a>(
    schema: Option<&Schema>,
    models: &'a ModelRegistry,
    typename: &str,
) -> Option<&'a Arc<dyn ErasedModel>> {
    if let Some(s) = schema
        && let Some(ExtendedType::Object(obj)) = s.types.get(typename)
        && let Some(model_dir) = obj.directives.get("model")
        && let Some(class_name) = directive_string_arg(&model_dir.node, "class")
        && let Some(model) = models.get(&class_name)
    {
        return Some(model);
    }
    models.get(typename)
}

#[cfg(feature = "database")]
fn sdl_to_rust_field_name(schema: Option<&Schema>, typename: &str, sdl_field: &str) -> String {
    if let Some(s) = schema
        && let Some(ExtendedType::Object(obj)) = s.types.get(typename)
        && let Some(field) = obj.fields.get(sdl_field)
        && let Some(rename_dir) = field.directives.get("rename")
        && let Some(attr) = directive_string_arg(rename_dir, "attribute")
    {
        return attr;
    }
    sdl_field.to_owned()
}

#[cfg(feature = "database")]
async fn resolve_batch_via_orm(
    schema: Option<&Schema>,
    typename: &str,
    model: &Arc<dyn ErasedModel>,
    representations: &[JsonMap<String, JsonValue>],
    models: &ModelRegistry,
) -> Result<Vec<ResolvedValue>> {
    let schema_keys = match schema {
        Some(s) => FederationHelper::keys_for_type(s, typename)?,
        None => Vec::new(),
    };

    // Determine whether every representation resolves to a single flat scalar key column
    // so we can issue ONE batched `WHERE col IN (...)` SQL query.
    let mut single_key_col: Option<String> = None;
    let mut single_key_values: Vec<JsonValue> = Vec::with_capacity(representations.len());
    let mut can_batch_single_in = !representations.is_empty();

    for rep in representations {
        let key_map = if !schema_keys.is_empty() {
            let Some((_, vals)) = FederationHelper::match_representation_key(&schema_keys, rep)
            else {
                return Err(MeridiasBeaconError::Execution(format!(
                    "Federation representation for `{typename}` does not match any declared @key."
                )));
            };
            vals
        } else {
            extract_non_typename_fields(rep)
        };

        if key_map.len() != 1 {
            can_batch_single_in = false;
            break;
        }
        let (sdl_col, val) = key_map.into_iter().next().expect("len == 1");
        if val.is_object() || val.is_array() || val.is_null() {
            can_batch_single_in = false;
            break;
        }
        let rust_col = sdl_to_rust_field_name(schema, typename, &sdl_col);
        match &single_key_col {
            None => single_key_col = Some(rust_col),
            Some(existing) if existing != &rust_col => {
                can_batch_single_in = false;
                break;
            }
            Some(_) => {}
        }
        single_key_values.push(val);
    }

    if can_batch_single_in && let Some(col_name) = single_key_col {
        let spec = QuerySpec::new().with_filter(ModelFilter::In {
            column: col_name.clone(),
            values: single_key_values.clone(),
        });
        let rows = model.query_all_with_models(&spec, models).await?;

        let mut by_key: BTreeMap<String, Arc<dyn crate::execution::GraphQLObject>> =
            BTreeMap::new();
        for row in rows {
            if let Some(val) = row.resolve_field(&col_name)? {
                let normalized = normalize_scalar_key(&val.into_scalar_json());
                by_key.entry(normalized).or_insert(row);
            }
        }

        let mut out = Vec::with_capacity(single_key_values.len());
        for key_val in &single_key_values {
            let normalized = normalize_scalar_key(key_val);
            match by_key.get(&normalized) {
                Some(obj) => out.push(ResolvedValue::Object(Arc::clone(obj))),
                None => out.push(ResolvedValue::Null),
            }
        }
        return Ok(out);
    }

    // Fallback for composite or heterogeneous keys: query each representation individually.
    let mut out = Vec::with_capacity(representations.len());
    for rep in representations {
        let key_map = if !schema_keys.is_empty() {
            let Some((_, vals)) = FederationHelper::match_representation_key(&schema_keys, rep)
            else {
                return Err(MeridiasBeaconError::Execution(format!(
                    "Federation representation for `{typename}` does not match any declared @key."
                )));
            };
            vals
        } else {
            extract_non_typename_fields(rep)
        };

        if key_map.is_empty() {
            out.push(ResolvedValue::Null);
            continue;
        }

        let mut spec = QuerySpec::new();
        for (sdl_col, val) in key_map {
            if let JsonValue::Object(nested) = val {
                for (sub_k, sub_v) in nested {
                    let rust_col = sdl_to_rust_field_name(schema, typename, &sub_k);
                    spec = spec.with_filter(ModelFilter::Eq {
                        column: rust_col,
                        value: sub_v,
                    });
                }
            } else {
                let rust_col = sdl_to_rust_field_name(schema, typename, &sdl_col);
                spec = spec.with_filter(ModelFilter::Eq {
                    column: rust_col,
                    value: val,
                });
            }
        }

        let found = model.fetch_first_with_models(&spec, models).await?;
        out.push(found.map_or(ResolvedValue::Null, ResolvedValue::Object));
    }

    Ok(out)
}

#[cfg(feature = "database")]
fn extract_non_typename_fields(rep: &JsonMap<String, JsonValue>) -> BTreeMap<String, JsonValue> {
    rep.iter()
        .filter(|(k, _)| k.as_str() != "__typename")
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect()
}

#[cfg(feature = "database")]
fn normalize_scalar_key(val: &JsonValue) -> String {
    match val {
        JsonValue::String(s) => s.clone(),
        JsonValue::Number(n) => n.to_string(),
        JsonValue::Bool(b) => b.to_string(),
        JsonValue::Null => String::new(),
        other => other.to_string(),
    }
}
