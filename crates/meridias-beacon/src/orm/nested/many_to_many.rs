//! Nested mutation handler for `BelongsToMany`, `MorphToMany`, and `MorphedByMany` relations.

use std::collections::BTreeSet;
use std::sync::Arc;

use laravel::db::{Builder as DbBuilder, Value as DbValue, Values as DbValues, col, table};
use serde_json::{Map as JsonMap, Value as JsonValue};

use crate::directives::TrashedMode;
use crate::error::{MeridiasBeaconError, Result};
use crate::execution::GraphQLObject;

use super::super::filters::json_to_db_value;
use super::super::relations::{DynamicRow, RelationSpec, extract_object_field_json, key_to_string};
use super::super::{ErasedModel, ModelRegistry, RelationKind};
use super::{
    ResolveNested, expect_object_list, extract_id_list, find_record_by_column, find_record_by_pk,
    not_related_error, resolve_target_model,
};

/// Nested mutation handler for `BelongsToMany`, `MorphToMany`, and `MorphedByMany` relations
/// (`create`, `update`, `upsert`, `delete`, `connect`, `disconnect`, `sync`,
/// `syncWithoutDetaching`), with full pivot column support for both
/// `{ id, ...pivot }` and `{ id, pivot: { ... } }` input shapes.
#[derive(Debug, Clone, Copy, Default)]
pub struct NestedManyToMany;

impl NestedManyToMany {
    /// Executes all `BelongsToMany` / `MorphToMany` / `MorphedByMany` nested operations for `parent_obj`.
    pub async fn apply_post_save(
        models: &ModelRegistry,
        parent_model: &dyn ErasedModel,
        parent_obj: &dyn GraphQLObject,
        spec: &RelationSpec,
        payload: &JsonMap<String, JsonValue>,
    ) -> Result<()> {
        let target = resolve_target_model(models, spec, parent_model.model_name())?;
        let ctx = PivotContext::from_spec(parent_model, parent_obj, target.as_ref(), spec);

        for (op, val) in payload {
            if val.is_null() {
                continue;
            }
            match op.as_str() {
                "create" => {
                    Self::create(models, target.as_ref(), spec, val, &ctx).await?;
                }
                "update" => {
                    Self::update(models, target.as_ref(), spec, val, &ctx).await?;
                }
                "upsert" => {
                    Self::upsert(models, target.as_ref(), spec, val, &ctx).await?;
                }
                "delete" => {
                    Self::delete(target.as_ref(), spec, val, &ctx).await?;
                }
                "connect" => {
                    Self::connect(target.as_ref(), spec, val, &ctx).await?;
                }
                "disconnect" => {
                    Self::disconnect(target.as_ref(), spec, val, &ctx).await?;
                }
                "sync" => {
                    Self::sync(target.as_ref(), spec, val, &ctx).await?;
                }
                "syncWithoutDetaching" | "sync_without_detaching" => {
                    Self::sync_without_detaching(target.as_ref(), spec, val, &ctx).await?;
                }
                other => {
                    return Err(MeridiasBeaconError::directive(format!(
                        "Unsupported ManyToMany nested mutation operation `{other}` on `{}.{}`.",
                        parent_model.model_name(),
                        spec.name
                    )));
                }
            }
        }

        Ok(())
    }

    /// Creates target records recursively and attaches pivot rows (with optional pivot columns).
    pub async fn create(
        models: &ModelRegistry,
        target: &dyn ErasedModel,
        spec: &RelationSpec,
        val: &JsonValue,
        ctx: &PivotContext,
    ) -> Result<Vec<Arc<dyn GraphQLObject>>> {
        let items = expect_object_list(val, &spec.name, "create")?;
        let mut created = Vec::with_capacity(items.len());
        for item in items {
            let (target_input, pivot_cols) = split_target_and_pivot(target, spec, &item);
            let obj = ResolveNested::create_in_tx(models, target, &target_input).await?;
            let target_key_val = extract_object_field_json(obj.as_ref(), &ctx.owner_key);
            ctx.insert_pivot_row(&target_key_val, &pivot_cols).await?;
            created.push(obj);
        }
        Ok(created)
    }

    /// Updates target records recursively and updates (or inserts) pivot columns when provided,
    /// rejecting any target ID not linked to the parent via the pivot table.
    pub async fn update(
        models: &ModelRegistry,
        target: &dyn ErasedModel,
        spec: &RelationSpec,
        val: &JsonValue,
        ctx: &PivotContext,
    ) -> Result<Vec<Arc<dyn GraphQLObject>>> {
        let items = expect_object_list(val, &spec.name, "update")?;
        if items.is_empty() {
            return Ok(Vec::new());
        }

        let target_pk = target.primary_key();
        let related_keys = ctx.related_keys_set().await?;
        let mut validated = Vec::with_capacity(items.len());

        for item in items {
            let (mut target_input, pivot_cols) = split_target_and_pivot(target, spec, &item);
            let given_id = target_input
                .get(target_pk)
                .filter(|v| !v.is_null())
                .ok_or_else(|| {
                    MeridiasBeaconError::Execution(format!(
                        "@update on model [{}] requires primary key argument `{target_pk}`.",
                        target.model_name()
                    ))
                })?
                .clone();

            let is_related = if ctx.owner_key == target_pk {
                related_keys.contains(&key_to_string(&given_id))
            } else {
                find_record_by_pk(target, &given_id, TrashedMode::Without)
                    .await?
                    .is_some_and(|obj| {
                        let owner_val = extract_object_field_json(obj.as_ref(), &ctx.owner_key);
                        related_keys.contains(&key_to_string(&owner_val))
                    })
            };
            if !is_related {
                return Err(not_related_error());
            }

            target_input.insert(target_pk.to_owned(), given_id);
            validated.push((target_input, pivot_cols));
        }

        let mut updated = Vec::with_capacity(validated.len());
        for (target_input, pivot_cols) in validated {
            let obj = ResolveNested::update_in_tx(models, target, &target_input).await?;
            let target_key_val = extract_object_field_json(obj.as_ref(), &ctx.owner_key);
            if !pivot_cols.is_empty() {
                ctx.upsert_pivot_row(&target_key_val, &pivot_cols).await?;
            }
            updated.push(obj);
        }
        Ok(updated)
    }

    /// Upserts target records recursively and ensures pivot rows exist (updating pivot columns if any),
    /// rejecting any explicit ID that already exists outside this parent relation (including soft-deleted rows).
    pub async fn upsert(
        models: &ModelRegistry,
        target: &dyn ErasedModel,
        spec: &RelationSpec,
        val: &JsonValue,
        ctx: &PivotContext,
    ) -> Result<Vec<Arc<dyn GraphQLObject>>> {
        let items = expect_object_list(val, &spec.name, "upsert")?;
        if items.is_empty() {
            return Ok(Vec::new());
        }

        let target_pk = target.primary_key();
        let related_keys = ctx.related_keys_set().await?;
        let mut validated = Vec::with_capacity(items.len());

        for item in items {
            let (target_input, pivot_cols) = split_target_and_pivot(target, spec, &item);
            if let Some(given_id) = target_input.get(target_pk).filter(|v| !v.is_null()) {
                if ctx.owner_key == target_pk {
                    if !related_keys.contains(&key_to_string(given_id))
                        && find_record_by_pk(target, given_id, TrashedMode::With)
                            .await?
                            .is_some()
                    {
                        return Err(not_related_error());
                    }
                } else if let Some(found) =
                    find_record_by_pk(target, given_id, TrashedMode::With).await?
                {
                    let owner_val = extract_object_field_json(found.as_ref(), &ctx.owner_key);
                    if !related_keys.contains(&key_to_string(&owner_val)) {
                        return Err(not_related_error());
                    }
                }
            } else if ctx.owner_key != target_pk
                && let Some(given_owner) =
                    target_input.get(&ctx.owner_key).filter(|v| !v.is_null())
                && !related_keys.contains(&key_to_string(given_owner))
                && find_record_by_column(target, &ctx.owner_key, given_owner)
                    .await?
                    .is_some()
            {
                return Err(not_related_error());
            }
            validated.push((target_input, pivot_cols));
        }

        let mut saved = Vec::with_capacity(validated.len());
        for (target_input, pivot_cols) in validated {
            let obj = ResolveNested::upsert_in_tx(models, target, &target_input, None).await?;
            let target_key_val = extract_object_field_json(obj.as_ref(), &ctx.owner_key);
            ctx.upsert_pivot_row(&target_key_val, &pivot_cols).await?;
            saved.push(obj);
        }
        Ok(saved)
    }

    /// Detaches the pivot rows and deletes the target records for the specified IDs,
    /// rejecting any ID not linked to the parent via the pivot table.
    pub async fn delete(
        target: &dyn ErasedModel,
        spec: &RelationSpec,
        val: &JsonValue,
        ctx: &PivotContext,
    ) -> Result<Vec<Arc<dyn GraphQLObject>>> {
        let target_pk = target.primary_key();
        let ids = extract_id_list(val, &ctx.owner_key, &spec.name, "delete")?;
        if ids.is_empty() {
            return Ok(Vec::new());
        }

        let related_keys = ctx.related_keys_set().await?;
        let mut validated = Vec::with_capacity(ids.len());
        for id in ids {
            let existing = find_record_by_column(target, &ctx.owner_key, &id)
                .await?
                .ok_or_else(not_related_error)?;
            let key_for_pivot = extract_object_field_json(existing.as_ref(), &ctx.owner_key);
            if !related_keys.contains(&key_to_string(&key_for_pivot)) {
                return Err(not_related_error());
            }
            let pk_val = extract_object_field_json(existing.as_ref(), target_pk);
            validated.push((key_for_pivot, pk_val));
        }

        let mut deleted = Vec::with_capacity(validated.len());
        for (key_for_pivot, pk_val) in validated {
            ctx.delete_pivot_for_related(&key_for_pivot).await?;
            if let Some(removed) = target.delete_record(&pk_val, false).await? {
                deleted.push(removed);
            }
        }
        Ok(deleted)
    }

    /// Attaches existing target records (with optional pivot columns in `{ id, ...pivot }` or
    /// `{ id, pivot: { ... } }` format), validating each target exists.
    pub async fn connect(
        target: &dyn ErasedModel,
        spec: &RelationSpec,
        val: &JsonValue,
        ctx: &PivotContext,
    ) -> Result<()> {
        let entries = parse_pivot_entries(val, &ctx.owner_key, &spec.name, "connect")?;
        let mut validated = Vec::with_capacity(entries.len());
        for (raw_id, pivot_cols) in entries {
            let existing = find_record_by_column(target, &ctx.owner_key, &raw_id)
                .await?
                .ok_or_else(|| {
                    MeridiasBeaconError::model_not_found(
                        target.model_name(),
                        format!(
                            "Cannot connect ManyToMany `{}`: target [{}] with `{}` = {raw_id} not found.",
                            spec.name,
                            target.model_name(),
                            ctx.owner_key
                        ),
                    )
                })?;
            let owner_val = extract_object_field_json(existing.as_ref(), &ctx.owner_key);
            validated.push((owner_val, pivot_cols));
        }

        for (owner_val, pivot_cols) in validated {
            ctx.insert_pivot_row(&owner_val, &pivot_cols).await?;
        }
        Ok(())
    }

    /// Detaches the specified target IDs from the pivot table without deleting target records,
    /// rejecting any ID not linked to the parent via the pivot table.
    pub async fn disconnect(
        target: &dyn ErasedModel,
        spec: &RelationSpec,
        val: &JsonValue,
        ctx: &PivotContext,
    ) -> Result<()> {
        let ids = extract_id_list(val, &ctx.owner_key, &spec.name, "disconnect")?;
        if ids.is_empty() {
            return Ok(());
        }

        let related_keys = ctx.related_keys_set().await?;
        let mut resolved_ids = Vec::with_capacity(ids.len());
        for id in ids {
            let resolved_id = find_record_by_column(target, &ctx.owner_key, &id)
                .await?
                .map(|obj| extract_object_field_json(obj.as_ref(), &ctx.owner_key))
                .unwrap_or(id);
            if !related_keys.contains(&key_to_string(&resolved_id)) {
                return Err(not_related_error());
            }
            resolved_ids.push(resolved_id);
        }

        for resolved_id in resolved_ids {
            ctx.delete_pivot_for_related(&resolved_id).await?;
        }
        Ok(())
    }

    /// Synchronizes pivot links for `parent_obj`: detaches omitted targets, attaches missing
    /// targets, and updates pivot columns on already-attached targets.
    pub async fn sync(
        target: &dyn ErasedModel,
        spec: &RelationSpec,
        val: &JsonValue,
        ctx: &PivotContext,
    ) -> Result<()> {
        let entries = parse_pivot_entries(val, &ctx.owner_key, &spec.name, "sync")?;
        let mut validated = Vec::with_capacity(entries.len());
        let mut desired_keys = BTreeSet::new();
        for (raw_id, pivot_cols) in entries {
            let existing = find_record_by_column(target, &ctx.owner_key, &raw_id)
                .await?
                .ok_or_else(|| {
                    MeridiasBeaconError::model_not_found(
                        target.model_name(),
                        format!(
                            "Cannot sync ManyToMany `{}`: target [{}] with `{}` = {raw_id} not found.",
                            spec.name,
                            target.model_name(),
                            ctx.owner_key
                        ),
                    )
                })?;
            let owner_val = extract_object_field_json(existing.as_ref(), &ctx.owner_key);
            desired_keys.insert(key_to_string(&owner_val));
            validated.push((owner_val, pivot_cols));
        }

        let existing_rows = ctx.fetch_existing_pivot_rows().await?;
        let mut existing_keys = BTreeSet::new();
        for row in &existing_rows {
            if let Some(rel_val) = row.columns.get(&ctx.related_pivot_key) {
                let k = key_to_string(rel_val);
                if !desired_keys.contains(&k) {
                    ctx.delete_pivot_for_related(rel_val).await?;
                } else {
                    existing_keys.insert(k);
                }
            }
        }

        for (owner_val, pivot_cols) in validated {
            let k = key_to_string(&owner_val);
            if existing_keys.contains(&k) {
                if !pivot_cols.is_empty() {
                    ctx.update_pivot_row(&owner_val, &pivot_cols).await?;
                }
            } else {
                ctx.insert_pivot_row(&owner_val, &pivot_cols).await?;
                existing_keys.insert(k);
            }
        }

        Ok(())
    }

    /// Attaches missing target IDs and updates pivot columns on existing target IDs
    /// **without** detaching omitted pivot rows.
    pub async fn sync_without_detaching(
        target: &dyn ErasedModel,
        spec: &RelationSpec,
        val: &JsonValue,
        ctx: &PivotContext,
    ) -> Result<()> {
        let entries =
            parse_pivot_entries(val, &ctx.owner_key, &spec.name, "syncWithoutDetaching")?;
        let mut validated = Vec::with_capacity(entries.len());
        for (raw_id, pivot_cols) in entries {
            let existing = find_record_by_column(target, &ctx.owner_key, &raw_id)
                .await?
                .ok_or_else(|| {
                    MeridiasBeaconError::model_not_found(
                        target.model_name(),
                        format!(
                            "Cannot syncWithoutDetaching ManyToMany `{}`: target [{}] with `{}` = {raw_id} not found.",
                            spec.name,
                            target.model_name(),
                            ctx.owner_key
                        ),
                    )
                })?;
            let owner_val = extract_object_field_json(existing.as_ref(), &ctx.owner_key);
            validated.push((owner_val, pivot_cols));
        }

        let existing_rows = ctx.fetch_existing_pivot_rows().await?;
        let mut existing_keys: BTreeSet<String> = existing_rows
            .iter()
            .filter_map(|r| r.columns.get(&ctx.related_pivot_key))
            .map(key_to_string)
            .collect();

        for (owner_val, pivot_cols) in validated {
            let k = key_to_string(&owner_val);
            if existing_keys.contains(&k) {
                if !pivot_cols.is_empty() {
                    ctx.update_pivot_row(&owner_val, &pivot_cols).await?;
                }
            } else {
                ctx.insert_pivot_row(&owner_val, &pivot_cols).await?;
                existing_keys.insert(k);
            }
        }

        Ok(())
    }
}

/// Resolved pivot table metadata for [`NestedManyToMany`] operations.
#[derive(Debug, Clone)]
pub struct PivotContext {
    /// Target model's owner/related key column (defaults to target PK).
    pub owner_key: String,
    /// Optional database connection name.
    pub connection: Option<String>,
    /// Pivot/join table name.
    pub pivot_table: String,
    /// Pivot column referencing the parent model.
    pub foreign_pivot_key: String,
    /// Pivot column referencing the target model.
    pub related_pivot_key: String,
    /// Parent model's local key value.
    pub parent_key_val: JsonValue,
    /// Optional polymorphic `(morph_type_col, morph_type_val)` filter for `MorphToMany`/`MorphedByMany`.
    pub morph_filter: Option<(String, String)>,
}

impl PivotContext {
    fn from_spec(
        parent_model: &dyn ErasedModel,
        parent_obj: &dyn GraphQLObject,
        target: &dyn ErasedModel,
        spec: &RelationSpec,
    ) -> Self {
        let local_key = spec.effective_local_key(parent_model.primary_key());
        let parent_key_val = extract_object_field_json(parent_obj, local_key);
        let owner_key = spec.effective_owner_key(target.primary_key()).to_owned();
        let pivot_table =
            spec.effective_pivot_table(parent_model.model_name(), target.model_name());
        let foreign_pivot_key = spec.effective_foreign_pivot_key(parent_model.model_name());
        let related_pivot_key = spec.effective_related_pivot_key(target.model_name());

        let morph_filter = match spec.kind {
            RelationKind::MorphToMany => Some((
                spec.effective_morph_type(),
                parent_model.morph_name().to_owned(),
            )),
            RelationKind::MorphedByMany => Some((
                spec.effective_morph_type(),
                target.morph_name().to_owned(),
            )),
            _ => None,
        };

        Self {
            owner_key,
            connection: parent_model.connection_name().map(str::to_owned),
            pivot_table,
            foreign_pivot_key,
            related_pivot_key,
            parent_key_val,
            morph_filter,
        }
    }

    fn base_table(&self) -> DbBuilder {
        let builder = table(self.pivot_table.as_str());
        if let Some(conn) = &self.connection {
            builder.connection(conn.as_str())
        } else {
            builder
        }
    }

    fn scoped_query(&self) -> DbBuilder {
        let mut q = self
            .base_table()
            .filter(col(&self.foreign_pivot_key).eq(json_to_db_value(&self.parent_key_val)));
        if let Some((morph_col, morph_val)) = &self.morph_filter {
            q = q.filter(col(morph_col).eq(morph_val.as_str()));
        }
        q
    }

    async fn fetch_existing_pivot_rows(&self) -> Result<Vec<DynamicRow>> {
        self.scoped_query().get().await.map_err(|err| {
            MeridiasBeaconError::Execution(format!(
                "Failed to query pivot table `{}`: {err}",
                self.pivot_table
            ))
        })
    }

    async fn related_keys_set(&self) -> Result<BTreeSet<String>> {
        let rows = self.fetch_existing_pivot_rows().await?;
        Ok(rows
            .into_iter()
            .filter_map(|row| row.columns.get(&self.related_pivot_key).map(key_to_string))
            .collect())
    }

    async fn insert_pivot_row(
        &self,
        related_val: &JsonValue,
        pivot_cols: &JsonMap<String, JsonValue>,
    ) -> Result<()> {
        let mut row = DbValues::new()
            .set(
                self.foreign_pivot_key.as_str(),
                json_to_db_value(&self.parent_key_val),
            )
            .set(self.related_pivot_key.as_str(), json_to_db_value(related_val));

        if let Some((morph_col, morph_val)) = &self.morph_filter {
            row = row.set(
                morph_col.as_str(),
                DbValue::Text(Some(morph_val.clone().into())),
            );
        }

        for (k, v) in pivot_cols {
            if k == &self.foreign_pivot_key || k == &self.related_pivot_key {
                continue;
            }
            if let Some((morph_col, _)) = &self.morph_filter
                && k == morph_col
            {
                continue;
            }
            row = row.set(k.as_str(), json_to_db_value(v));
        }

        self.base_table().insert(row).await.map_err(|err| {
            MeridiasBeaconError::Execution(format!(
                "Failed to insert pivot row into `{}`: {err}",
                self.pivot_table
            ))
        })?;
        Ok(())
    }

    async fn update_pivot_row(
        &self,
        related_val: &JsonValue,
        pivot_cols: &JsonMap<String, JsonValue>,
    ) -> Result<()> {
        if pivot_cols.is_empty() {
            return Ok(());
        }
        let mut row = DbValues::new();
        let mut has_cols = false;
        for (k, v) in pivot_cols {
            if k == &self.foreign_pivot_key || k == &self.related_pivot_key {
                continue;
            }
            if let Some((morph_col, _)) = &self.morph_filter
                && k == morph_col
            {
                continue;
            }
            row = row.set(k.as_str(), json_to_db_value(v));
            has_cols = true;
        }
        if !has_cols {
            return Ok(());
        }

        self.scoped_query()
            .filter(col(&self.related_pivot_key).eq(json_to_db_value(related_val)))
            .update(row)
            .await
            .map_err(|err| {
                MeridiasBeaconError::Execution(format!(
                    "Failed to update pivot row in `{}`: {err}",
                    self.pivot_table
                ))
            })?;
        Ok(())
    }

    async fn upsert_pivot_row(
        &self,
        related_val: &JsonValue,
        pivot_cols: &JsonMap<String, JsonValue>,
    ) -> Result<()> {
        let existing: Vec<DynamicRow> = self
            .scoped_query()
            .filter(col(&self.related_pivot_key).eq(json_to_db_value(related_val)))
            .get()
            .await
            .map_err(|err| {
                MeridiasBeaconError::Execution(format!(
                    "Failed to check pivot row in `{}`: {err}",
                    self.pivot_table
                ))
            })?;

        if existing.is_empty() {
            self.insert_pivot_row(related_val, pivot_cols).await
        } else {
            self.update_pivot_row(related_val, pivot_cols).await
        }
    }

    async fn delete_pivot_for_related(&self, related_val: &JsonValue) -> Result<()> {
        self.scoped_query()
            .filter(col(&self.related_pivot_key).eq(json_to_db_value(related_val)))
            .delete()
            .await
            .map_err(|err| {
                MeridiasBeaconError::Execution(format!(
                    "Failed to delete pivot row from `{}`: {err}",
                    self.pivot_table
                ))
            })?;
        Ok(())
    }
}

fn parse_pivot_entries(
    val: &JsonValue,
    owner_key: &str,
    relation_name: &str,
    op_name: &str,
) -> Result<Vec<(JsonValue, JsonMap<String, JsonValue>)>> {
    let raw_items: Vec<&JsonValue> = match val {
        JsonValue::Array(items) => items.iter().collect(),
        JsonValue::Null => Vec::new(),
        single => vec![single],
    };

    let mut out = Vec::with_capacity(raw_items.len());
    for item in raw_items {
        match item {
            JsonValue::Object(map) => {
                let id = map
                    .get(owner_key)
                    .or_else(|| map.get("id"))
                    .filter(|v| !v.is_null())
                    .cloned()
                    .ok_or_else(|| {
                        MeridiasBeaconError::Execution(format!(
                            "ManyToMany `{op_name}` on `{relation_name}` requires `{owner_key}` or `id` on each item."
                        ))
                    })?;

                let mut pivot_cols = JsonMap::new();
                if let Some(JsonValue::Object(nested_pivot)) = map.get("pivot") {
                    for (k, v) in nested_pivot {
                        pivot_cols.insert(k.clone(), v.clone());
                    }
                }
                for (k, v) in map {
                    if k != "id" && k != owner_key && k != "pivot" {
                        pivot_cols.insert(k.clone(), v.clone());
                    }
                }
                out.push((id, pivot_cols));
            }
            JsonValue::Null => {
                return Err(MeridiasBeaconError::Execution(format!(
                    "ManyToMany `{op_name}` on `{relation_name}` received null item."
                )));
            }
            scalar => out.push((scalar.clone(), JsonMap::new())),
        }
    }
    Ok(out)
}

fn split_target_and_pivot(
    target: &dyn ErasedModel,
    spec: &RelationSpec,
    item: &JsonMap<String, JsonValue>,
) -> (JsonMap<String, JsonValue>, JsonMap<String, JsonValue>) {
    let mut target_input = JsonMap::new();
    let mut pivot_cols = JsonMap::new();

    if let Some(JsonValue::Object(nested_pivot)) = item.get("pivot") {
        for (k, v) in nested_pivot {
            pivot_cols.insert(k.clone(), v.clone());
        }
    }

    let target_columns: BTreeSet<&str> = target
        .columns()
        .into_iter()
        .flat_map(|c| [c.name, c.field])
        .collect();

    for (k, v) in item {
        if k == "pivot" {
            continue;
        }
        let is_declared_pivot = spec.pivot_columns.iter().any(|p| p == k);
        let is_target_member =
            target_columns.contains(k.as_str()) || target.relation_spec(k).is_some();

        if is_declared_pivot && !is_target_member {
            pivot_cols.insert(k.clone(), v.clone());
        } else {
            target_input.insert(k.clone(), v.clone());
        }
    }

    (target_input, pivot_cols)
}
