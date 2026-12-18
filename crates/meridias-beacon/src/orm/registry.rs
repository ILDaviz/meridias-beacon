//! Model registry, type-erased model handles, and column/value resolution helpers.

use std::collections::BTreeMap;
use std::fmt;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use laravel::db::Value as DbValue;
use laravel::model::Model;
use serde_json::Value as JsonValue;

use crate::error::Result;
use crate::execution::ResolvedValue;
use crate::pagination::PaginationArgs;

use super::adapter::ModelAdapter;
use super::model::{ErasedModel, GraphQLModel};

/// Boxed future returned by custom `@paginate(builder: "...")` callbacks.
pub type BoxPaginatedFuture<'a> = Pin<Box<dyn Future<Output = Result<ResolvedValue>> + Send + 'a>>;

/// Type-erased custom paginated builder callback for `@paginate(builder: "...")`.
///
/// Receives `(coerced_args, validated_pagination_args)` and returns a paginated [`ResolvedValue`].
pub type PaginatedBuilderFn = Arc<
    dyn Fn(BTreeMap<String, JsonValue>, PaginationArgs) -> BoxPaginatedFuture<'static>
        + Send
        + Sync
        + 'static,
>;

/// Concrete wrapper stored inside [`crate::provider::ComponentEntry::metadata`]
/// so `MeridiasBeaconRegistry` can hold type-erased ORM adapters without `orm` coupling
/// into `provider.rs`.
#[derive(Clone, Debug)]
pub struct ErasedModelHandle(pub Arc<dyn ErasedModel>);

impl ErasedModelHandle {
    /// Constructs an [`ErasedModelHandle`] for a [`GraphQLModel`] type `M`.
    #[must_use]
    pub fn of<M: GraphQLModel>() -> Self {
        Self(Arc::new(ModelAdapter::<M>::new()))
    }
}

/// Registry mapping exact Rust/SDL model names to [`ErasedModel`] adapters,
/// polymorphic morph aliases, and custom `@paginate(builder: "...")` builders.
#[derive(Clone, Default)]
pub struct ModelRegistry {
    models: BTreeMap<String, Arc<dyn ErasedModel>>,
    morph_map: BTreeMap<String, String>,
    paginated_builders: BTreeMap<String, PaginatedBuilderFn>,
}

impl fmt::Debug for ModelRegistry {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ModelRegistry")
            .field("models", &self.models.keys().collect::<Vec<_>>())
            .field("morph_map", &self.morph_map)
            .field(
                "paginated_builders",
                &self.paginated_builders.keys().collect::<Vec<_>>(),
            )
            .finish()
    }
}

impl ModelRegistry {
    /// Creates an empty [`ModelRegistry`].
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Creates a [`ModelRegistry`] populated with all `#[meridias_beacon::model]` types
    /// discovered via `inventory` (along with their `inventory`-discovered scopes,
    /// global scopes, builders, and default morph aliases).
    #[must_use]
    pub fn from_inventory() -> Self {
        let mut out = Self::new();
        for entry in inventory::iter::<crate::provider::ModelRegistration>() {
            if let Some(meta) = (entry.metadata)()
                && let Some(handle) = meta.downcast_ref::<ErasedModelHandle>()
            {
                out.insert_model_and_default_morphs(entry.name.to_owned(), Arc::clone(&handle.0));
            }
        }
        out
    }

    /// Extracts all ORM-backed models from a [`crate::provider::MeridiasBeaconRegistry`] and
    /// merges explicitly registered scopes, global scopes, custom `@builder` callbacks,
    /// relations, morph aliases, and custom `@paginate(builder: "...")` callbacks.
    #[must_use]
    pub fn from_meridias_beacon_registry(registry: &crate::provider::MeridiasBeaconRegistry) -> Self {
        let mut out = Self::new();
        for (name, entry) in &registry.models {
            if let Some(meta) = &entry.metadata
                && let Some(handle) = meta.downcast_ref::<ErasedModelHandle>()
            {
                let mut adapter = Arc::clone(&handle.0);
                let extra_scopes = registry
                    .model_scopes
                    .get(name)
                    .cloned()
                    .unwrap_or_default();
                let extra_global_scopes = registry
                    .model_global_scopes
                    .get(name)
                    .cloned()
                    .unwrap_or_default();
                let extra_builders = registry
                    .model_builders
                    .get(name)
                    .cloned()
                    .unwrap_or_default();
                if !extra_scopes.is_empty()
                    || !extra_global_scopes.is_empty()
                    || !extra_builders.is_empty()
                {
                    adapter = adapter.with_extensions(
                        extra_scopes,
                        extra_global_scopes,
                        extra_builders,
                    );
                }
                if let Some(extra_relations) = registry.model_relations.get(name)
                    && !extra_relations.is_empty()
                {
                    adapter = adapter.with_relations(extra_relations.clone());
                }
                out.insert_model_and_default_morphs(name.clone(), adapter);
            }
        }
        for (alias, model_name) in &registry.morph_map {
            out.morph_map.insert(alias.clone(), model_name.clone());
        }
        for (name, builder) in &registry.paginated_builders {
            out.paginated_builders
                .insert(name.clone(), Arc::clone(builder));
        }
        out
    }

    fn insert_model_and_default_morphs(&mut self, name: String, adapter: Arc<dyn ErasedModel>) {
        self.morph_map
            .entry(adapter.morph_name().to_owned())
            .or_insert_with(|| name.clone());
        self.morph_map
            .entry(name.clone())
            .or_insert_with(|| name.clone());
        self.morph_map
            .entry(adapter.table_name().to_owned())
            .or_insert_with(|| name.clone());
        self.models.insert(name, adapter);
    }

    /// Explicitly registers (or overrides) a [`GraphQLModel`] type `M`.
    pub fn register<M: GraphQLModel>(&mut self) {
        let adapter: Arc<dyn ErasedModel> = Arc::new(ModelAdapter::<M>::new());
        self.insert_model_and_default_morphs(adapter.model_name().to_owned(), adapter);
    }

    /// Explicitly registers a custom [`ErasedModel`] adapter (e.g. with explicit scopes/builders/relations).
    pub fn register_adapter(&mut self, adapter: Arc<dyn ErasedModel>) {
        self.insert_model_and_default_morphs(adapter.model_name().to_owned(), adapter);
    }

    /// Registers an explicit polymorphic morph alias (e.g. `"post"` -> `"Post"`).
    pub fn register_morph(&mut self, morph_alias: impl Into<String>, model_name: impl Into<String>) {
        self.morph_map.insert(morph_alias.into(), model_name.into());
    }

    /// Resolves a polymorphic `morph_type` string to its registered [`ErasedModel`].
    #[must_use]
    pub fn resolve_morph(&self, morph_type: &str) -> Option<&Arc<dyn ErasedModel>> {
        if let Some(mapped) = self.morph_map.get(morph_type)
            && let Some(model) = self.models.get(mapped)
        {
            return Some(model);
        }
        self.models.get(morph_type)
    }

    /// Registers a custom `@paginate(builder: "...")` callback.
    pub fn register_paginated_builder(
        &mut self,
        name: impl Into<String>,
        builder: PaginatedBuilderFn,
    ) {
        self.paginated_builders.insert(name.into(), builder);
    }

    /// Looks up a registered custom `@paginate(builder: "...")` callback.
    #[must_use]
    pub fn paginated_builder(&self, name: &str) -> Option<&PaginatedBuilderFn> {
        self.paginated_builders.get(name)
    }

    /// Looks up a registered model by its exact name.
    #[must_use]
    pub fn get(&self, name: &str) -> Option<&Arc<dyn ErasedModel>> {
        self.models.get(name)
    }

    /// Returns `true` if a model with the given exact name is registered.
    #[must_use]
    pub fn contains(&self, name: &str) -> bool {
        self.models.contains_key(name)
    }

    /// Returns the number of registered models.
    #[must_use]
    pub fn len(&self) -> usize {
        self.models.len()
    }

    /// Returns `true` if no models are registered.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.models.is_empty()
    }

    /// Returns all registered model names.
    #[must_use]
    pub fn names(&self) -> Vec<&str> {
        self.models.keys().map(String::as_str).collect()
    }
}

/// Resolves a model column by its **exact Rust field name** (`Field::field`)
/// using `M::META.columns` without reflection or implicit case conversion.
pub fn resolve_model_column<M: Model>(model: &M, field_name: &str) -> Result<Option<ResolvedValue>> {
    for column in M::META.columns {
        if column.field == field_name {
            let db_val = (column.value)(model);
            return db_value_to_resolved(&db_val).map(Some);
        }
    }
    Ok(None)
}

/// Converts a [`laravel::db::Value`] into a [`ResolvedValue`] directly without
/// intermediate `serde_json::to_value` serialization overhead on primitive scalar columns.
pub fn db_value_to_resolved(value: &DbValue<'_>) -> Result<ResolvedValue> {
    let resolved = match value {
        DbValue::Boolean(Some(b)) => ResolvedValue::Scalar(JsonValue::Bool(*b)),
        DbValue::SmallInteger(Some(n)) => ResolvedValue::Scalar(JsonValue::Number((*n).into())),
        DbValue::Integer(Some(n)) => ResolvedValue::Scalar(JsonValue::Number((*n).into())),
        DbValue::BigInteger(Some(n)) => ResolvedValue::Scalar(JsonValue::Number((*n).into())),
        DbValue::UnsignedInteger(Some(n)) => ResolvedValue::Scalar(JsonValue::Number((*n).into())),
        DbValue::Real(Some(f)) => serde_json::Number::from_f64(f64::from(*f))
            .map_or(ResolvedValue::Null, |n| ResolvedValue::Scalar(JsonValue::Number(n))),
        DbValue::Double(Some(f)) => serde_json::Number::from_f64(*f)
            .map_or(ResolvedValue::Null, |n| ResolvedValue::Scalar(JsonValue::Number(n))),
        DbValue::Text(Some(s)) => ResolvedValue::Scalar(JsonValue::String(s.as_ref().to_owned())),
        DbValue::Decimal(Some(d)) => ResolvedValue::Scalar(JsonValue::String(d.to_string())),
        DbValue::Uuid(Some(u)) => ResolvedValue::Scalar(JsonValue::String(u.to_string())),
        DbValue::Ulid(Some(u)) => ResolvedValue::Scalar(JsonValue::String(u.to_string())),
        DbValue::Binary(Some(v)) => ResolvedValue::from_json(serde_json::to_value(v)?),
        DbValue::Date(Some(v)) => ResolvedValue::from_json(serde_json::to_value(v)?),
        DbValue::Time(Some(v)) => ResolvedValue::from_json(serde_json::to_value(v)?),
        DbValue::DateTime(Some(v)) => ResolvedValue::from_json(serde_json::to_value(v)?),
        DbValue::Timestamp(Some(v)) => ResolvedValue::from_json(serde_json::to_value(v)?),
        DbValue::Json(Some(encoded)) => ResolvedValue::from_json(serde_json::to_value(encoded)?),
        DbValue::Vector(Some(v)) => ResolvedValue::from_json(serde_json::to_value(v)?),
        DbValue::Boolean(None)
        | DbValue::SmallInteger(None)
        | DbValue::Integer(None)
        | DbValue::BigInteger(None)
        | DbValue::UnsignedInteger(None)
        | DbValue::Real(None)
        | DbValue::Double(None)
        | DbValue::Text(None)
        | DbValue::Binary(None)
        | DbValue::Date(None)
        | DbValue::Time(None)
        | DbValue::DateTime(None)
        | DbValue::Timestamp(None)
        | DbValue::Decimal(None)
        | DbValue::Json(None)
        | DbValue::Uuid(None)
        | DbValue::Ulid(None)
        | DbValue::Vector(None) => ResolvedValue::Null,
        _ => ResolvedValue::Null,
    };
    Ok(resolved)
}
