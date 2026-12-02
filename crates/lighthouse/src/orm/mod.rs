//! ORM bridge and internal adapters over `laravel::model` (`laravel-rust 0.1.4`).
//!
//! Provides:
//! - [`GraphQLModel`] trait implemented by `#[lighthouse::model]` on top of `#[laravel::model::model]`.
//! - [`ModelRegistry`] with `inventory` auto-discovery and explicit override registration.
//! - [`resolve_model_column`] using `M::META.columns` with strict exact field-name matching.
//! - Internal adapters for dynamic filters (`@eq`), scopes (`#[lighthouse::scope]`), and
//!   soft-delete query filtering (compensating for gaps in `laravel-rust 0.1.4`).

use std::collections::BTreeMap;
use std::fmt;
use std::sync::Arc;

use async_trait::async_trait;
use laravel::db::{Builder, Condition, Value as DbValue, col};
use laravel::model::Model;
use serde_json::Value as JsonValue;

use crate::error::{LighthouseError, Result};
use crate::execution::{GraphQLObject, ResolvedValue};

/// Trait implemented by `#[lighthouse::model]` to expose a `laravel::model::Model`
/// to the Lighthouse GraphQL engine.
pub trait GraphQLModel: Model + GraphQLObject + Sized + 'static {
    /// Returns the GraphQL model name (defaults to the Rust struct name, e.g. `"Post"`).
    fn model_name() -> &'static str {
        Self::META.name
    }

    /// Returns the soft-delete timestamp column name if soft deletes are enabled
    /// via `#[lighthouse::model(soft_deletes)]` or `soft_deletes = "..."`.
    ///
    /// `laravel-rust 0.1.4` does not natively track soft deletes in `#[model]` /
    /// `Builder<M>`, so `lighthouse::orm` adapts queries using this metadata.
    fn soft_delete_column() -> Option<&'static str> {
        None
    }
}

/// Filter applied dynamically to a `laravel::db::Builder<M>` query.
#[derive(Debug, Clone, PartialEq)]
pub enum ModelFilter {
    /// Equality filter (`column = value`, or `column IS NULL` when `value` is `JsonValue::Null`).
    Eq {
        /// Exact database column name.
        column: String,
        /// Coerced JSON value to bind.
        value: JsonValue,
    },
}

/// Type-erased scope callback (`fn(Builder<M>) -> Builder<M>`) registered by name.
pub type ScopeFn<M> = fn(Builder<M>) -> Builder<M>;

/// Object-safe erased model interface stored in [`ModelRegistry`].
#[async_trait]
pub trait ErasedModel: Send + Sync + fmt::Debug {
    /// Returns the registered model name (exact match with SDL `@all(model: ...)` / type name).
    fn model_name(&self) -> &'static str;

    /// Returns the underlying SQL table name.
    fn table_name(&self) -> &'static str;

    /// Returns the primary key column name.
    fn primary_key(&self) -> &'static str;

    /// Returns the optional soft-delete column name.
    fn soft_delete_column(&self) -> Option<&'static str>;

    /// Executes an `@all`-style query against the model's database connection,
    /// applying soft-delete defaults and dynamic filters.
    async fn fetch_all(
        &self,
        filters: &[ModelFilter],
        scopes: &[String],
    ) -> Result<Vec<Arc<dyn GraphQLObject>>>;
}

/// Concrete [`ErasedModel`] adapter wrapping a [`GraphQLModel`] type `M`.
pub struct ModelAdapter<M: GraphQLModel> {
    scopes: BTreeMap<String, ScopeFn<M>>,
}

impl<M: GraphQLModel> fmt::Debug for ModelAdapter<M> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ModelAdapter")
            .field("model", &M::model_name())
            .field("table", &M::META.table)
            .field("scopes", &self.scopes.keys().collect::<Vec<_>>())
            .finish()
    }
}

impl<M: GraphQLModel> Default for ModelAdapter<M> {
    fn default() -> Self {
        Self::new()
    }
}

impl<M: GraphQLModel> ModelAdapter<M> {
    /// Creates a new adapter for model `M`.
    #[must_use]
    pub fn new() -> Self {
        Self {
            scopes: BTreeMap::new(),
        }
    }

    /// Registers a named query scope adapter (`fn(Builder<M>) -> Builder<M>`).
    #[must_use]
    pub fn with_scope(mut self, name: impl Into<String>, scope: ScopeFn<M>) -> Self {
        self.scopes.insert(name.into(), scope);
        self
    }
}

#[async_trait]
impl<M: GraphQLModel> ErasedModel for ModelAdapter<M> {
    fn model_name(&self) -> &'static str {
        M::model_name()
    }

    fn table_name(&self) -> &'static str {
        M::META.table
    }

    fn primary_key(&self) -> &'static str {
        M::META.key.name()
    }

    fn soft_delete_column(&self) -> Option<&'static str> {
        M::soft_delete_column()
    }

    async fn fetch_all(
        &self,
        filters: &[ModelFilter],
        scopes: &[String],
    ) -> Result<Vec<Arc<dyn GraphQLObject>>> {
        let mut query = laravel::model::__query::<M>();

        if let Some(deleted_col) = M::soft_delete_column() {
            query = query.filter(col(deleted_col).is_null());
        }

        for scope_name in scopes {
            let scope = self.scopes.get(scope_name).ok_or_else(|| {
                LighthouseError::Directive(format!(
                    "Unknown scope `{scope_name}` on model `{}`",
                    M::model_name()
                ))
            })?;
            query = scope(query);
        }

        for filter in filters {
            query = query.filter(filter_to_condition(filter));
        }

        let rows: Vec<M> = query
            .get()
            .await
            .map_err(|err| LighthouseError::Execution(format!("Database query failed: {err}")))?;

        Ok(rows
            .into_iter()
            .map(|row| Arc::new(row) as Arc<dyn GraphQLObject>)
            .collect())
    }
}

/// Concrete wrapper stored inside [`crate::provider::ComponentEntry::metadata`]
/// so `LighthouseRegistry` can hold type-erased ORM adapters without `orm` coupling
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

/// Registry mapping exact Rust/SDL model names to [`ErasedModel`] adapters.
#[derive(Debug, Clone, Default)]
pub struct ModelRegistry {
    models: BTreeMap<String, Arc<dyn ErasedModel>>,
}

impl ModelRegistry {
    /// Creates an empty [`ModelRegistry`].
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Creates a [`ModelRegistry`] populated with all `#[lighthouse::model]` types
    /// discovered via `inventory`.
    #[must_use]
    pub fn from_inventory() -> Self {
        let mut out = Self::new();
        for entry in inventory::iter::<crate::provider::ModelRegistration>() {
            if let Some(meta) = (entry.metadata)()
                && let Some(handle) = meta.downcast_ref::<ErasedModelHandle>()
            {
                out.models
                    .insert(entry.name.to_owned(), Arc::clone(&handle.0));
            }
        }
        out
    }

    /// Extracts all ORM-backed models from a [`crate::provider::LighthouseRegistry`].
    #[must_use]
    pub fn from_lighthouse_registry(registry: &crate::provider::LighthouseRegistry) -> Self {
        let mut out = Self::new();
        for (name, entry) in &registry.models {
            if let Some(meta) = &entry.metadata
                && let Some(handle) = meta.downcast_ref::<ErasedModelHandle>()
            {
                out.models.insert(name.clone(), Arc::clone(&handle.0));
            }
        }
        out
    }

    /// Explicitly registers (or overrides) a [`GraphQLModel`] type `M`.
    pub fn register<M: GraphQLModel>(&mut self) {
        let adapter: Arc<dyn ErasedModel> = Arc::new(ModelAdapter::<M>::new());
        self.models
            .insert(adapter.model_name().to_owned(), adapter);
    }

    /// Explicitly registers a custom [`ErasedModel`] adapter (e.g. with scopes).
    pub fn register_adapter(&mut self, adapter: Arc<dyn ErasedModel>) {
        self.models
            .insert(adapter.model_name().to_owned(), adapter);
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

/// Converts a [`laravel::db::Value`] into a [`ResolvedValue`].
pub fn db_value_to_resolved(value: &DbValue<'_>) -> Result<ResolvedValue> {
    let json = match value {
        DbValue::Boolean(v) => serde_json::to_value(v)?,
        DbValue::SmallInteger(v) => serde_json::to_value(v)?,
        DbValue::Integer(v) => serde_json::to_value(v)?,
        DbValue::BigInteger(v) => serde_json::to_value(v)?,
        DbValue::UnsignedInteger(v) => serde_json::to_value(v)?,
        DbValue::Real(v) => serde_json::to_value(v)?,
        DbValue::Double(v) => serde_json::to_value(v)?,
        DbValue::Text(v) => serde_json::to_value(v)?,
        DbValue::Binary(v) => serde_json::to_value(v)?,
        DbValue::Date(v) => serde_json::to_value(v)?,
        DbValue::Time(v) => serde_json::to_value(v)?,
        DbValue::DateTime(v) => serde_json::to_value(v)?,
        DbValue::Timestamp(v) => serde_json::to_value(v)?,
        DbValue::Decimal(None) | DbValue::Json(None) => JsonValue::Null,
        DbValue::Decimal(Some(d)) => JsonValue::String(d.to_string()),
        DbValue::Json(Some(encoded)) => serde_json::to_value(encoded)?,
        DbValue::Uuid(v) => serde_json::to_value(v)?,
        DbValue::Ulid(v) => serde_json::to_value(v)?,
        DbValue::Vector(v) => serde_json::to_value(v)?,
        _ => JsonValue::Null,
    };
    Ok(ResolvedValue::from_json(json))
}

fn filter_to_condition(filter: &ModelFilter) -> Condition {
    match filter {
        ModelFilter::Eq { column, value } => {
            let expr = col(column);
            match value {
                JsonValue::Null => expr.is_null(),
                JsonValue::Bool(b) => expr.eq(*b),
                JsonValue::Number(n) => {
                    if let Some(i) = n.as_i64() {
                        expr.eq(i)
                    } else if let Some(u) = n.as_u64() {
                        expr.eq(u)
                    } else if let Some(f) = n.as_f64() {
                        expr.eq(f)
                    } else {
                        expr.eq(n.to_string())
                    }
                }
                JsonValue::String(s) => expr.eq(s.as_str()),
                other @ (JsonValue::Array(_) | JsonValue::Object(_)) => {
                    expr.eq(DbValue::json(other))
                }
            }
        }
    }
}
