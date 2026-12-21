//! Dynamic SQL write (`insert`, `update`, `upsert`, `delete`, `restore`) and aggregate helpers
//! for [`ModelAdapter`](super::adapter::ModelAdapter).

use std::sync::Arc;

use laravel::context::Context;
use laravel::db::{Builder, Value as DbValue, Values as DbValues, col, table};
use serde_json::{Map as JsonMap, Value as JsonValue};

use crate::directives::TrashedMode;
use crate::error::{MeridiasBeaconError, Result};
use crate::execution::{GraphQLObject, ResolvedValue};

use super::filters::{ModelFilter, QuerySpec, json_to_db_value, parse_integer_key_db_value};
use super::model::{ErasedModel, GraphQLModel};

fn pk_db_value<M: GraphQLModel>(id: &JsonValue) -> Option<DbValue<'static>> {
    if M::has_integer_key() {
        parse_integer_key_db_value(id)
    } else {
        Some(json_to_db_value(id))
    }
}

pub(crate) async fn insert_record<M: GraphQLModel>(
    adapter: &dyn ErasedModel,
    values: &JsonMap<String, JsonValue>,
) -> Result<Arc<dyn GraphQLObject>> {
    let pk = M::primary_key();
    let (row, _has_values) = build_write_values::<M>(values, true, true);
    let tbl = table_for_model::<M>();

    let explicit_pk = values.get(pk).filter(|v| !v.is_null()).cloned();
    let target_id = if let Some(pk_val) = explicit_pk {
        tbl.insert(row).await.map_err(|err| {
            MeridiasBeaconError::internal(format!(
                "Database insert failed on `{}`: {err}",
                M::table_name()
            ))
        })?;
        pk_val
    } else {
        let inserted_id = tbl.insert_get_id(row, pk).await.map_err(|err| {
            MeridiasBeaconError::internal(format!(
                "Database insert failed on `{}`: {err}",
                M::table_name()
            ))
        })?;
        JsonValue::from(inserted_id)
    };

    adapter
        .find_by_pk_with_trashed(&target_id, TrashedMode::With)
        .await?
        .ok_or_else(|| {
            MeridiasBeaconError::Execution(format!(
                "Inserted row `{target_id}` on `{}` could not be reloaded.",
                M::table_name()
            ))
        })
}

pub(crate) async fn update_record<M: GraphQLModel>(
    adapter: &dyn ErasedModel,
    id: &JsonValue,
    values: &JsonMap<String, JsonValue>,
) -> Result<Option<Arc<dyn GraphQLObject>>> {
    let existing = adapter
        .find_by_pk_with_trashed(id, TrashedMode::Without)
        .await?;
    let Some(existing_obj) = existing else {
        return Ok(None);
    };

    let (row, has_values) = build_write_values::<M>(values, false, false);
    if has_values {
        let pk = M::primary_key();
        let Some(pk_val) = pk_db_value::<M>(id) else {
            return Ok(None);
        };
        table_for_model::<M>()
            .filter(col(pk).eq(pk_val))
            .update(row)
            .await
            .map_err(|err| {
                MeridiasBeaconError::internal(format!(
                    "Database update failed on `{}`: {err}",
                    M::table_name()
                ))
            })?;
    }

    let reloaded = adapter
        .find_by_pk_with_trashed(id, TrashedMode::Without)
        .await?;
    Ok(reloaded.or(Some(existing_obj)))
}

pub(crate) async fn upsert_record<M: GraphQLModel>(
    adapter: &dyn ErasedModel,
    values: &JsonMap<String, JsonValue>,
    unique_by: Option<&[String]>,
) -> Result<Arc<dyn GraphQLObject>> {
    let pk = M::primary_key();

    let existing = if let Some(cols) = unique_by
        && !cols.is_empty()
    {
        let mut spec = QuerySpec::new()
            .with_trashed(TrashedMode::Without)
            .without_all_global_scopes();
        let mut has_all_keys = true;
        for col_name in cols {
            if let Some(v) = values.get(col_name).filter(|v| !v.is_null()) {
                spec = spec.with_filter(ModelFilter::Eq {
                    column: col_name.clone(),
                    value: v.clone(),
                });
            } else {
                has_all_keys = false;
                break;
            }
        }
        if has_all_keys {
            adapter.fetch_first(&spec).await?
        } else {
            None
        }
    } else if let Some(pk_val) = values.get(pk).filter(|v| !v.is_null()) {
        adapter
            .find_by_pk_with_trashed(pk_val, TrashedMode::Without)
            .await?
    } else {
        None
    };

    if let Some(found) = existing {
        let existing_id = match found.resolve_field(pk)? {
            Some(ResolvedValue::Scalar(v)) => v,
            _ => values.get(pk).cloned().unwrap_or(JsonValue::Null),
        };
        if let Some(updated) = adapter.update_record(&existing_id, values).await? {
            return Ok(updated);
        }
    }

    adapter.insert_record(values).await
}

pub(crate) async fn delete_record<M: GraphQLModel>(
    adapter: &dyn ErasedModel,
    id: &JsonValue,
    force: bool,
) -> Result<Option<Arc<dyn GraphQLObject>>> {
    let pk = M::primary_key();

    if !force
        && let Some(deleted_col) = M::soft_delete_column()
    {
        let existing = adapter
            .find_by_pk_with_trashed(id, TrashedMode::Without)
            .await?;
        if existing.is_none() {
            return Ok(None);
        }

        let now_str = current_timestamp_string();
        let mut row = DbValues::new().set(deleted_col, DbValue::Text(Some(now_str.clone().into())));
        if M::has_timestamps() {
            row = append_updated_at::<M>(row, now_str);
        }

        let Some(pk_val) = pk_db_value::<M>(id) else {
            return Ok(None);
        };
        table_for_model::<M>()
            .filter(col(pk).eq(pk_val))
            .update(row)
            .await
            .map_err(|err| {
                MeridiasBeaconError::internal(format!(
                    "Database soft-delete failed on `{}`: {err}",
                    M::table_name()
                ))
            })?;

        return adapter
            .find_by_pk_with_trashed(id, TrashedMode::With)
            .await;
    }

    let existing = adapter
        .find_by_pk_with_trashed(id, TrashedMode::With)
        .await?;
    let Some(deleted_obj) = existing else {
        return Ok(None);
    };

    let Some(pk_val) = pk_db_value::<M>(id) else {
        return Ok(None);
    };
    table_for_model::<M>()
        .filter(col(pk).eq(pk_val))
        .delete()
        .await
        .map_err(|err| {
            MeridiasBeaconError::internal(format!(
                "Database delete failed on `{}`: {err}",
                M::table_name()
            ))
        })?;

    Ok(Some(deleted_obj))
}

pub(crate) async fn restore_record<M: GraphQLModel>(
    adapter: &dyn ErasedModel,
    id: &JsonValue,
) -> Result<Option<Arc<dyn GraphQLObject>>> {
    let Some(deleted_col) = M::soft_delete_column() else {
        return Err(MeridiasBeaconError::directive(format!(
            "Model `{}` does not support soft deletes (`@restore`).",
            M::model_name()
        )));
    };

    let existing = adapter
        .find_by_pk_with_trashed(id, TrashedMode::With)
        .await?;
    if existing.is_none() {
        return Ok(None);
    }

    let mut row = DbValues::new().set(deleted_col, DbValue::Text(None));
    if M::has_timestamps() {
        row = append_updated_at::<M>(row, current_timestamp_string());
    }

    let pk = M::primary_key();
    let Some(pk_val) = pk_db_value::<M>(id) else {
        return Ok(None);
    };
    table_for_model::<M>()
        .filter(col(pk).eq(pk_val))
        .update(row)
        .await
        .map_err(|err| {
            MeridiasBeaconError::internal(format!(
                "Database restore failed on `{}`: {err}",
                M::table_name()
            ))
        })?;

    adapter
        .find_by_pk_with_trashed(id, TrashedMode::Without)
        .await
}

pub(crate) fn numeric_aggregate_to_json(value: Option<f64>) -> JsonValue {
    match value {
        None => JsonValue::Null,
        Some(v) => {
            if v.is_finite()
                && v.fract() == 0.0
                && v >= (i64::MIN as f64)
                && v <= (i64::MAX as f64)
            {
                JsonValue::from(v as i64)
            } else {
                JsonValue::from(v)
            }
        }
    }
}

fn append_updated_at<M: GraphQLModel>(row: DbValues, now_str: String) -> DbValues {
    let updated_col = M::META
        .updated_at
        .as_ref()
        .map_or("updated_at", |s| s.name);
    if has_model_column::<M>(updated_col) {
        row.set(updated_col, DbValue::Text(Some(now_str.into())))
    } else {
        row
    }
}

fn table_for_model<M: GraphQLModel>() -> Builder {
    let builder = table(M::table_name());
    if let Some(conn) = M::connection_name() {
        builder.connection(conn)
    } else {
        builder
    }
}

fn has_model_column<M: GraphQLModel>(col_name: &str) -> bool {
    M::META.columns.iter().any(|c| c.name == col_name)
}

fn current_timestamp_string() -> String {
    if Context::current().is_some() {
        laravel::now().timestamp().to_string()
    } else {
        laravel::time::Timestamp::now().to_string()
    }
}

fn build_write_values<M: GraphQLModel>(
    values: &JsonMap<String, JsonValue>,
    include_pk: bool,
    is_insert: bool,
) -> (DbValues, bool) {
    let pk = M::primary_key();
    let mut row = DbValues::new();
    let mut has_values = false;

    for col_meta in M::META.columns {
        if !include_pk && col_meta.name == pk {
            continue;
        }
        let val = values
            .get(col_meta.name)
            .or_else(|| values.get(col_meta.field));
        if let Some(v) = val {
            if include_pk && col_meta.name == pk && v.is_null() {
                continue;
            }
            row = row.set(col_meta.name, json_to_db_value(v));
            has_values = true;
        }
    }

    if M::has_timestamps() {
        let now_str = current_timestamp_string();
        if is_insert {
            let created_col = M::META
                .created_at
                .as_ref()
                .map_or("created_at", |s| s.name);
            if has_model_column::<M>(created_col) && !values.contains_key(created_col) {
                row = row.set(created_col, DbValue::Text(Some(now_str.clone().into())));
                has_values = true;
            }
        }
        let updated_col = M::META
            .updated_at
            .as_ref()
            .map_or("updated_at", |s| s.name);
        if has_model_column::<M>(updated_col) && !values.contains_key(updated_col) {
            row = row.set(updated_col, DbValue::Text(Some(now_str.into())));
            has_values = true;
        }
    }

    (row, has_values)
}
