//! ORM relation specifications for all 11 relation kinds, [`PivotObject`] / [`AnnotatedObject`]
//! wrappers, dynamic SQL row decoding, and real `laravel::db` [`QueryCounter`].

use std::any::Any;
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use laravel::Application;
use laravel::db::{AnyRow, DatabaseManager, FromRow, QueryInfo};
use serde_json::Value as JsonValue;

use crate::error::Result;
use crate::execution::{ArgumentSet, GraphQLContext, GraphQLObject, ResolvedValue};

use super::{RelationDescriptor, RelationKind};

/// Full runtime specification for an ORM relation across all 11 Laravel/Lighthouse kinds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RelationSpec {
    /// Exact relation name (matches field name or `@hasMany(relation: "...")`).
    pub name: String,
    /// Relation kind (`BelongsTo`, `HasOne`, `HasMany`, `BelongsToMany`, `HasOneThrough`,
    /// `HasManyThrough`, `MorphTo`, `MorphOne`, `MorphMany`, `MorphToMany`, `MorphedByMany`).
    pub kind: RelationKind,
    /// Target registered model name (may be empty for `MorphTo`).
    pub target: String,
    /// Foreign key column (`BelongsTo`: on parent; `HasOne`/`HasMany`: on target).
    pub foreign_key: Option<String>,
    /// Owner/related key column on the target model (defaults to target's primary key).
    pub owner_key: Option<String>,
    /// Local key column on the parent model (defaults to parent's primary key).
    pub local_key: Option<String>,
    /// Pivot/join table name for `BelongsToMany` / `MorphToMany` / `MorphedByMany`.
    pub pivot_table: Option<String>,
    /// Foreign key column on the pivot table referencing the parent model.
    pub foreign_pivot_key: Option<String>,
    /// Related key column on the pivot table referencing the target model.
    pub related_pivot_key: Option<String>,
    /// Extra columns on the pivot table to expose via `PivotObject` (`pivot { ... }`).
    pub pivot_columns: Vec<String>,
    /// Intermediate table name for `HasOneThrough` / `HasManyThrough`.
    pub through_table: Option<String>,
    /// Foreign key on `through_table` referencing the parent model.
    pub first_key: Option<String>,
    /// Foreign key on the final target table referencing `through_table`.
    pub second_key: Option<String>,
    /// Local key on `through_table` referenced by `second_key` (defaults to `"id"`).
    pub second_local_key: Option<String>,
    /// Polymorphic base name (e.g. `"commentable"`, `"taggable"`).
    pub morph_name: Option<String>,
    /// Polymorphic type discriminator column (defaults to `"{morph_name}_type"`).
    pub morph_type: Option<String>,
    /// Polymorphic foreign ID column (defaults to `"{morph_name}_id"`).
    pub morph_id: Option<String>,
}

impl RelationSpec {
    /// Creates a [`RelationSpec`] with Laravel-convention defaults.
    #[must_use]
    pub fn new(
        name: impl Into<String>,
        kind: RelationKind,
        target: impl Into<String>,
    ) -> Self {
        Self {
            name: name.into(),
            kind,
            target: target.into(),
            foreign_key: None,
            owner_key: None,
            local_key: None,
            pivot_table: None,
            foreign_pivot_key: None,
            related_pivot_key: None,
            pivot_columns: Vec::new(),
            through_table: None,
            first_key: None,
            second_key: None,
            second_local_key: None,
            morph_name: None,
            morph_type: None,
            morph_id: None,
        }
    }

    /// Converts a basic [`RelationDescriptor`] into a [`RelationSpec`].
    #[must_use]
    pub fn from_descriptor(desc: RelationDescriptor) -> Self {
        Self::new(desc.name, desc.kind, desc.target)
    }

    /// Sets `foreign_key`.
    #[must_use]
    pub fn with_foreign_key(mut self, key: impl Into<String>) -> Self {
        self.foreign_key = Some(key.into());
        self
    }

    /// Sets `owner_key`.
    #[must_use]
    pub fn with_owner_key(mut self, key: impl Into<String>) -> Self {
        self.owner_key = Some(key.into());
        self
    }

    /// Sets `local_key`.
    #[must_use]
    pub fn with_local_key(mut self, key: impl Into<String>) -> Self {
        self.local_key = Some(key.into());
        self
    }

    /// Sets `pivot_table`.
    #[must_use]
    pub fn with_pivot_table(mut self, table: impl Into<String>) -> Self {
        self.pivot_table = Some(table.into());
        self
    }

    /// Sets `foreign_pivot_key`.
    #[must_use]
    pub fn with_foreign_pivot_key(mut self, key: impl Into<String>) -> Self {
        self.foreign_pivot_key = Some(key.into());
        self
    }

    /// Sets `related_pivot_key`.
    #[must_use]
    pub fn with_related_pivot_key(mut self, key: impl Into<String>) -> Self {
        self.related_pivot_key = Some(key.into());
        self
    }

    /// Sets additional `pivot_columns` exposed on `pivot { ... }` and Connection edges.
    #[must_use]
    pub fn with_pivot_columns<I, S>(mut self, cols: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.pivot_columns = cols.into_iter().map(Into::into).collect();
        self
    }

    /// Sets `through_table` for `HasOneThrough` / `HasManyThrough`.
    #[must_use]
    pub fn with_through_table(mut self, table: impl Into<String>) -> Self {
        self.through_table = Some(table.into());
        self
    }

    /// Sets `first_key` on `through_table`.
    #[must_use]
    pub fn with_first_key(mut self, key: impl Into<String>) -> Self {
        self.first_key = Some(key.into());
        self
    }

    /// Sets `second_key` on the final target table.
    #[must_use]
    pub fn with_second_key(mut self, key: impl Into<String>) -> Self {
        self.second_key = Some(key.into());
        self
    }

    /// Sets `second_local_key` on `through_table`.
    #[must_use]
    pub fn with_second_local_key(mut self, key: impl Into<String>) -> Self {
        self.second_local_key = Some(key.into());
        self
    }

    /// Sets `morph_name` (e.g. `"commentable"`, `"taggable"`).
    #[must_use]
    pub fn with_morph_name(mut self, name: impl Into<String>) -> Self {
        self.morph_name = Some(name.into());
        self
    }

    /// Sets `morph_type` column name.
    #[must_use]
    pub fn with_morph_type(mut self, col_name: impl Into<String>) -> Self {
        self.morph_type = Some(col_name.into());
        self
    }

    /// Sets `morph_id` column name.
    #[must_use]
    pub fn with_morph_id(mut self, col_name: impl Into<String>) -> Self {
        self.morph_id = Some(col_name.into());
        self
    }

    /// Returns `true` for singular (`Option<Object>`) relation kinds.
    #[must_use]
    pub const fn is_singular(&self) -> bool {
        matches!(
            self.kind,
            RelationKind::BelongsTo
                | RelationKind::HasOne
                | RelationKind::HasOneThrough
                | RelationKind::MorphTo
                | RelationKind::MorphOne
        )
    }

    /// Effective local key on the parent model (defaults to `parent_pk`).
    #[must_use]
    pub fn effective_local_key<'a>(&'a self, parent_pk: &'a str) -> &'a str {
        self.local_key.as_deref().unwrap_or(parent_pk)
    }

    /// Effective owner key on the target model (defaults to `target_pk`).
    #[must_use]
    pub fn effective_owner_key<'a>(&'a self, target_pk: &'a str) -> &'a str {
        self.owner_key.as_deref().unwrap_or(target_pk)
    }

    /// Effective foreign key on the parent model for `BelongsTo` (defaults to `"{name}_id"`).
    #[must_use]
    pub fn effective_belongs_to_fk(&self) -> String {
        self.foreign_key
            .clone()
            .unwrap_or_else(|| format!("{}_id", to_snake_case(&self.name)))
    }

    /// Effective foreign key on the target model for `HasOne`/`HasMany` (defaults to `"{parent_snake}_id"`).
    #[must_use]
    pub fn effective_has_fk(&self, parent_model_name: &str) -> String {
        self.foreign_key
            .clone()
            .unwrap_or_else(|| format!("{}_id", to_snake_case(parent_model_name)))
    }

    /// Effective pivot table name following Laravel's alphabetical snake_case convention.
    #[must_use]
    pub fn effective_pivot_table(&self, parent_model_name: &str, target_model_name: &str) -> String {
        if let Some(table) = &self.pivot_table {
            return table.clone();
        }
        if matches!(
            self.kind,
            RelationKind::MorphToMany | RelationKind::MorphedByMany
        ) {
            let morph = self.effective_morph_name();
            return format!("{morph}s");
        }
        let a = to_snake_case(parent_model_name);
        let b = to_snake_case(target_model_name);
        if a <= b {
            format!("{a}_{b}")
        } else {
            format!("{b}_{a}")
        }
    }

    /// Effective foreign pivot key referencing the parent model.
    #[must_use]
    pub fn effective_foreign_pivot_key(&self, parent_model_name: &str) -> String {
        if let Some(key) = &self.foreign_pivot_key {
            return key.clone();
        }
        if self.kind == RelationKind::MorphToMany {
            return self.effective_morph_id();
        }
        format!("{}_id", to_snake_case(parent_model_name))
    }

    /// Effective related pivot key referencing the target model.
    #[must_use]
    pub fn effective_related_pivot_key(&self, target_model_name: &str) -> String {
        if let Some(key) = &self.related_pivot_key {
            return key.clone();
        }
        if self.kind == RelationKind::MorphedByMany {
            return self.effective_morph_id();
        }
        format!("{}_id", to_snake_case(target_model_name))
    }

    /// Effective polymorphic base name (defaults to `self.name`).
    #[must_use]
    pub fn effective_morph_name(&self) -> String {
        self.morph_name
            .clone()
            .unwrap_or_else(|| to_snake_case(&self.name))
    }

    /// Effective polymorphic type column (`"{morph_name}_type"`).
    #[must_use]
    pub fn effective_morph_type(&self) -> String {
        self.morph_type
            .clone()
            .unwrap_or_else(|| format!("{}_type", self.effective_morph_name()))
    }

    /// Effective polymorphic ID column (`"{morph_name}_id"`).
    #[must_use]
    pub fn effective_morph_id(&self) -> String {
        self.morph_id
            .clone()
            .unwrap_or_else(|| format!("{}_id", self.effective_morph_name()))
    }
}

/// Wrapper attaching pivot table columns onto a related [`GraphQLObject`] (for `@belongsToMany`,
/// `@morphToMany`, and `@morphedByMany`).
///
/// Resolving `"pivot"` returns a [`ResolvedValue::Map`] of the pivot columns; all other fields
/// and methods delegate transparently to the underlying model object.
#[derive(Debug, Clone)]
pub struct PivotObject {
    /// Underlying related model object.
    pub model: Arc<dyn GraphQLObject>,
    /// Pivot row column values exposed under `pivot { ... }` and Connection edges.
    pub pivot: BTreeMap<String, ResolvedValue>,
}

impl PivotObject {
    /// Wraps `model` together with `pivot` columns.
    #[must_use]
    pub fn new(
        model: Arc<dyn GraphQLObject>,
        pivot: BTreeMap<String, ResolvedValue>,
    ) -> Self {
        Self { model, pivot }
    }

    /// Returns a reference to the inner model object.
    #[must_use]
    pub fn inner_model(&self) -> &Arc<dyn GraphQLObject> {
        &self.model
    }
}

impl GraphQLObject for PivotObject {
    fn type_name(&self) -> &str {
        self.model.type_name()
    }

    fn resolve_field(&self, field_name: &str) -> Result<Option<ResolvedValue>> {
        if field_name == "pivot" {
            return Ok(Some(ResolvedValue::Map(self.pivot.clone())));
        }
        self.model.resolve_field(field_name)
    }

    fn as_any(&self) -> &dyn Any {
        self
    }

    fn call_method(
        &self,
        method_name: &str,
        args: &ArgumentSet,
        ctx: &dyn GraphQLContext,
    ) -> Result<Option<ResolvedValue>> {
        self.model.call_method(method_name, args, ctx)
    }
}

/// Wrapper attaching extra computed/eager-loaded fields (e.g. `<relation>_count` from `@withCount`)
/// onto a resolved [`GraphQLObject`].
#[derive(Debug, Clone)]
pub struct AnnotatedObject {
    /// Underlying model object.
    pub model: Arc<dyn GraphQLObject>,
    /// Extra computed fields checked before delegating to `model`.
    pub extra_fields: BTreeMap<String, ResolvedValue>,
}

impl AnnotatedObject {
    /// Wraps `model` with `extra_fields`.
    #[must_use]
    pub fn new(
        model: Arc<dyn GraphQLObject>,
        extra_fields: BTreeMap<String, ResolvedValue>,
    ) -> Self {
        Self {
            model,
            extra_fields,
        }
    }

    /// Adds or replaces an annotated field and returns `self`.
    #[must_use]
    pub fn with_field(mut self, name: impl Into<String>, value: ResolvedValue) -> Self {
        self.extra_fields.insert(name.into(), value);
        self
    }
}

impl GraphQLObject for AnnotatedObject {
    fn type_name(&self) -> &str {
        self.model.type_name()
    }

    fn resolve_field(&self, field_name: &str) -> Result<Option<ResolvedValue>> {
        if let Some(val) = self.extra_fields.get(field_name) {
            return Ok(Some(val.clone()));
        }
        self.model.resolve_field(field_name)
    }

    fn as_any(&self) -> &dyn Any {
        self
    }

    fn call_method(
        &self,
        method_name: &str,
        args: &ArgumentSet,
        ctx: &dyn GraphQLContext,
    ) -> Result<Option<ResolvedValue>> {
        self.model.call_method(method_name, args, ctx)
    }
}

/// Real SQL query counter backed by `laravel::db::DatabaseManager::listen`.
///
/// Attach before executing GraphQL queries in tests to assert exact SQL query counts
/// and verify anti-N+1 batch loading.
#[derive(Debug, Clone, Default)]
pub struct QueryCounter {
    queries: Arc<Mutex<Vec<String>>>,
}

impl QueryCounter {
    /// Attaches a real SQL query listener to `manager` and returns a [`QueryCounter`] handle.
    #[must_use]
    pub fn attach(manager: &DatabaseManager) -> Self {
        let queries = Arc::new(Mutex::new(Vec::new()));
        let sink = Arc::clone(&queries);
        manager.listen(move |info: &QueryInfo| {
            if let Ok(mut guard) = sink.lock() {
                guard.push(info.sql.clone());
            }
        });
        Self { queries }
    }

    /// Resolves `DatabaseManager` from `app` and attaches a [`QueryCounter`].
    pub async fn attach_app(app: &Application) -> Self {
        let manager = app.resolve::<DatabaseManager>().await;
        Self::attach(&manager)
    }

    /// Returns the number of SQL queries recorded since creation or last [`Self::reset`].
    #[must_use]
    pub fn count(&self) -> usize {
        self.queries.lock().map(|g| g.len()).unwrap_or(0)
    }

    /// Returns a snapshot of all recorded SQL strings.
    #[must_use]
    pub fn queries(&self) -> Vec<String> {
        self.queries
            .lock()
            .map(|g| g.clone())
            .unwrap_or_default()
    }

    /// Clears all recorded SQL queries.
    pub fn reset(&self) {
        if let Ok(mut guard) = self.queries.lock() {
            guard.clear();
        }
    }
}

/// Dynamic row decoded from arbitrary SQL pivot / through / aggregate queries.
#[derive(Debug, Clone, Default)]
pub(crate) struct DynamicRow {
    pub(crate) columns: BTreeMap<String, JsonValue>,
}

impl FromRow for DynamicRow {
    fn from_row(row: &AnyRow) -> laravel::Result<Self> {
        let mut columns = BTreeMap::new();
        for name in row.column_names() {
            let val = decode_any_column(row, name);
            columns.insert(name.to_owned(), val);
        }
        Ok(Self { columns })
    }
}

fn decode_any_column(row: &AnyRow, name: &str) -> JsonValue {
    if let Ok(v) = row.try_get::<Option<i64>>(name) {
        return v.map_or(JsonValue::Null, JsonValue::from);
    }
    if let Ok(v) = row.try_get::<Option<f64>>(name) {
        return v.map_or(JsonValue::Null, JsonValue::from);
    }
    if let Ok(v) = row.try_get::<Option<bool>>(name) {
        return v.map_or(JsonValue::Null, JsonValue::from);
    }
    if let Ok(v) = row.try_get::<Option<String>>(name) {
        return v.map_or(JsonValue::Null, JsonValue::String);
    }
    JsonValue::Null
}

/// Extracts a field value from a [`GraphQLObject`] as a `serde_json::Value`.
pub(crate) fn extract_object_field_json(obj: &dyn GraphQLObject, field_name: &str) -> JsonValue {
    match obj.resolve_field(field_name) {
        Ok(Some(ResolvedValue::Scalar(v))) => v,
        _ => JsonValue::Null,
    }
}

/// Normalizes a scalar key (`i64`, `String`, etc.) into a canonical string key for batch grouping.
#[must_use]
pub fn key_to_string(value: &JsonValue) -> String {
    match value {
        JsonValue::Null => String::new(),
        JsonValue::String(s) => s.clone(),
        JsonValue::Number(n) => n.to_string(),
        JsonValue::Bool(b) => b.to_string(),
        other => other.to_string(),
    }
}

/// Converts `PascalCase` or `camelCase` identifiers to `snake_case` for Laravel default FK/pivot names.
#[must_use]
pub fn to_snake_case(input: &str) -> String {
    let mut out = String::with_capacity(input.len() + 4);
    for (idx, ch) in input.chars().enumerate() {
        if ch.is_uppercase() {
            if idx > 0 && !out.ends_with('_') {
                out.push('_');
            }
            for lc in ch.to_lowercase() {
                out.push(lc);
            }
        } else {
            out.push(ch);
        }
    }
    out
}
