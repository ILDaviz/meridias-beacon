//! Anti-N+1 cohort batching, `@paginate`, all 11 ORM relation directives, relation
//! `@count`/`@aggregate`, and `@with`/`@withCount`/`@withRelation`/`@lazyLoad` eager loading.

use std::collections::BTreeMap;
use std::sync::Arc;

use apollo_compiler::ExecutableDocument;
use apollo_compiler::ast::Directive;
use apollo_compiler::executable::{Field, SelectionSet};
use apollo_compiler::schema::ExtendedType;
use apollo_compiler::validation::Valid;
use serde_json::{Map as JsonMap, Value as JsonValue};

use crate::error::{MeridiasBeaconError, Result};
use crate::orm::{
    AggregateFunction, AggregateModelsLoader, AnnotatedObject, BatchKey, BatchLoaderRegistry,
    CountModelsLoader, ErasedModel, LoadedRelation, ModelFilter, ModelRegistry, ModelsLoader,
    PaginatedModelsLoader, QueryExtractContext, QuerySpec, RelationKind, RelationSpec,
    ScopeInvocation, SimpleModelsLoader, extract_query_spec_with_context, normalize_auth_user_id,
    resolve_where_conditions_into_spec,
};
use crate::pagination::{CursorMode, PaginationArgs, PaginationType};
use crate::where_conditions::{HasCondition, WhereConditionNode};

use super::arguments::{ArgumentSet, ArgumentSetFactory};
use super::context::GraphQLContext;
use super::executor::{collect_fields, is_field_visible, prepare_field_arguments, resolve_runtime_type};
use super::schema::{
    ArgumentMap, ExecutableSchema, QueryAuthContext, directive_bool_arg,
    directive_optional_usize_arg, directive_string_arg, directive_string_list_arg,
};
use super::value::{GraphQLObject, ResolvedValue};

/// Maps all 11 relation SDL directive names to their [`RelationKind`].
pub(crate) fn find_relation_directive(
    directives: &apollo_compiler::ast::DirectiveList,
) -> Option<(&apollo_compiler::Node<Directive>, RelationKind)> {
    for dir in directives {
        let kind = match dir.name.as_str() {
            "belongsTo" => Some(RelationKind::BelongsTo),
            "hasOne" => Some(RelationKind::HasOne),
            "hasMany" => Some(RelationKind::HasMany),
            "belongsToMany" => Some(RelationKind::BelongsToMany),
            "hasOneThrough" => Some(RelationKind::HasOneThrough),
            "hasManyThrough" => Some(RelationKind::HasManyThrough),
            "morphTo" => Some(RelationKind::MorphTo),
            "morphOne" => Some(RelationKind::MorphOne),
            "morphMany" => Some(RelationKind::MorphMany),
            "morphToMany" => Some(RelationKind::MorphToMany),
            "morphedByMany" => Some(RelationKind::MorphedByMany),
            _ => None,
        };
        if let Some(k) = kind {
            return Some((dir, k));
        }
    }
    None
}

/// Checks whether a field carries any Fase 6 eager-loading directive (`@with`, `@withCount`,
/// `@withRelation`, or `@lazyLoad`).
pub(crate) fn has_eager_load_directives(field: &Field) -> bool {
    field.definition.directives.iter().any(|d| {
        matches!(
            d.name.as_str(),
            "with" | "withCount" | "withRelation" | "lazyLoad"
        )
    })
}

/// Resolves the concrete Rust/ORM model name for a GraphQL object type name
/// (`@model(class: "...")` -> `parent_obj.type_name()` -> `graphql_type_name`).
fn resolve_object_model_name(
    schema: &ExecutableSchema,
    graphql_type: &str,
    obj: &dyn GraphQLObject,
) -> String {
    if let Some(ExtendedType::Object(obj_def)) = schema.schema().types.get(graphql_type)
        && let Some(model_dir) = obj_def.directives.get("model")
        && let Some(class_name) = directive_string_arg(&model_dir.node, "class")
    {
        return class_name;
    }
    if schema.models().contains(obj.type_name()) {
        return obj.type_name().to_owned();
    }
    graphql_type.to_owned()
}

/// Resolves the item type name for a plain list or paginated wrapper (`*Paginator`,
/// `*SimplePaginator`, `*Connection`).
pub(crate) fn resolve_item_graphql_type<'a>(
    schema: &'a ExecutableSchema,
    field: &'a Field,
) -> &'a str {
    let wrapper_name = field.ty().inner_named_type().as_str();
    if let Some(ExtendedType::Object(wrapper_obj)) = schema.schema().types.get(wrapper_name) {
        if let Some(data_field) = wrapper_obj.fields.get("data") {
            return data_field.ty.inner_named_type().as_str();
        }
        if let Some(edges_field) = wrapper_obj.fields.get("edges") {
            let edge_name = edges_field.ty.inner_named_type().as_str();
            if let Some(ExtendedType::Object(edge_obj)) = schema.schema().types.get(edge_name)
                && let Some(node_field) = edge_obj.fields.get("node")
            {
                return node_field.ty.inner_named_type().as_str();
            }
        }
    }
    wrapper_name
}

/// Resolves the model name referenced by `@paginate` (precedence: directive `model:` ->
/// item type's `@model(class: ...)` -> item type's exact SDL name).
fn resolve_paginate_model_name(
    schema: &ExecutableSchema,
    field: &Field,
    paginate_dir: &Directive,
) -> String {
    if let Some(explicit) = directive_string_arg(paginate_dir, "model") {
        return explicit;
    }
    let item_ty = resolve_item_graphql_type(schema, field);
    if let Some(ExtendedType::Object(obj)) = schema.schema().types.get(item_ty)
        && let Some(model_dir) = obj.directives.get("model")
        && let Some(class_name) = directive_string_arg(&model_dir.node, "class")
    {
        return class_name;
    }
    item_ty.to_owned()
}

/// Extracts [`QuerySpec`] with full Fase 8 context (`@whereConditions`, `@whereHasConditions`,
/// `@orderBy`, custom operators/handlers, enum metadata), optional relation/`@paginate` scopes,
/// and pre-compiles `where_conditions` against `schema.models()`.
pub(crate) fn build_query_spec(
    schema: &ExecutableSchema,
    parent_type: Option<&str>,
    field: &Field,
    arg_set: &ArgumentSet,
    target_model: Option<&Arc<dyn ErasedModel>>,
    include_relation_scopes: bool,
) -> Result<QuerySpec> {
    build_query_spec_with_auth(
        schema,
        parent_type,
        field,
        arg_set,
        target_model,
        include_relation_scopes,
        None,
    )
}

/// Variant of [`build_query_spec`] also injecting `@whereAuth` and `@canQuery` constraints.
pub(crate) fn build_query_spec_with_auth(
    schema: &ExecutableSchema,
    parent_type: Option<&str>,
    field: &Field,
    arg_set: &ArgumentSet,
    target_model: Option<&Arc<dyn ErasedModel>>,
    include_relation_scopes: bool,
    query_auth: Option<&QueryAuthContext>,
) -> Result<QuerySpec> {
    let where_handler = schema.where_conditions_handler()?;
    let primary_key = target_model.map_or("id", |m| m.primary_key());
    let ctx = QueryExtractContext {
        schema: Some(schema.schema()),
        enums: Some(schema.enums()),
        doc_metadata: Some(schema.metadata()),
        where_handler: Some(&where_handler),
        custom_handlers: Some(schema.where_conditions_handlers()),
        parent_type,
        field_name: Some(field.name.as_str()),
    };
    let mut spec =
        extract_query_spec_with_context(&field.definition.directives, arg_set, primary_key, &ctx)?;
    if include_relation_scopes {
        for dir in &field.definition.directives {
            if matches!(
                dir.name.as_str(),
                "paginate"
                    | "belongsTo"
                    | "hasOne"
                    | "hasMany"
                    | "belongsToMany"
                    | "hasOneThrough"
                    | "hasManyThrough"
                    | "morphOne"
                    | "morphMany"
                    | "morphToMany"
                    | "morphedByMany"
            ) {
                for scope_name in directive_string_list_arg(dir, "scopes") {
                    spec.scopes.push(ScopeInvocation {
                        name: scope_name,
                        argument: None,
                    });
                }
            }
        }
    }
    if let Some(qa) = query_auth {
        if let (Some(uid), Some(where_auth)) = (&qa.where_auth_user_id, &qa.where_auth_directive) {
            let uid_val = normalize_auth_user_id(uid);
            if let Some(rel_name) = &where_auth.relation {
                let target_col = if let Some(col_override) = &where_auth.column {
                    col_override.clone()
                } else if let Some(model) = target_model
                    && let Some(rel_spec) = model.relation_spec(rel_name)
                    && let Some(related_meta) = schema.models().get(&rel_spec.target)
                {
                    related_meta.primary_key().to_owned()
                } else {
                    "id".to_owned()
                };
                let leaf = WhereConditionNode::leaf(target_col, "EQ", Some(uid_val));
                spec.where_conditions
                    .push(WhereConditionNode::has(HasCondition::new(rel_name).with_condition(leaf)));
            } else {
                let column = where_auth
                    .column
                    .clone()
                    .unwrap_or_else(|| "user_id".to_owned());
                spec.filters.push(ModelFilter::Eq {
                    column,
                    value: uid_val,
                });
            }
        }
        for cond in &qa.can_query_conditions {
            if !cond.is_empty() {
                spec.where_conditions.push(cond.clone());
            }
        }
    }
    if let Some(model) = target_model {
        resolve_where_conditions_into_spec(&mut spec, &where_handler, model.as_ref(), schema.models())?;
    }
    Ok(spec)
}

/// Strips an SDL-defaulted `first` value on `CONNECTION` queries when the caller explicitly
/// passed `last` without writing `first`, preserving the `first` + `last` conflict check when
/// both are explicitly supplied.
fn sanitize_connection_args<'a>(
    pag_type: PaginationType,
    field: &Field,
    args: &'a ArgumentMap,
) -> std::borrow::Cow<'a, ArgumentMap> {
    if pag_type == PaginationType::Connection
        && args.get("last").is_some_and(|v| !v.is_null())
        && !field.arguments.iter().any(|arg| arg.name == "first")
        && args.contains_key("first")
    {
        let mut cleaned = args.clone();
        cleaned.remove("first");
        return std::borrow::Cow::Owned(cleaned);
    }
    std::borrow::Cow::Borrowed(args)
}

/// Returns `true` when the GraphQL field selection set requires an exact `COUNT(*)` query.
///
/// Inspects direct selections, aliases, inline fragments, and named fragment spreads while
/// evaluating `@skip` / `@include` directives against `variables`. Only `total` and `lastPage`
/// on `paginatorInfo` (`PAGINATOR`) or `pageInfo` (`CONNECTION`) require a `COUNT(*)` query;
/// `hasMorePages` / `hasNextPage` and page bounds are computed via `LIMIT (first + 1)`.
fn selection_needs_total(
    pag_type: PaginationType,
    doc: Option<&Valid<ExecutableDocument>>,
    field: &Field,
    variables: &JsonMap<String, JsonValue>,
) -> bool {
    let mut visited = std::collections::HashSet::new();
    match pag_type {
        PaginationType::Simple => false,
        PaginationType::Paginator => selection_set_wrapper_needs_total(
            doc,
            &field.selection_set,
            "paginatorInfo",
            variables,
            &mut visited,
        ),
        PaginationType::Connection => selection_set_wrapper_needs_total(
            doc,
            &field.selection_set,
            "pageInfo",
            variables,
            &mut visited,
        ),
    }
}

fn selection_set_mentions<'doc>(
    doc: Option<&'doc Valid<ExecutableDocument>>,
    set: &'doc SelectionSet,
    names: &[&str],
    variables: &JsonMap<String, JsonValue>,
    visited: &mut std::collections::HashSet<&'doc str>,
) -> bool {
    use apollo_compiler::executable::Selection;
    for sel in &set.selections {
        match sel {
            Selection::Field(f) => {
                if !super::executor::should_include(&f.directives, variables) {
                    continue;
                }
                if names.iter().any(|n| f.name == *n) {
                    return true;
                }
            }
            Selection::InlineFragment(inline) => {
                if !super::executor::should_include(&inline.directives, variables) {
                    continue;
                }
                if selection_set_mentions(doc, &inline.selection_set, names, variables, visited) {
                    return true;
                }
            }
            Selection::FragmentSpread(spread) => {
                if !super::executor::should_include(&spread.directives, variables) {
                    continue;
                }
                let Some(doc_ref) = doc else {
                    return true;
                };
                let frag_name = spread.fragment_name.as_str();
                if let Some(frag) = doc_ref.fragments.get(frag_name)
                    && visited.insert(frag_name)
                {
                    let found = selection_set_mentions(
                        doc,
                        &frag.selection_set,
                        names,
                        variables,
                        visited,
                    );
                    visited.remove(frag_name);
                    if found {
                        return true;
                    }
                }
            }
        }
    }
    false
}

fn selection_set_wrapper_needs_total<'doc>(
    doc: Option<&'doc Valid<ExecutableDocument>>,
    set: &'doc SelectionSet,
    info_field_name: &str,
    variables: &JsonMap<String, JsonValue>,
    visited: &mut std::collections::HashSet<&'doc str>,
) -> bool {
    use apollo_compiler::executable::Selection;
    for sel in &set.selections {
        match sel {
            Selection::Field(f) if f.name == info_field_name => {
                if !super::executor::should_include(&f.directives, variables) {
                    continue;
                }
                let mut inner_visited = std::collections::HashSet::new();
                if selection_set_mentions(
                    doc,
                    &f.selection_set,
                    &["total", "lastPage"],
                    variables,
                    &mut inner_visited,
                ) {
                    return true;
                }
            }
            Selection::Field(_) => {}
            Selection::InlineFragment(inline) => {
                if !super::executor::should_include(&inline.directives, variables) {
                    continue;
                }
                if selection_set_wrapper_needs_total(
                    doc,
                    &inline.selection_set,
                    info_field_name,
                    variables,
                    visited,
                ) {
                    return true;
                }
            }
            Selection::FragmentSpread(spread) => {
                if !super::executor::should_include(&spread.directives, variables) {
                    continue;
                }
                let Some(doc_ref) = doc else {
                    return true;
                };
                let frag_name = spread.fragment_name.as_str();
                if let Some(frag) = doc_ref.fragments.get(frag_name)
                    && visited.insert(frag_name)
                {
                    let found = selection_set_wrapper_needs_total(
                        doc,
                        &frag.selection_set,
                        info_field_name,
                        variables,
                        visited,
                    );
                    visited.remove(frag_name);
                    if found {
                        return true;
                    }
                }
            }
        }
    }
    false
}

/// Resolves a root `@paginate` query field (`PAGINATOR`, `SIMPLE`, `CONNECTION`,
/// `first: 0`, `after`/`before`/`last`, `defaultCount`/`maxCount`, or custom `builder: "..."`).
#[allow(clippy::too_many_arguments)]
pub(crate) async fn resolve_paginate_directive(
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
    let pag_type = match super::schema::directive_enum_or_string_arg(paginate_dir, "type") {
        Some(raw) => PaginationType::from_graphql_name(&raw)?,
        None => PaginationType::Paginator,
    };
    let directive_default = directive_optional_usize_arg(paginate_dir, "defaultCount");
    let directive_max = directive_optional_usize_arg(paginate_dir, "maxCount");
    let directive_allow_unlimited = directive_bool_arg(paginate_dir, "allowUnlimited");
    let directive_cursor_mode = super::schema::directive_enum_or_string_arg(paginate_dir, "cursorMode")
        .map(|raw| CursorMode::from_graphql_name(&raw))
        .transpose()?;
    let pag_cfg = schema.effective_pagination();
    let effective_args = sanitize_connection_args(pag_type, field, args);
    let mut pag_args = PaginationArgs::from_args_with_options(
        pag_type,
        effective_args.as_ref(),
        directive_default,
        directive_max,
        directive_allow_unlimited,
        &pag_cfg,
    )?;
    let needs_total =
        !pag_args.is_unlimited() && selection_needs_total(pag_type, doc, field, variables);
    pag_args = pag_args.with_needs_total(needs_total);
    if let Some(mode) = directive_cursor_mode {
        pag_args = pag_args.with_cursor_mode(mode);
    }

    if let Some(builder_name) = directive_string_arg(paginate_dir, "builder") {
        let builder_fn = schema
            .models()
            .paginated_builder(&builder_name)
            .ok_or_else(|| {
                MeridiasBeaconError::directive(format!(
                    "Custom paginated builder `{builder_name}` referenced by @paginate on `{}` is not registered.",
                    field.name
                ))
            })?;
        return builder_fn(args.clone(), pag_args).await;
    }

    let model_name = resolve_paginate_model_name(schema, field, paginate_dir);

    #[cfg(feature = "search")]
    if let Some(paged) = super::ecosystem::try_resolve_search_paginated(
        schema,
        &model_name,
        field,
        argument_set,
        &pag_args,
        context,
    )
    .await?
    {
        return Ok(paged);
    }
    #[cfg(not(feature = "search"))]
    let _ = context;

    let model = schema.models().get(&model_name).ok_or_else(|| {
        MeridiasBeaconError::definition(format!(
            "Model `{model_name}` referenced by @paginate on field `{}` is not registered",
            field.name
        ))
    })?;

    let mut spec = build_query_spec_with_auth(
        schema,
        Some("Query"),
        field,
        argument_set,
        Some(model),
        true,
        query_auth,
    )?;
    if schema.uses_select_projection() {
        let items_path: &[&str] = match pag_type {
            PaginationType::Paginator | PaginationType::Simple => &["data"],
            PaginationType::Connection => &["edges", "node"],
        };
        spec.select_columns = crate::select::SelectColumns::resolve_columns_for_field(
            schema.schema(),
            doc,
            field,
            items_path,
            model.as_ref(),
            variables,
            schema.has_custom_select_override(),
        );
    }
    model
        .fetch_paginated_with_models(&spec, &pag_args, schema.models())
        .await
}

fn resolve_relation_spec(
    schema: &ExecutableSchema,
    parent_model_name: &str,
    field: &Field,
    relation_name: &str,
    kind: RelationKind,
) -> RelationSpec {
    if let Some(parent_meta) = schema.models().get(parent_model_name)
        && let Some(spec) = parent_meta.relation_spec(relation_name)
    {
        return spec;
    }

    let target_item_ty = resolve_item_graphql_type(schema, field);
    let target_model =
        if let Some(ExtendedType::Object(obj)) = schema.schema().types.get(target_item_ty)
            && let Some(model_dir) = obj.directives.get("model")
            && let Some(class_name) = directive_string_arg(&model_dir.node, "class")
        {
            class_name
        } else {
            target_item_ty.to_owned()
        };

    RelationSpec::new(relation_name, kind, target_model)
}

fn resolve_named_relation_spec(
    models: &ModelRegistry,
    parent_model_name: &str,
    relation_name: &str,
) -> Result<RelationSpec> {
    let parent_meta = models.get(parent_model_name).ok_or_else(|| {
        MeridiasBeaconError::definition(format!(
            "Parent model `{parent_model_name}` for relation `{relation_name}` is not registered."
        ))
    })?;
    parent_meta.relation_spec(relation_name).ok_or_else(|| {
        MeridiasBeaconError::directive(format!(
            "Relation `{relation_name}` is not defined on model `{parent_model_name}`."
        ))
    })
}

fn build_batch_key(
    parent_type: &str,
    field_name: &str,
    relation_name: &str,
    args: &ArgumentMap,
    loader_tag: &str,
) -> BatchKey {
    let canonical_args = if args.is_empty() {
        "{}".to_owned()
    } else {
        serde_json::to_string(args).unwrap_or_default()
    };
    BatchKey::new(
        parent_type,
        field_name,
        relation_name,
        canonical_args,
        loader_tag,
    )
}

struct RelationLoaderParams<'a> {
    schema: &'a ExecutableSchema,
    doc: Option<&'a Valid<ExecutableDocument>>,
    graphql_parent_type: &'a str,
    parent_model_name: &'a str,
    field: &'a Field,
    rel_dir: &'a Directive,
    kind: RelationKind,
    argument_set: &'a ArgumentSet,
    args: &'a ArgumentMap,
    variables: &'a JsonMap<String, JsonValue>,
    query_auth: Option<&'a QueryAuthContext>,
}

pub(crate) struct RelationResolveParams<'a> {
    pub(crate) schema: &'a ExecutableSchema,
    pub(crate) doc: Option<&'a Valid<ExecutableDocument>>,
    pub(crate) graphql_parent_type: &'a str,
    pub(crate) field: &'a Field,
    pub(crate) rel_dir: &'a Directive,
    pub(crate) kind: RelationKind,
    pub(crate) parent: &'a ResolvedValue,
    pub(crate) argument_set: &'a ArgumentSet,
    pub(crate) args: &'a ArgumentMap,
    pub(crate) variables: &'a JsonMap<String, JsonValue>,
    pub(crate) batch_registry: Option<&'a BatchLoaderRegistry>,
    pub(crate) query_auth: Option<&'a QueryAuthContext>,
}

pub(crate) struct RelationCountParams<'a> {
    pub(crate) schema: &'a ExecutableSchema,
    pub(crate) graphql_parent_type: &'a str,
    pub(crate) field: &'a Field,
    pub(crate) relation_name: &'a str,
    pub(crate) parent: &'a ResolvedValue,
    pub(crate) argument_set: &'a ArgumentSet,
    pub(crate) args: &'a ArgumentMap,
    pub(crate) batch_registry: Option<&'a BatchLoaderRegistry>,
    pub(crate) query_auth: Option<&'a QueryAuthContext>,
}

pub(crate) struct RelationAggregateParams<'a> {
    pub(crate) schema: &'a ExecutableSchema,
    pub(crate) graphql_parent_type: &'a str,
    pub(crate) field: &'a Field,
    pub(crate) relation_name: &'a str,
    pub(crate) function: AggregateFunction,
    pub(crate) column: &'a str,
    pub(crate) parent: &'a ResolvedValue,
    pub(crate) argument_set: &'a ArgumentSet,
    pub(crate) args: &'a ArgumentMap,
    pub(crate) batch_registry: Option<&'a BatchLoaderRegistry>,
    pub(crate) query_auth: Option<&'a QueryAuthContext>,
}

struct RelationLoaderDispatch<'a> {
    schema: &'a ExecutableSchema,
    graphql_parent_type: &'a str,
    field: &'a Field,
    relation_name: &'a str,
    parent_obj: &'a Arc<dyn GraphQLObject>,
    parent_pk: &'a str,
    args: &'a ArgumentMap,
    loader_tag: &'a str,
    loader: Arc<dyn ModelsLoader>,
    batch_registry: Option<&'a BatchLoaderRegistry>,
}

async fn dispatch_relation_loader(
    dispatch: RelationLoaderDispatch<'_>,
    empty_err: &str,
) -> Result<ResolvedValue> {
    if let Some(reg) = dispatch.batch_registry {
        let key = build_batch_key(
            dispatch.graphql_parent_type,
            dispatch.field.response_key().as_str(),
            dispatch.relation_name,
            dispatch.args,
            dispatch.loader_tag,
        );
        let batch_loader = reg.instance(key, || dispatch.loader);
        batch_loader
            .load_one_resolved(
                Arc::clone(dispatch.parent_obj),
                dispatch.parent_pk,
                dispatch.schema.models(),
            )
            .await
    } else {
        let mut results = dispatch
            .loader
            .load(
                std::slice::from_ref(dispatch.parent_obj),
                dispatch.schema.models(),
            )
            .await?;
        let loaded = results
            .pop()
            .ok_or_else(|| MeridiasBeaconError::Execution(empty_err.to_owned()))?;
        Ok(loaded.into_resolved_value())
    }
}

fn resolve_parent_model_and_pk<'a>(
    schema: &'a ExecutableSchema,
    graphql_parent_type: &str,
    parent_obj: &dyn GraphQLObject,
) -> (String, &'a str) {
    let parent_model_name = resolve_object_model_name(schema, graphql_parent_type, parent_obj);
    let parent_pk = schema
        .models()
        .get(&parent_model_name)
        .map(|m| m.primary_key())
        .unwrap_or("id");
    (parent_model_name, parent_pk)
}

fn build_relation_loader(
    params: RelationLoaderParams<'_>,
) -> Result<(String, Arc<dyn ModelsLoader>, String)> {
    let RelationLoaderParams {
        schema,
        doc,
        graphql_parent_type,
        parent_model_name,
        field,
        rel_dir,
        kind,
        argument_set,
        args,
        variables,
        query_auth,
    } = params;
    let relation_name =
        directive_string_arg(rel_dir, "relation").unwrap_or_else(|| field.name.as_str().to_owned());
    let spec = resolve_relation_spec(schema, parent_model_name, field, &relation_name, kind);
    let target_model = schema.models().get(&spec.target);
    let query_spec = build_query_spec_with_auth(
        schema,
        Some(graphql_parent_type),
        field,
        argument_set,
        target_model,
        true,
        query_auth,
    )?;

    let pag_type_opt = super::schema::directive_enum_or_string_arg(rel_dir, "type")
        .map(|raw| PaginationType::from_graphql_name(&raw))
        .transpose()?;

    if let Some(pag_type) = pag_type_opt {
        let directive_default = directive_optional_usize_arg(rel_dir, "defaultCount");
        let directive_max = directive_optional_usize_arg(rel_dir, "maxCount");
        let directive_allow_unlimited = directive_bool_arg(rel_dir, "allowUnlimited");
        let pag_cfg = schema.effective_pagination();
        let effective_args = sanitize_connection_args(pag_type, field, args);
        let mut pag_args = PaginationArgs::from_args_with_options(
            pag_type,
            effective_args.as_ref(),
            directive_default,
            directive_max,
            directive_allow_unlimited,
            &pag_cfg,
        )?;
        let needs_total =
            !pag_args.is_unlimited() && selection_needs_total(pag_type, doc, field, variables);
        pag_args = pag_args.with_needs_total(needs_total);
        let loader: Arc<dyn ModelsLoader> = Arc::new(PaginatedModelsLoader::new(
            parent_model_name,
            spec,
            query_spec,
            pag_args,
        ));
        Ok((
            relation_name,
            loader,
            format!("paginated:{}", pag_type.as_graphql_name()),
        ))
    } else {
        let loader: Arc<dyn ModelsLoader> =
            Arc::new(SimpleModelsLoader::new(parent_model_name, spec, query_spec));
        Ok((relation_name, loader, "simple".to_owned()))
    }
}

/// Checks if `parent` already holds a preloaded relation value in [`AnnotatedObject::extra_fields`]
/// from `@with` / `@withRelation` / `@lazyLoad` (only used when the child relation field itself
/// does not override scopes/filters/pagination).
fn try_preloaded_relation(
    parent: &dyn GraphQLObject,
    relation_name: &str,
    field: &Field,
    rel_dir: &Directive,
    args: &ArgumentMap,
) -> Option<ResolvedValue> {
    if !args.is_empty()
        || super::schema::directive_enum_or_string_arg(rel_dir, "type").is_some()
        || !directive_string_list_arg(rel_dir, "scopes").is_empty()
        || field.definition.directives.has("where")
        || field.definition.directives.has("scope")
        || field.definition.directives.has("builder")
        || field.definition.directives.has("whereAuth")
        || field.definition.directives.has("canQuery")
        || field.definition.directives.has("can")
    {
        return None;
    }

    let annotated = parent.as_any().downcast_ref::<AnnotatedObject>()?;
    annotated.extra_fields.get(relation_name).cloned()
}

/// Resolves any of the 11 relation directives (`@belongsTo` .. `@morphedByMany`) using the
/// per-request [`BatchLoaderRegistry`] when enabled, or falling back to single-parent loading.
pub(crate) async fn resolve_relation_directive(
    params: RelationResolveParams<'_>,
) -> Result<ResolvedValue> {
    let RelationResolveParams {
        schema,
        doc,
        graphql_parent_type,
        field,
        rel_dir,
        kind,
        parent,
        argument_set,
        args,
        variables,
        batch_registry,
        query_auth,
    } = params;
    let ResolvedValue::Object(parent_obj) = parent else {
        return Err(MeridiasBeaconError::Execution(format!(
            "@{} on `{graphql_parent_type}.{}` requires a GraphQLObject parent",
            rel_dir.name, field.name
        )));
    };

    let (parent_model_name, parent_pk) =
        resolve_parent_model_and_pk(schema, graphql_parent_type, parent_obj.as_ref());

    let relation_name =
        directive_string_arg(rel_dir, "relation").unwrap_or_else(|| field.name.as_str().to_owned());

    if let Some(preloaded) =
        try_preloaded_relation(parent_obj.as_ref(), &relation_name, field, rel_dir, args)
    {
        return Ok(preloaded);
    }

    // Fast path: reuse an already-primed cohort batch loader without rebuilding `QuerySpec`
    // and `ModelsLoader` on every row in the list.
    if let Some(reg) = batch_registry {
        let pag_type_opt = super::schema::directive_enum_or_string_arg(rel_dir, "type")
            .map(|raw| PaginationType::from_graphql_name(&raw))
            .transpose()?;
        let loader_tag = match pag_type_opt {
            Some(pt) => format!("paginated:{}", pt.as_graphql_name()),
            None => "simple".to_owned(),
        };
        let key = build_batch_key(
            graphql_parent_type,
            field.response_key().as_str(),
            &relation_name,
            args,
            &loader_tag,
        );
        if let Some(existing) = reg.get(&key) {
            return existing
                .load_one_resolved(Arc::clone(parent_obj), parent_pk, schema.models())
                .await;
        }
    }

    let (relation_name, loader, loader_tag) = build_relation_loader(RelationLoaderParams {
        schema,
        doc,
        graphql_parent_type,
        parent_model_name: &parent_model_name,
        field,
        rel_dir,
        kind,
        argument_set,
        args,
        variables,
        query_auth,
    })?;

    dispatch_relation_loader(
        RelationLoaderDispatch {
            schema,
            graphql_parent_type,
            field,
            relation_name: &relation_name,
            parent_obj,
            parent_pk,
            args,
            loader_tag: &loader_tag,
            loader,
            batch_registry,
        },
        "Relation loader returned empty result list",
    )
    .await
}

/// Resolves `@count(relation: "...")` on an object parent using [`CountModelsLoader`] and
/// [`BatchLoaderRegistry`].
pub(crate) async fn resolve_relation_count_directive(
    params: RelationCountParams<'_>,
) -> Result<ResolvedValue> {
    let RelationCountParams {
        schema,
        graphql_parent_type,
        field,
        relation_name,
        parent,
        argument_set,
        args,
        batch_registry,
        query_auth,
    } = params;
    let ResolvedValue::Object(parent_obj) = parent else {
        return Err(MeridiasBeaconError::Execution(format!(
            "@count(relation: \"{relation_name}\") on `{graphql_parent_type}.{}` requires a GraphQLObject parent",
            field.name
        )));
    };

    let (parent_model_name, parent_pk) =
        resolve_parent_model_and_pk(schema, graphql_parent_type, parent_obj.as_ref());
    if let Some(reg) = batch_registry {
        let key = build_batch_key(
            graphql_parent_type,
            field.response_key().as_str(),
            relation_name,
            args,
            "count",
        );
        if let Some(existing) = reg.get(&key) {
            let loaded = existing
                .load_one(Arc::clone(parent_obj), parent_pk, schema.models())
                .await?;
            return Ok(loaded.into_resolved_value());
        }
    }
    let spec = resolve_named_relation_spec(schema.models(), &parent_model_name, relation_name)?;
    let target_model = schema.models().get(&spec.target);
    let query_spec = build_query_spec_with_auth(
        schema,
        Some(graphql_parent_type),
        field,
        argument_set,
        target_model,
        true,
        query_auth,
    )?;

    let loader: Arc<dyn ModelsLoader> =
        Arc::new(CountModelsLoader::new(&parent_model_name, spec, query_spec));

    dispatch_relation_loader(
        RelationLoaderDispatch {
            schema,
            graphql_parent_type,
            field,
            relation_name,
            parent_obj,
            parent_pk,
            args,
            loader_tag: "count",
            loader,
            batch_registry,
        },
        "CountModelsLoader returned empty result",
    )
    .await
}

/// Resolves `@aggregate(relation: "...")` on an object parent using [`AggregateModelsLoader`] and
/// [`BatchLoaderRegistry`].
pub(crate) async fn resolve_relation_aggregate_directive(
    params: RelationAggregateParams<'_>,
) -> Result<ResolvedValue> {
    let RelationAggregateParams {
        schema,
        graphql_parent_type,
        field,
        relation_name,
        function,
        column,
        parent,
        argument_set,
        args,
        batch_registry,
        query_auth,
    } = params;
    let ResolvedValue::Object(parent_obj) = parent else {
        return Err(MeridiasBeaconError::Execution(format!(
            "@aggregate(relation: \"{relation_name}\") on `{graphql_parent_type}.{}` requires a GraphQLObject parent",
            field.name
        )));
    };

    let (parent_model_name, parent_pk) =
        resolve_parent_model_and_pk(schema, graphql_parent_type, parent_obj.as_ref());
    let loader_tag = format!("aggregate:{function:?}:{column}");
    if let Some(reg) = batch_registry {
        let key = build_batch_key(
            graphql_parent_type,
            field.response_key().as_str(),
            relation_name,
            args,
            &loader_tag,
        );
        if let Some(existing) = reg.get(&key) {
            let loaded = existing
                .load_one(Arc::clone(parent_obj), parent_pk, schema.models())
                .await?;
            return Ok(loaded.into_resolved_value());
        }
    }
    let spec = resolve_named_relation_spec(schema.models(), &parent_model_name, relation_name)?;
    let target_model = schema.models().get(&spec.target);
    let query_spec = build_query_spec_with_auth(
        schema,
        Some(graphql_parent_type),
        field,
        argument_set,
        target_model,
        true,
        query_auth,
    )?;

    let loader: Arc<dyn ModelsLoader> = Arc::new(AggregateModelsLoader::new(
        &parent_model_name,
        spec,
        function,
        column,
        query_spec,
    ));

    dispatch_relation_loader(
        RelationLoaderDispatch {
            schema,
            graphql_parent_type,
            field,
            relation_name,
            parent_obj,
            parent_pk,
            args,
            loader_tag: &loader_tag,
            loader,
            batch_registry,
        },
        "AggregateModelsLoader returned empty result",
    )
    .await
}

/// Applies `@with`, `@withCount`, `@withRelation`, and `@lazyLoad` across the entire resolved
/// cohort returned by `field`, annotating resolved objects via [`AnnotatedObject`].
pub(crate) async fn apply_eager_load_directives(
    schema: &ExecutableSchema,
    field: &Field,
    value: ResolvedValue,
    batch_registry: Option<&BatchLoaderRegistry>,
) -> Result<ResolvedValue> {
    if !has_eager_load_directives(field) {
        return Ok(value);
    }

    let mut targets = collect_cohort_objects(&value);
    if targets.is_empty() {
        return Ok(value);
    }

    let item_graphql_ty = resolve_item_graphql_type(schema, field).to_owned();
    let mut extras_per_idx: Vec<BTreeMap<String, ResolvedValue>> =
        vec![BTreeMap::new(); targets.len()];

    for dir in &field.definition.directives {
        match dir.name.as_str() {
            "withCount" => {
                let rel_name = directive_string_arg(dir, "relation").ok_or_else(|| {
                    MeridiasBeaconError::directive(format!(
                        "@withCount on `{}` requires a `relation` argument",
                        field.name
                    ))
                })?;
                let mut qspec = QuerySpec::new();
                for s in directive_string_list_arg(dir, "scopes") {
                    qspec = qspec.with_scope(s);
                }

                let parent_model_name =
                    resolve_object_model_name(schema, &item_graphql_ty, targets[0].as_ref());
                let rel_spec =
                    resolve_named_relation_spec(schema.models(), &parent_model_name, &rel_name)?;
                let loader = CountModelsLoader::new(&parent_model_name, rel_spec, qspec);
                let counts = loader.load(&targets, schema.models()).await?;
                let field_key = format!("{rel_name}_count");
                for (idx, loaded) in counts.into_iter().enumerate() {
                    if let Some(slot) = extras_per_idx.get_mut(idx) {
                        slot.insert(field_key.clone(), loaded.into_resolved_value());
                    }
                }
            }
            "with" | "withRelation" => {
                let rel_name = directive_string_arg(dir, "relation").ok_or_else(|| {
                    MeridiasBeaconError::directive(format!(
                        "@{} on `{}` requires a `relation` argument",
                        dir.name, field.name
                    ))
                })?;
                let mut qspec = QuerySpec::new();
                for s in directive_string_list_arg(dir, "scopes") {
                    qspec = qspec.with_scope(s);
                }

                eager_load_relation_cohort(
                    schema,
                    &item_graphql_ty,
                    &rel_name,
                    qspec,
                    &targets,
                    &mut extras_per_idx,
                    batch_registry,
                )
                .await?;
            }
            "lazyLoad" => {
                for rel_name in directive_string_list_arg(dir, "relations") {
                    eager_load_relation_cohort(
                        schema,
                        &item_graphql_ty,
                        &rel_name,
                        QuerySpec::new(),
                        &targets,
                        &mut extras_per_idx,
                        batch_registry,
                    )
                    .await?;
                }
            }
            _ => {}
        }
    }

    // Wrap each target object in `AnnotatedObject` preserving original order.
    let annotated: Vec<Arc<dyn GraphQLObject>> = targets
        .drain(..)
        .zip(extras_per_idx)
        .map(|(obj, extras)| {
            if extras.is_empty() {
                obj
            } else if let Some(existing) = obj.as_any().downcast_ref::<AnnotatedObject>() {
                let mut merged = existing.extra_fields.clone();
                merged.extend(extras);
                Arc::new(AnnotatedObject::new(Arc::clone(&existing.model), merged))
                    as Arc<dyn GraphQLObject>
            } else {
                Arc::new(AnnotatedObject::new(obj, extras)) as Arc<dyn GraphQLObject>
            }
        })
        .collect();

    Ok(replace_cohort_objects(value, &annotated, &mut 0))
}

async fn eager_load_relation_cohort(
    schema: &ExecutableSchema,
    item_graphql_ty: &str,
    rel_name: &str,
    qspec: QuerySpec,
    targets: &[Arc<dyn GraphQLObject>],
    extras_per_idx: &mut [BTreeMap<String, ResolvedValue>],
    batch_registry: Option<&BatchLoaderRegistry>,
) -> Result<()> {
    let parent_model_name =
        resolve_object_model_name(schema, item_graphql_ty, targets[0].as_ref());
    let parent_pk = schema
        .models()
        .get(&parent_model_name)
        .map(|m| m.primary_key())
        .unwrap_or("id");
    let rel_spec = resolve_named_relation_spec(schema.models(), &parent_model_name, rel_name)?;
    let loader: Arc<dyn ModelsLoader> =
        Arc::new(SimpleModelsLoader::new(&parent_model_name, rel_spec, qspec));

    let loaded_list = if let Some(reg) = batch_registry {
        let key = build_batch_key(item_graphql_ty, rel_name, rel_name, &BTreeMap::new(), "eager");
        let batch_loader = reg
            .prime_cohort(key, loader, targets, parent_pk, schema.models())
            .await?;
        targets
            .iter()
            .filter_map(|p| batch_loader.get(p.as_ref(), parent_pk))
            .collect::<Vec<_>>()
    } else {
        loader.load(targets, schema.models()).await?
    };

    for (idx, loaded) in loaded_list.into_iter().enumerate() {
        if let Some(slot) = extras_per_idx.get_mut(idx) {
            slot.insert(rel_name.to_owned(), loaded.into_resolved_value());
        }
    }
    Ok(())
}

/// Recursively primes all requested relation fields across sibling object cohorts at every level
/// of a selection tree (`users -> posts -> comments`), guaranteeing strictly 1 batched SQL query
/// per tree level.
pub(crate) fn prime_selection_cohorts_for_value<'a>(
    schema: &'a ExecutableSchema,
    doc: &'a Valid<ExecutableDocument>,
    selection_set: &'a SelectionSet,
    value: &'a ResolvedValue,
    variables: &'a JsonMap<String, JsonValue>,
    context: &'a Arc<dyn GraphQLContext>,
    batch_registry: &'a BatchLoaderRegistry,
) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<()>> + Send + 'a>> {
    Box::pin(async move {
        if selection_set.selections.is_empty() {
            return Ok(());
        }

        // If the value itself is a wrapper Map (e.g. *Paginator { data: [...] } or *Connection { edges: [{ node: ... }] }),
        // descend directly into wrapper sub-selections so `data { posts { ... } }` and `edges { node { posts { ... } } }`
        // cohort-batch across all rows/edges cleanly!
        if let ResolvedValue::Map(map) = value {
            let mut fields = Vec::new();
            collect_fields(
                schema.schema(),
                doc,
                selection_set,
                selection_set.ty.as_str(),
                variables,
                &mut fields,
            );
            for f in fields {
                if f.selection_set.selections.is_empty() {
                    continue;
                }
                if let Some(child_val) = map.get(f.name.as_str()) {
                    prime_selection_cohorts_for_value(
                        schema,
                        doc,
                        &f.selection_set,
                        child_val,
                        variables,
                        context,
                        batch_registry,
                    )
                    .await?;
                }
            }
            return Ok(());
        }

        let objs = collect_cohort_objects(value);
        if objs.is_empty() {
            return Ok(());
        }

        prime_object_cohort(
            schema,
            doc,
            selection_set,
            &objs,
            variables,
            context,
            batch_registry,
        )
        .await
    })
}

/// Fast O(fields) check returning `true` when `selection_set` contains any field with
/// `@count`, `@aggregate`, a relation directive, or a nested selection set that could require
/// cohort batch priming. Leaf-only object selections (e.g. `author { id name }`) return `false`.
pub(crate) fn selection_set_may_need_priming(
    doc: &Valid<ExecutableDocument>,
    selection_set: &SelectionSet,
) -> bool {
    let mut visited = std::collections::HashSet::new();
    selection_set_may_need_priming_inner(doc, selection_set, &mut visited)
}

fn selection_set_may_need_priming_inner<'doc>(
    doc: &'doc Valid<ExecutableDocument>,
    selection_set: &'doc SelectionSet,
    visited: &mut std::collections::HashSet<&'doc str>,
) -> bool {
    use apollo_compiler::executable::Selection;
    for sel in &selection_set.selections {
        match sel {
            Selection::Field(f) => {
                if !f.selection_set.selections.is_empty()
                    || f.definition.directives.has("count")
                    || f.definition.directives.has("aggregate")
                    || find_relation_directive(&f.definition.directives).is_some()
                {
                    return true;
                }
            }
            Selection::InlineFragment(inline) => {
                if selection_set_may_need_priming_inner(doc, &inline.selection_set, visited) {
                    return true;
                }
            }
            Selection::FragmentSpread(spread) => {
                if visited.insert(spread.fragment_name.as_str())
                    && let Some(frag) = doc.fragments.get(&spread.fragment_name)
                    && selection_set_may_need_priming_inner(doc, &frag.selection_set, visited)
                {
                    return true;
                }
            }
        }
    }
    false
}

fn prime_object_cohort<'a>(
    schema: &'a ExecutableSchema,
    doc: &'a Valid<ExecutableDocument>,
    selection_set: &'a SelectionSet,
    parents: &'a [Arc<dyn GraphQLObject>],
    variables: &'a JsonMap<String, JsonValue>,
    context: &'a Arc<dyn GraphQLContext>,
    batch_registry: &'a BatchLoaderRegistry,
) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<()>> + Send + 'a>> {
    Box::pin(async move {
        if parents.is_empty()
            || selection_set.selections.is_empty()
            || !selection_set_may_need_priming(doc, selection_set)
        {
            return Ok(());
        }

        let selection_ptr = std::ptr::from_ref(selection_set) as usize;

        // Group parents by their concrete GraphQL runtime type name (handles interfaces/unions cleanly).
        let is_concrete_object = matches!(
            schema.schema().types.get(selection_set.ty.as_str()),
            Some(ExtendedType::Object(_))
        );
        let mut by_runtime_type: BTreeMap<String, Vec<Arc<dyn GraphQLObject>>> = BTreeMap::new();
        if is_concrete_object {
            by_runtime_type.insert(selection_set.ty.as_str().to_owned(), parents.to_vec());
        } else {
            for parent in parents {
                let rv = ResolvedValue::Object(Arc::clone(parent));
                let rt = resolve_runtime_type(schema, &selection_set.ty, &rv).await?;
                by_runtime_type.entry(rt).or_default().push(Arc::clone(parent));
            }
        }

        for (graphql_ty, all_cohort_parents) in by_runtime_type {
            let cohort_model_name =
                resolve_object_model_name(schema, &graphql_ty, all_cohort_parents[0].as_ref());
            let cohort_pk = schema
                .models()
                .get(&cohort_model_name)
                .map(|m| m.primary_key())
                .unwrap_or("id");
            let cohort_parents = batch_registry.filter_unprimed_cohort(
                selection_ptr,
                &graphql_ty,
                &all_cohort_parents,
                cohort_pk,
            );
            if cohort_parents.is_empty() {
                continue;
            }

            let mut fields = Vec::new();
            collect_fields(
                schema.schema(),
                doc,
                selection_set,
                &graphql_ty,
                variables,
                &mut fields,
            );

            let sub_tasks: Vec<_> = fields
                .into_iter()
                .filter(|sub_field| {
                    sub_field.name != "__typename"
                        && (!sub_field.selection_set.selections.is_empty()
                            || sub_field.definition.directives.has("count")
                            || sub_field.definition.directives.has("aggregate")
                            || find_relation_directive(&sub_field.definition.directives).is_some())
                        && is_field_visible(schema, sub_field)
                        && !sub_field.definition.directives.has("mock")
                })
                .map(|sub_field| {
                    let graphql_ty = &graphql_ty;
                    let cohort_parents = &cohort_parents;
                    async move {
                        // 1. Sub-field is `@count(relation: "...")`
                        if let Some(count_dir) = sub_field.definition.directives.get("count")
                            && let Some(rel_name) = directive_string_arg(count_dir, "relation")
                        {
                            let arg_set = prepare_sub_args(
                                schema,
                                graphql_ty,
                                sub_field,
                                variables,
                                context.as_ref(),
                            )
                            .await?;
                            let args = arg_set.to_value_map();
                            let parent_model_name = resolve_object_model_name(
                                schema,
                                graphql_ty,
                                cohort_parents[0].as_ref(),
                            );
                            let parent_pk = schema
                                .models()
                                .get(&parent_model_name)
                                .map(|m| m.primary_key())
                                .unwrap_or("id");
                            let spec = resolve_named_relation_spec(
                                schema.models(),
                                &parent_model_name,
                                &rel_name,
                            )?;
                            let target_model = schema.models().get(&spec.target);
                            let query_spec = build_query_spec(
                                schema,
                                Some(graphql_ty),
                                sub_field,
                                &arg_set,
                                target_model,
                                true,
                            )?;
                            let loader: Arc<dyn ModelsLoader> = Arc::new(CountModelsLoader::new(
                                &parent_model_name,
                                spec,
                                query_spec,
                            ));
                            let key = build_batch_key(
                                graphql_ty,
                                sub_field.response_key().as_str(),
                                &rel_name,
                                &args,
                                "count",
                            );
                            batch_registry
                                .prime_cohort(key, loader, cohort_parents, parent_pk, schema.models())
                                .await?;
                            return Ok(());
                        }

                        // 2. Sub-field is `@aggregate(relation: "...")`
                        if let Some(agg_dir) = sub_field.definition.directives.get("aggregate")
                            && let Some(rel_name) = directive_string_arg(agg_dir, "relation")
                        {
                            let column = directive_string_arg(agg_dir, "column").ok_or_else(|| {
                                MeridiasBeaconError::directive(format!(
                                    "@aggregate on `{}` requires a `column` argument",
                                    sub_field.name
                                ))
                            })?;
                            let fn_raw =
                                super::schema::directive_enum_or_string_arg(agg_dir, "function")
                                    .ok_or_else(|| {
                                        MeridiasBeaconError::directive(format!(
                                            "@aggregate on `{}` requires a `function` argument",
                                            sub_field.name
                                        ))
                                    })?;
                            let function = AggregateFunction::from_graphql_name(&fn_raw)?;
                            let arg_set = prepare_sub_args(
                                schema,
                                graphql_ty,
                                sub_field,
                                variables,
                                context.as_ref(),
                            )
                            .await?;
                            let args = arg_set.to_value_map();
                            let parent_model_name = resolve_object_model_name(
                                schema,
                                graphql_ty,
                                cohort_parents[0].as_ref(),
                            );
                            let parent_pk = schema
                                .models()
                                .get(&parent_model_name)
                                .map(|m| m.primary_key())
                                .unwrap_or("id");
                            let spec = resolve_named_relation_spec(
                                schema.models(),
                                &parent_model_name,
                                &rel_name,
                            )?;
                            let target_model = schema.models().get(&spec.target);
                            let query_spec = build_query_spec(
                                schema,
                                Some(graphql_ty),
                                sub_field,
                                &arg_set,
                                target_model,
                                true,
                            )?;
                            let loader: Arc<dyn ModelsLoader> =
                                Arc::new(AggregateModelsLoader::new(
                                    &parent_model_name,
                                    spec,
                                    function,
                                    &column,
                                    query_spec,
                                ));
                            let key = build_batch_key(
                                graphql_ty,
                                sub_field.response_key().as_str(),
                                &rel_name,
                                &args,
                                &format!("aggregate:{function:?}:{column}"),
                            );
                            batch_registry
                                .prime_cohort(key, loader, cohort_parents, parent_pk, schema.models())
                                .await?;
                            return Ok(());
                        }

                        // Skip pre-priming when auth/policy/cache directives require per-field checks first.
                        let has_auth_or_cache_directive =
                            sub_field.definition.directives.iter().any(|d| {
                                matches!(
                                    d.name.as_str(),
                                    "guard"
                                        | "auth"
                                        | "whereAuth"
                                        | "can"
                                        | "canFind"
                                        | "canModel"
                                        | "canQuery"
                                        | "canResolved"
                                        | "canRoot"
                                        | "cache"
                                )
                            });
                        if has_auth_or_cache_directive {
                            return Ok(());
                        }

                        // 3. Sub-field is one of the 11 relation directives (`@belongsTo` .. `@morphedByMany`)
                        if let Some((rel_dir, kind)) =
                            find_relation_directive(&sub_field.definition.directives)
                        {
                            let arg_set = prepare_sub_args(
                                schema,
                                graphql_ty,
                                sub_field,
                                variables,
                                context.as_ref(),
                            )
                            .await?;
                            let args = arg_set.to_value_map();
                            let parent_model_name = resolve_object_model_name(
                                schema,
                                graphql_ty,
                                cohort_parents[0].as_ref(),
                            );
                            let parent_pk = schema
                                .models()
                                .get(&parent_model_name)
                                .map(|m| m.primary_key())
                                .unwrap_or("id");

                            let (rel_name, loader, loader_tag) =
                                build_relation_loader(RelationLoaderParams {
                                    schema,
                                    doc: Some(doc),
                                    graphql_parent_type: graphql_ty,
                                    parent_model_name: &parent_model_name,
                                    field: sub_field,
                                    rel_dir,
                                    kind,
                                    argument_set: &arg_set,
                                    args: &args,
                                    variables,
                                    query_auth: None,
                                })?;

                            let mut preloaded_children = Vec::new();
                            let mut to_prime = Vec::new();
                            for p in cohort_parents {
                                if let Some(pre) = try_preloaded_relation(
                                    p.as_ref(),
                                    &rel_name,
                                    sub_field,
                                    rel_dir,
                                    &args,
                                ) {
                                    preloaded_children.extend(collect_cohort_objects(&pre));
                                } else {
                                    to_prime.push(Arc::clone(p));
                                }
                            }

                            let mut next_children = preloaded_children;
                            if !to_prime.is_empty() {
                                let key = build_batch_key(
                                    graphql_ty,
                                    sub_field.response_key().as_str(),
                                    &rel_name,
                                    &args,
                                    &loader_tag,
                                );
                                let batch_loader = batch_registry
                                    .prime_cohort(
                                        key,
                                        loader,
                                        &to_prime,
                                        parent_pk,
                                        schema.models(),
                                    )
                                    .await?;

                                if !sub_field.selection_set.selections.is_empty() {
                                    if loader_tag.starts_with("paginated:") {
                                        let all_paginated_vals: Vec<ResolvedValue> = to_prime
                                            .iter()
                                            .filter_map(|p| batch_loader.get(p.as_ref(), parent_pk))
                                            .filter_map(|loaded| match loaded {
                                                LoadedRelation::Paginated(val) => Some(val),
                                                _ => None,
                                            })
                                            .collect();
                                        if let Some(combined_wrapper) =
                                            combine_paginated_wrappers(all_paginated_vals)
                                        {
                                            prime_selection_cohorts_for_value(
                                                schema,
                                                doc,
                                                &sub_field.selection_set,
                                                &combined_wrapper,
                                                variables,
                                                context,
                                                batch_registry,
                                            )
                                            .await?;
                                        }
                                    } else {
                                        for p in &to_prime {
                                            if let Some(loaded) =
                                                batch_loader.get(p.as_ref(), parent_pk)
                                            {
                                                match loaded {
                                                    LoadedRelation::Single(Some(obj)) => {
                                                        next_children.push(obj);
                                                    }
                                                    LoadedRelation::Many(items) => {
                                                        next_children.extend(items);
                                                    }
                                                    _ => {}
                                                }
                                            }
                                        }
                                    }
                                }
                            }

                            if !next_children.is_empty()
                                && !sub_field.selection_set.selections.is_empty()
                            {
                                prime_object_cohort(
                                    schema,
                                    doc,
                                    &sub_field.selection_set,
                                    &next_children,
                                    variables,
                                    context,
                                    batch_registry,
                                )
                                .await?;
                            }
                            return Ok(());
                        }

                        // 4. Plain nested field (e.g. `@with(relation: "posts")` without `@hasMany`)
                        if !sub_field.selection_set.selections.is_empty() {
                            let mut nested_children = Vec::new();
                            for p in cohort_parents {
                                if let Ok(Some(val)) = p.resolve_field(sub_field.name.as_str()) {
                                    nested_children.extend(collect_cohort_objects(&val));
                                }
                            }
                            if !nested_children.is_empty() {
                                prime_object_cohort(
                                    schema,
                                    doc,
                                    &sub_field.selection_set,
                                    &nested_children,
                                    variables,
                                    context,
                                    batch_registry,
                                )
                                .await?;
                            }
                        }
                        Ok::<(), MeridiasBeaconError>(())
                    }
                })
                .collect();

            super::concurrency::try_join_all_bounded(sub_tasks, 1).await?;
            batch_registry.mark_cohort_primed(
                selection_ptr,
                &graphql_ty,
                &cohort_parents,
                cohort_pk,
            );
        }

        Ok(())
    })
}

async fn prepare_sub_args(
    schema: &ExecutableSchema,
    parent_type: &str,
    field: &Field,
    variables: &JsonMap<String, JsonValue>,
    context: &dyn GraphQLContext,
) -> Result<ArgumentSet> {
    if field.arguments.is_empty() && field.definition.arguments.is_empty() {
        return ArgumentSetFactory::from_field(schema.schema(), field, variables);
    }
    prepare_field_arguments(schema, parent_type, field, variables, context).await
}

/// Extracts all [`GraphQLObject`]s contained in a [`ResolvedValue`] (handling single objects,
/// flat lists, and paginated `*Paginator` / `*SimplePaginator` / `*Connection` wrapper maps).
fn collect_cohort_objects(value: &ResolvedValue) -> Vec<Arc<dyn GraphQLObject>> {
    let mut out = Vec::new();
    collect_cohort_objects_into(value, &mut out);
    out
}

fn collect_cohort_objects_into(value: &ResolvedValue, out: &mut Vec<Arc<dyn GraphQLObject>>) {
    match value {
        ResolvedValue::Object(obj) => out.push(Arc::clone(obj)),
        ResolvedValue::List(items) => {
            for item in items {
                collect_cohort_objects_into(item, out);
            }
        }
        ResolvedValue::Map(map) => {
            if let Some(data) = map.get("data") {
                collect_cohort_objects_into(data, out);
            } else if let Some(ResolvedValue::List(edges)) = map.get("edges") {
                for edge in edges {
                    if let ResolvedValue::Map(edge_map) = edge
                        && let Some(node) = edge_map.get("node")
                    {
                        collect_cohort_objects_into(node, out);
                    }
                }
            } else if let Some(node) = map.get("node") {
                collect_cohort_objects_into(node, out);
            }
        }
        _ => {}
    }
}

fn replace_cohort_objects(
    value: ResolvedValue,
    annotated: &[Arc<dyn GraphQLObject>],
    cursor: &mut usize,
) -> ResolvedValue {
    match value {
        ResolvedValue::Object(orig) => {
            let next = annotated
                .get(*cursor)
                .map_or(orig, Arc::clone);
            *cursor += 1;
            ResolvedValue::Object(next)
        }
        ResolvedValue::List(items) => ResolvedValue::List(
            items
                .into_iter()
                .map(|item| replace_cohort_objects(item, annotated, cursor))
                .collect(),
        ),
        ResolvedValue::Map(mut map) => {
            if let Some(data) = map.remove("data") {
                let updated = replace_cohort_objects(data, annotated, cursor);
                map.insert("data".to_owned(), updated);
            } else if let Some(ResolvedValue::List(edges)) = map.remove("edges") {
                let updated_edges = edges
                    .into_iter()
                    .map(|edge| match edge {
                        ResolvedValue::Map(mut edge_map) => {
                            if let Some(node) = edge_map.remove("node") {
                                let updated = replace_cohort_objects(node, annotated, cursor);
                                edge_map.insert("node".to_owned(), updated);
                            }
                            ResolvedValue::Map(edge_map)
                        }
                        other => other,
                    })
                    .collect();
                map.insert("edges".to_owned(), ResolvedValue::List(updated_edges));
            }
            ResolvedValue::Map(map)
        }
        other => other,
    }
}

fn combine_paginated_wrappers(wrappers: Vec<ResolvedValue>) -> Option<ResolvedValue> {
    if wrappers.is_empty() {
        return None;
    }
    let mut all_data = Vec::new();
    let mut all_edges = Vec::new();
    for wrapper in wrappers {
        if let ResolvedValue::Map(mut map) = wrapper {
            if let Some(ResolvedValue::List(items)) = map.remove("data") {
                all_data.extend(items);
            }
            if let Some(ResolvedValue::List(edges)) = map.remove("edges") {
                all_edges.extend(edges);
            }
        }
    }
    let mut combined = BTreeMap::new();
    if !all_data.is_empty() {
        combined.insert("data".to_owned(), ResolvedValue::List(all_data));
    }
    if !all_edges.is_empty() {
        combined.insert("edges".to_owned(), ResolvedValue::List(all_edges));
    }
    (!combined.is_empty()).then_some(ResolvedValue::Map(combined))
}
