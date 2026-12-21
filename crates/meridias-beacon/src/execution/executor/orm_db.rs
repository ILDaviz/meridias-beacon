//! Database-backed ORM directive resolvers (`@all`, `@find`, `@first`, `@count`,
//! `@aggregate`, `@paginate`, nested mutations, existence directives, and relations).

use std::sync::Arc;

use apollo_compiler::ast::{Directive, Type as AstType};
use apollo_compiler::executable::Field;
use apollo_compiler::schema::ExtendedType;
use apollo_compiler::validation::Valid;
use apollo_compiler::ExecutableDocument;
use serde_json::{Map as JsonMap, Value as JsonValue};

use crate::error::{MeridiasBeaconError, Result};
use crate::orm::{
    AggregateFunction, ErasedModel, ExistenceAction, ModifyModelExistenceDirective, ResolveNested,
    TransactionalMutations,
};

use super::OrmResolveParams;
use crate::execution::arguments::ArgumentSet;
use crate::execution::batching::{
    RelationAggregateParams, RelationCountParams, RelationResolveParams,
};
use crate::execution::context::GraphQLContext;
use crate::execution::schema::{
    ArgumentMap, ExecutableSchema, QueryAuthContext, directive_bool_arg,
    directive_enum_or_string_arg, directive_string_arg,
};
use crate::execution::value::ResolvedValue;

fn resolve_model_for_directive<'a>(
    schema: &'a ExecutableSchema,
    field: &Field,
    directive: &Directive,
    allow_return_type_fallback: bool,
) -> Result<&'a Arc<dyn ErasedModel>> {
    let model_name = if let Some(explicit) = directive_string_arg(directive, "model") {
        explicit
    } else if allow_return_type_fallback {
        let return_ty = field.ty().inner_named_type().as_str();
        if let Some(ExtendedType::Object(obj)) = schema.schema().types.get(return_ty)
            && let Some(model_dir) = obj.directives.get("model")
            && let Some(class_name) = directive_string_arg(&model_dir.node, "class")
        {
            class_name
        } else {
            return_ty.to_owned()
        }
    } else {
        return Err(MeridiasBeaconError::definition(format!(
            "@{} on field `{}` requires a `model` argument",
            directive.name, field.name
        )));
    };

    schema.models().get(&model_name).ok_or_else(|| {
        MeridiasBeaconError::definition(format!(
            "Model `{model_name}` referenced by @{} on field `{}` is not registered",
            directive.name, field.name
        ))
    })
}

fn apply_select_projection(
    schema: &ExecutableSchema,
    doc: Option<&Valid<ExecutableDocument>>,
    field: &Field,
    items_path: &[&str],
    model: &dyn ErasedModel,
    variables: &JsonMap<String, JsonValue>,
    spec: &mut crate::orm::QuerySpec,
) {
    if !schema.uses_select_projection() {
        return;
    }
    spec.select_columns = crate::select::SelectColumns::resolve_columns_for_field(
        schema.schema(),
        doc,
        field,
        items_path,
        model,
        variables,
        schema.has_custom_select_override(),
    );
}

#[allow(clippy::too_many_arguments)]
pub(super) async fn resolve_all_directive(
    schema: &ExecutableSchema,
    doc: Option<&Valid<ExecutableDocument>>,
    parent_type: &str,
    field: &Field,
    all_dir: &Directive,
    argument_set: &ArgumentSet,
    variables: &JsonMap<String, JsonValue>,
    query_auth: &QueryAuthContext,
    context: &dyn GraphQLContext,
) -> Result<ResolvedValue> {
    #[cfg(feature = "search")]
    {
        let search_model = directive_string_arg(all_dir, "model")
            .unwrap_or_else(|| crate::execution::ecosystem::infer_search_model_name(schema, field));
        if let Some(val) = crate::execution::ecosystem::try_resolve_search_list(
            schema,
            &search_model,
            field,
            argument_set,
            context,
        )
        .await?
        {
            return Ok(val);
        }
    }
    #[cfg(not(feature = "search"))]
    let _ = context;

    let model = resolve_model_for_directive(schema, field, all_dir, true)?;
    let mut spec = crate::execution::batching::build_query_spec_with_auth(
        schema,
        Some(parent_type),
        field,
        argument_set,
        Some(model),
        false,
        Some(query_auth),
    )?;
    apply_select_projection(schema, doc, field, &[], model.as_ref(), variables, &mut spec);
    let rows = model.query_all_with_models(&spec, schema.models()).await?;
    Ok(ResolvedValue::List(
        rows.into_iter().map(ResolvedValue::Object).collect(),
    ))
}

#[allow(clippy::too_many_arguments)]
pub(super) async fn resolve_find_directive(
    schema: &ExecutableSchema,
    doc: Option<&Valid<ExecutableDocument>>,
    parent_type: &str,
    field: &Field,
    find_dir: &Directive,
    argument_set: &ArgumentSet,
    variables: &JsonMap<String, JsonValue>,
    query_auth: &QueryAuthContext,
) -> Result<ResolvedValue> {
    let model = resolve_model_for_directive(schema, field, find_dir, true)?;
    let fail = directive_bool_arg(find_dir, "fail").unwrap_or(false);
    let mut spec = crate::execution::batching::build_query_spec_with_auth(
        schema,
        Some(parent_type),
        field,
        argument_set,
        Some(model),
        false,
        Some(query_auth),
    )?;
    apply_select_projection(schema, doc, field, &[], model.as_ref(), variables, &mut spec);
    let row = model.fetch_find(&spec, fail).await?;
    Ok(row.map_or(ResolvedValue::Null, ResolvedValue::Object))
}

#[allow(clippy::too_many_arguments)]
pub(super) async fn resolve_first_directive(
    schema: &ExecutableSchema,
    doc: Option<&Valid<ExecutableDocument>>,
    parent_type: &str,
    field: &Field,
    first_dir: &Directive,
    argument_set: &ArgumentSet,
    variables: &JsonMap<String, JsonValue>,
    query_auth: &QueryAuthContext,
) -> Result<ResolvedValue> {
    let model = resolve_model_for_directive(schema, field, first_dir, true)?;
    let mut spec = crate::execution::batching::build_query_spec_with_auth(
        schema,
        Some(parent_type),
        field,
        argument_set,
        Some(model),
        false,
        Some(query_auth),
    )?;
    apply_select_projection(schema, doc, field, &[], model.as_ref(), variables, &mut spec);
    let row = model.fetch_first_with_models(&spec, schema.models()).await?;
    Ok(row.map_or(ResolvedValue::Null, ResolvedValue::Object))
}

pub(super) async fn resolve_count_directive(
    count_dir: &Directive,
    params: OrmResolveParams<'_>,
) -> Result<ResolvedValue> {
    let OrmResolveParams {
        schema,
        doc: _,
        parent_type,
        field,
        parent,
        argument_set,
        args,
        variables: _,
        query_auth,
        batch_registry,
    } = params;
    if let Some(relation_name) = directive_string_arg(count_dir, "relation")
        && directive_string_arg(count_dir, "model").is_none()
    {
        return crate::execution::batching::resolve_relation_count_directive(
            RelationCountParams {
                schema,
                graphql_parent_type: parent_type,
                field,
                relation_name: &relation_name,
                parent,
                argument_set,
                args,
                batch_registry,
                query_auth: Some(query_auth),
            },
        )
        .await;
    }
    let model = resolve_model_for_directive(schema, field, count_dir, false)?;
    let spec = crate::execution::batching::build_query_spec_with_auth(
        schema,
        Some(parent_type),
        field,
        argument_set,
        Some(model),
        false,
        Some(query_auth),
    )?;
    let count = model.fetch_count(&spec).await?;
    Ok(ResolvedValue::from_json(JsonValue::from(count)))
}

pub(super) async fn resolve_aggregate_directive(
    agg_dir: &Directive,
    params: OrmResolveParams<'_>,
) -> Result<ResolvedValue> {
    let OrmResolveParams {
        schema,
        doc: _,
        parent_type,
        field,
        parent,
        argument_set,
        args,
        variables: _,
        query_auth,
        batch_registry,
    } = params;
    let column = directive_string_arg(agg_dir, "column").ok_or_else(|| {
        MeridiasBeaconError::directive(format!(
            "@aggregate on field `{}` requires a `column` argument",
            field.name
        ))
    })?;
    let fn_raw = directive_enum_or_string_arg(agg_dir, "function").ok_or_else(|| {
        MeridiasBeaconError::directive(format!(
            "@aggregate on field `{}` requires a `function` argument",
            field.name
        ))
    })?;
    let function = AggregateFunction::from_graphql_name(&fn_raw)?;

    if let Some(relation_name) = directive_string_arg(agg_dir, "relation")
        && directive_string_arg(agg_dir, "model").is_none()
    {
        return crate::execution::batching::resolve_relation_aggregate_directive(
            RelationAggregateParams {
                schema,
                graphql_parent_type: parent_type,
                field,
                relation_name: &relation_name,
                function,
                column: &column,
                parent,
                argument_set,
                args,
                batch_registry,
                query_auth: Some(query_auth),
            },
        )
        .await;
    }
    let model = resolve_model_for_directive(schema, field, agg_dir, false)?;
    let spec = crate::execution::batching::build_query_spec_with_auth(
        schema,
        Some(parent_type),
        field,
        argument_set,
        Some(model),
        false,
        Some(query_auth),
    )?;
    let value = model.fetch_aggregate(function, &column, &spec).await?;
    Ok(ResolvedValue::from_json(value))
}

#[allow(clippy::too_many_arguments)]
pub(super) async fn resolve_paginate_directive(
    schema: &ExecutableSchema,
    doc: Option<&Valid<ExecutableDocument>>,
    field: &Field,
    paginate_dir: &Directive,
    argument_set: &ArgumentSet,
    args: &ArgumentMap,
    variables: &JsonMap<String, JsonValue>,
    query_auth: Option<&QueryAuthContext>,
    context: &dyn GraphQLContext,
) -> Result<ResolvedValue> {
    crate::execution::batching::resolve_paginate_directive(
        schema,
        doc,
        field,
        paginate_dir,
        argument_set,
        args,
        variables,
        query_auth,
        context,
    )
    .await
}

pub(super) async fn try_resolve_mutation_directive(
    schema: &ExecutableSchema,
    field: &Field,
    argument_set: &ArgumentSet,
    args: &ArgumentMap,
) -> Result<Option<ResolvedValue>> {
    if let Some(create_dir) = field.definition.directives.get("create") {
        return resolve_nested_single_mutation(
            schema,
            field,
            create_dir,
            argument_set,
            SingleMutationKind::Create,
        )
        .await
        .map(Some);
    }
    if let Some(create_many_dir) = field.definition.directives.get("createMany") {
        return resolve_nested_many_mutation(
            schema,
            field,
            create_many_dir,
            argument_set,
            ManyMutationOp::Create,
        )
        .await
        .map(Some);
    }
    if let Some(update_dir) = field.definition.directives.get("update") {
        return resolve_nested_single_mutation(
            schema,
            field,
            update_dir,
            argument_set,
            SingleMutationKind::Update,
        )
        .await
        .map(Some);
    }
    if let Some(update_many_dir) = field.definition.directives.get("updateMany") {
        return resolve_nested_many_mutation(
            schema,
            field,
            update_many_dir,
            argument_set,
            ManyMutationOp::Update,
        )
        .await
        .map(Some);
    }
    if let Some(upsert_dir) = field.definition.directives.get("upsert") {
        return resolve_nested_single_mutation(
            schema,
            field,
            upsert_dir,
            argument_set,
            SingleMutationKind::Upsert,
        )
        .await
        .map(Some);
    }
    if let Some(upsert_many_dir) = field.definition.directives.get("upsertMany") {
        return resolve_nested_many_mutation(
            schema,
            field,
            upsert_many_dir,
            argument_set,
            ManyMutationOp::Upsert,
        )
        .await
        .map(Some);
    }
    if let Some(delete_dir) = field.definition.directives.get("delete") {
        return resolve_existence_directive(
            schema,
            field,
            delete_dir,
            ExistenceAction::Delete,
            args,
        )
        .await
        .map(Some);
    }
    if let Some(restore_dir) = field.definition.directives.get("restore") {
        return resolve_existence_directive(
            schema,
            field,
            restore_dir,
            ExistenceAction::Restore,
            args,
        )
        .await
        .map(Some);
    }
    if let Some(force_delete_dir) = field.definition.directives.get("forceDelete") {
        return resolve_existence_directive(
            schema,
            field,
            force_delete_dir,
            ExistenceAction::ForceDelete,
            args,
        )
        .await
        .map(Some);
    }
    Ok(None)
}

pub(super) async fn try_resolve_relation_directive(
    params: OrmResolveParams<'_>,
) -> Result<Option<ResolvedValue>> {
    let OrmResolveParams {
        schema,
        doc,
        parent_type,
        field,
        parent,
        argument_set,
        args,
        variables,
        query_auth,
        batch_registry,
    } = params;
    let Some((rel_dir, rel_kind)) =
        crate::execution::batching::find_relation_directive(&field.definition.directives)
    else {
        return Ok(None);
    };
    crate::execution::batching::resolve_relation_directive(RelationResolveParams {
        schema,
        doc,
        graphql_parent_type: parent_type,
        field,
        rel_dir,
        kind: rel_kind,
        parent,
        argument_set,
        args,
        variables,
        batch_registry,
        query_auth: Some(query_auth),
    })
    .await
    .map(Some)
}

#[derive(Debug, Clone, Copy)]
enum SingleMutationKind {
    Create,
    Update,
    Upsert,
}

#[derive(Debug, Clone, Copy)]
enum ManyMutationOp {
    Create,
    Update,
    Upsert,
}

fn extract_single_mutation_payload(
    model: &dyn ErasedModel,
    argument_set: &ArgumentSet,
) -> JsonMap<String, JsonValue> {
    let normalized = ResolveNested::normalize_argument_set(argument_set);
    if normalized.len() == 1
        && let Some((key, JsonValue::Object(inner))) = normalized.iter().next()
        && !model.columns().iter().any(|c| c.name == *key)
        && model.relation_spec(key).is_none()
    {
        return inner.clone();
    }
    normalized
}

fn extract_many_mutation_payloads(
    directive_name: &str,
    field: &Field,
    argument_set: &ArgumentSet,
) -> Result<Vec<JsonMap<String, JsonValue>>> {
    let normalized = ResolveNested::normalize_argument_set(argument_set);
    let array = ["input", "inputs", "data"]
        .into_iter()
        .find_map(|key| normalized.get(key).and_then(JsonValue::as_array))
        .or_else(|| normalized.values().find_map(JsonValue::as_array))
        .ok_or_else(|| {
            MeridiasBeaconError::Execution(format!(
                "@{directive_name} on field `{}` requires a list of input objects",
                field.name
            ))
        })?;

    let mut payloads = Vec::with_capacity(array.len());
    for item in array {
        match item {
            JsonValue::Object(map) => payloads.push(map.clone()),
            other => {
                return Err(MeridiasBeaconError::Execution(format!(
                    "@{directive_name} on field `{}` expects an array of input objects, got {other}",
                    field.name
                )));
            }
        }
    }
    Ok(payloads)
}

async fn resolve_nested_single_mutation(
    schema: &ExecutableSchema,
    field: &Field,
    directive: &Directive,
    argument_set: &ArgumentSet,
    kind: SingleMutationKind,
) -> Result<ResolvedValue> {
    let model = resolve_model_for_directive(schema, field, directive, true)?;
    let payload = extract_single_mutation_payload(model.as_ref(), argument_set);
    let tx = TransactionalMutations::new(schema.effective_transactional_mutations());
    let obj = match kind {
        SingleMutationKind::Create => {
            ResolveNested::create(schema.models(), model.as_ref(), &payload, &tx).await?
        }
        SingleMutationKind::Update => {
            ResolveNested::update(schema.models(), model.as_ref(), &payload, &tx).await?
        }
        SingleMutationKind::Upsert => {
            ResolveNested::upsert(schema.models(), model.as_ref(), &payload, None, &tx).await?
        }
    };
    Ok(ResolvedValue::Object(obj))
}

async fn resolve_nested_many_mutation(
    schema: &ExecutableSchema,
    field: &Field,
    directive: &Directive,
    argument_set: &ArgumentSet,
    op: ManyMutationOp,
) -> Result<ResolvedValue> {
    let model = resolve_model_for_directive(schema, field, directive, true)?;
    let payloads = extract_many_mutation_payloads(directive.name.as_str(), field, argument_set)?;
    let tx = TransactionalMutations::new(schema.effective_transactional_mutations());
    let objs = match op {
        ManyMutationOp::Create => {
            ResolveNested::create_many(schema.models(), model.as_ref(), &payloads, &tx).await?
        }
        ManyMutationOp::Update => {
            ResolveNested::update_many(schema.models(), model.as_ref(), &payloads, &tx).await?
        }
        ManyMutationOp::Upsert => {
            ResolveNested::upsert_many(schema.models(), model.as_ref(), &payloads, None, &tx).await?
        }
    };
    Ok(ResolvedValue::List(
        objs.into_iter().map(ResolvedValue::Object).collect(),
    ))
}

async fn resolve_existence_directive(
    schema: &ExecutableSchema,
    field: &Field,
    directive: &Directive,
    action: ExistenceAction,
    args: &ArgumentMap,
) -> Result<ResolvedValue> {
    let model = resolve_model_for_directive(schema, field, directive, true)?;
    let global_id = directive_bool_arg(directive, "globalId").unwrap_or(false);
    let returns_list = matches!(field.ty(), AstType::List(_) | AstType::NonNullList(_));
    let tx = TransactionalMutations::new(schema.effective_transactional_mutations());
    ModifyModelExistenceDirective::new(action, global_id)
        .execute_from_args(model.as_ref(), args, None, returns_list, &tx)
        .await
}
