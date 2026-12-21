//! Selection-set traversal, value completion, leaf serialization, type resolution,
//! visibility checks, and runtime deprecation recording.

use std::collections::BTreeMap;
use std::sync::Arc;

use apollo_compiler::Node;
use apollo_compiler::ast::{DirectiveList, NamedType, Type as AstType};
use apollo_compiler::executable::{Field, Selection, SelectionSet};
use apollo_compiler::schema::ExtendedType;
use apollo_compiler::validation::Valid;
use apollo_compiler::{ExecutableDocument, Schema};
use serde_json::{Map as JsonMap, Value as JsonValue};

use crate::ast::ASTHelper;
use crate::auth::RequestAuthCache;
use crate::cache_control::CacheControl;
use crate::directives::arguments::{
    InjectDirective, coerce_injected_scalar_value, resolve_injected_target_type_name,
};
use crate::directives::types::{
    DeprecatedDirective, DeprecatedKind, DeprecatedUsage, InterfaceDirective, UnionDirective,
};
#[cfg(feature = "tracing")]
use crate::error::ClientSafe;
use crate::error::{MeridiasBeaconError, Result};
#[cfg(feature = "database")]
use crate::orm::BatchLoaderRegistry;

use super::BoxExecFuture;
use super::inputs::prepare_field_arguments;
use super::middleware::{
    FieldPipelineParams, check_throttle_and_validation, execute_resolved_field_pipeline,
};
use crate::execution::arguments::{
    Argument, ArgumentSet, ArgumentType, NamedType as ArgNamedType, ast_value_to_json,
};
use crate::execution::auth_cache::{
    PrepareFieldCacheParams, apply_cache_control_for_cached_selection, apply_field_cache_control,
    apply_type_cache_control, enforce_pre_resolution_auth, prepare_field_cache, store_cached_field,
};
use crate::execution::context::{AuthenticatedContextWrapper, GraphQLContext};
use crate::execution::ecosystem::OperationTraceHandle;
use crate::execution::error_handler::{ErrorPool, GraphQLLocation};
use crate::execution::introspection::{is_ast_element_visible, is_schema_element_visible};
use crate::execution::schema::{ArgumentMap, ExecutableSchema, directive_string_arg};
use crate::execution::value::ResolvedValue;

pub(super) struct SelectionExecutionParams<'a> {
    pub(super) schema: &'a ExecutableSchema,
    pub(super) doc: &'a Valid<ExecutableDocument>,
    pub(super) selection_set: &'a SelectionSet,
    pub(super) parent: &'a ResolvedValue,
    pub(super) variables: &'a JsonMap<String, JsonValue>,
    pub(super) introspection_root_fields: &'a JsonMap<String, JsonValue>,
    pub(super) context: &'a Arc<dyn GraphQLContext>,
    pub(super) auth_cache: Option<&'a RequestAuthCache>,
    pub(super) path: Vec<JsonValue>,
    pub(super) error_pool: &'a ErrorPool,
    pub(super) cache_control: Option<&'a CacheControl>,
    pub(super) parent_max_age: Option<u64>,
    #[cfg(feature = "database")]
    pub(super) batch_registry: Option<&'a BatchLoaderRegistry>,
    #[cfg(feature = "defer")]
    pub(super) deferred_tasks: Option<&'a mut Vec<crate::defer::DeferredTask>>,
    pub(super) broadcast_root: Option<&'a JsonValue>,
    pub(super) trace: Option<&'a OperationTraceHandle>,
    pub(super) debug: bool,
}

pub(super) fn execute_selection_set<'a>(
    params: SelectionExecutionParams<'a>,
) -> BoxExecFuture<'a, Option<JsonValue>> {
    Box::pin(async move {
        let SelectionExecutionParams {
            schema,
            doc,
            selection_set,
            parent,
            variables,
            introspection_root_fields,
            context,
            auth_cache,
            path,
            error_pool,
            cache_control,
            parent_max_age,
            #[cfg(feature = "database")]
            batch_registry,
            #[cfg(feature = "defer")]
            mut deferred_tasks,
            broadcast_root,
            trace,
            debug,
        } = params;

        let runtime_type = match resolve_runtime_type(schema, &selection_set.ty, parent).await {
            Ok(ty) => ty,
            Err(err) => {
                error_pool.record(&err, path, Vec::new(), schema.error_handlers(), debug);
                return None;
            }
        };

        let type_max_age = apply_type_cache_control(
            schema,
            selection_set.ty.as_str(),
            &runtime_type,
            cache_control,
            parent_max_age,
        );

        #[cfg(not(feature = "defer"))]
        if let Err(err) = crate::execution::async_subscriptions::check_selection_set_defer_disabled(
            doc,
            selection_set,
            variables,
        ) {
            error_pool.record(&err, path, Vec::new(), schema.error_handlers(), debug);
            return None;
        }

        #[cfg(feature = "defer")]
        let fields = if deferred_tasks.is_some() {
            let mut eager_fields = Vec::new();
            let mut deferred_specs = Vec::new();
            if let Err(err) = crate::execution::async_subscriptions::collect_fields_with_defer(
                schema.schema(),
                doc,
                selection_set,
                &runtime_type,
                variables,
                &mut eager_fields,
                &mut deferred_specs,
            ) {
                error_pool.record(&err, path, Vec::new(), schema.error_handlers(), debug);
                return None;
            }
            if !deferred_specs.is_empty()
                && let Some(tasks_out) = deferred_tasks.as_deref_mut()
            {
                crate::execution::async_subscriptions::schedule_deferred_specs(
                    crate::execution::async_subscriptions::DeferredScheduleParams {
                        schema,
                        doc,
                        parent,
                        runtime_type: &runtime_type,
                        variables,
                        context,
                        path: &path,
                        specs: deferred_specs,
                        debug,
                    },
                    tasks_out,
                );
            }
            merge_repeated_fields(eager_fields)
        } else {
            let mut raw = Vec::new();
            collect_fields(
                schema.schema(),
                doc,
                selection_set,
                &runtime_type,
                variables,
                &mut raw,
            );
            merge_repeated_fields(raw.into_iter().cloned().collect())
        };

        #[cfg(not(feature = "defer"))]
        let fields = {
            let mut raw = Vec::new();
            collect_fields(
                schema.schema(),
                doc,
                selection_set,
                &runtime_type,
                variables,
                &mut raw,
            );
            merge_repeated_fields(raw.into_iter().cloned().collect())
        };

        let mut map = JsonMap::with_capacity(fields.len());
        for field in &fields {
            if let Some(ok) = try_execute_leaf_scalar_sync(
                schema,
                doc,
                &runtime_type,
                field,
                parent,
                &path,
                error_pool,
                broadcast_root,
                trace,
                debug,
                &mut map,
            ) {
                if !ok {
                    return None;
                }
                continue;
            }
            if !execute_single_field_into_map(
                SingleFieldExecParams {
                    schema,
                    doc,
                    parent_selection_ty: &selection_set.ty,
                    runtime_type: &runtime_type,
                    field,
                    parent,
                    variables,
                    introspection_root_fields,
                    context,
                    auth_cache,
                    path: &path,
                    error_pool,
                    cache_control,
                    type_max_age,
                    #[cfg(feature = "database")]
                    batch_registry,
                    #[cfg(feature = "defer")]
                    deferred_tasks: deferred_tasks.as_deref_mut(),
                    broadcast_root,
                    trace,
                    debug,
                },
                &mut map,
            )
            .await
            {
                return None;
            }
        }

        Some(JsonValue::Object(map))
    })
}

#[cfg(feature = "defer")]
fn selection_set_has_defer(doc: &Valid<ExecutableDocument>, selection_set: &SelectionSet) -> bool {
    let mut visited = std::collections::HashSet::new();
    selection_set_has_defer_inner(doc, selection_set, &mut visited)
}

#[cfg(feature = "defer")]
fn selection_set_has_defer_inner<'doc>(
    doc: &'doc Valid<ExecutableDocument>,
    selection_set: &'doc SelectionSet,
    visited: &mut std::collections::HashSet<&'doc str>,
) -> bool {
    for sel in &selection_set.selections {
        match sel {
            Selection::Field(f) => {
                if f.directives.has("defer") {
                    return true;
                }
            }
            Selection::InlineFragment(inline) => {
                if inline.directives.has("defer")
                    || selection_set_has_defer_inner(doc, &inline.selection_set, visited)
                {
                    return true;
                }
            }
            Selection::FragmentSpread(spread) => {
                if spread.directives.has("defer") {
                    return true;
                }
                if visited.insert(spread.fragment_name.as_str())
                    && let Some(frag) = doc.fragments.get(&spread.fragment_name)
                    && selection_set_has_defer_inner(doc, &frag.selection_set, visited)
                {
                    return true;
                }
            }
        }
    }
    false
}

fn merge_repeated_fields(fields: Vec<Node<Field>>) -> Vec<Node<Field>> {
    if fields.len() <= 1 {
        return fields;
    }
    // Fast path: 99.9% of queries have distinct response keys; skip BTreeMap + String allocations.
    let mut has_duplicate = false;
    'outer: for i in 0..fields.len() {
        let key_i = fields[i].response_key().as_str();
        for f_j in &fields[(i + 1)..] {
            if f_j.response_key().as_str() == key_i {
                has_duplicate = true;
                break 'outer;
            }
        }
    }
    if !has_duplicate {
        return fields;
    }

    let mut order: Vec<String> = Vec::with_capacity(fields.len());
    let mut grouped: BTreeMap<String, Node<Field>> = BTreeMap::new();
    for field in fields {
        let key = field.response_key().as_str().to_owned();
        if let Some(existing) = grouped.get_mut(&key) {
            if !field.selection_set.selections.is_empty() {
                let extra = field.selection_set.selections.clone();
                existing.make_mut().selection_set.selections.extend(extra);
            }
        } else {
            order.push(key.clone());
            grouped.insert(key, field);
        }
    }
    order
        .into_iter()
        .filter_map(|key| grouped.remove(&key))
        .collect()
}

pub(in crate::execution) struct SingleFieldExecParams<'a> {
    pub(in crate::execution) schema: &'a ExecutableSchema,
    pub(in crate::execution) doc: &'a Valid<ExecutableDocument>,
    pub(in crate::execution) parent_selection_ty: &'a NamedType,
    pub(in crate::execution) runtime_type: &'a str,
    pub(in crate::execution) field: &'a Field,
    pub(in crate::execution) parent: &'a ResolvedValue,
    pub(in crate::execution) variables: &'a JsonMap<String, JsonValue>,
    pub(in crate::execution) introspection_root_fields: &'a JsonMap<String, JsonValue>,
    pub(in crate::execution) context: &'a Arc<dyn GraphQLContext>,
    pub(in crate::execution) auth_cache: Option<&'a RequestAuthCache>,
    pub(in crate::execution) path: &'a [JsonValue],
    pub(in crate::execution) error_pool: &'a ErrorPool,
    pub(in crate::execution) cache_control: Option<&'a CacheControl>,
    pub(in crate::execution) type_max_age: Option<u64>,
    #[cfg(feature = "database")]
    pub(in crate::execution) batch_registry: Option<&'a BatchLoaderRegistry>,
    #[cfg(feature = "defer")]
    pub(in crate::execution) deferred_tasks: Option<&'a mut Vec<crate::defer::DeferredTask>>,
    pub(in crate::execution) broadcast_root: Option<&'a JsonValue>,
    pub(in crate::execution) trace: Option<&'a OperationTraceHandle>,
    pub(in crate::execution) debug: bool,
}

pub(in crate::execution) async fn execute_single_field_into_map(
    params: SingleFieldExecParams<'_>,
    map: &mut JsonMap<String, JsonValue>,
) -> bool {
    let SingleFieldExecParams {
        schema,
        doc,
        parent_selection_ty,
        runtime_type,
        field,
        parent,
        variables,
        introspection_root_fields,
        context,
        auth_cache,
        path,
        error_pool,
        cache_control,
        type_max_age,
        #[cfg(feature = "database")]
        batch_registry,
        #[cfg(feature = "defer")]
        deferred_tasks,
        broadcast_root,
        trace,
        debug,
    } = params;
    let response_key = field.response_key().as_str().to_owned();
    let is_non_null = field.ty().is_non_null();

    let finish_null = |map: &mut JsonMap<String, JsonValue>| -> bool {
        if is_non_null {
            false
        } else {
            map.insert(response_key.clone(), JsonValue::Null);
            true
        }
    };

    if path.is_empty() && matches!(field.name.as_str(), "__schema" | "__type") {
        if let Some(val) = introspection_root_fields.get(&response_key) {
            if val.is_null() && is_non_null {
                return false;
            }
            map.insert(response_key, val.clone());
            return true;
        }
        return finish_null(map);
    }

    if let Some(ok) = try_execute_leaf_scalar_sync(
        schema,
        doc,
        runtime_type,
        field,
        parent,
        path,
        error_pool,
        broadcast_root,
        trace,
        debug,
        map,
    ) {
        return ok;
    }

    let mut field_path = Vec::with_capacity(path.len() + 1);
    field_path.extend_from_slice(path);
    field_path.push(JsonValue::String(response_key.clone()));

    if !is_field_visible(schema, field) {
        let err = MeridiasBeaconError::Execution(format!(
            "Field `{parent_selection_ty}.{}` is hidden in environment `{}`",
            field.name,
            schema.app_env()
        ));
        error_pool.record(
            &err,
            field_path,
            field_location(doc, field),
            schema.error_handlers(),
            debug,
        );
        return finish_null(map);
    }

    if let Err(err) =
        crate::execution::ecosystem::enforce_field_feature_flags(schema, runtime_type, field, context)
            .await
    {
        error_pool.record(
            &err,
            field_path,
            field_location(doc, field),
            schema.error_handlers(),
            debug,
        );
        return finish_null(map);
    }

    record_field_deprecation(schema, parent_selection_ty.as_str(), field);

    let field_max_age =
        match apply_field_cache_control(schema, runtime_type, field, cache_control, type_max_age) {
            Ok(v) => v,
            Err(err) => {
                error_pool.record(
                    &err,
                    field_path,
                    field_location(doc, field),
                    schema.error_handlers(),
                    debug,
                );
                return finish_null(map);
            }
        };

    let mut argument_set =
        match prepare_field_arguments(schema, runtime_type, field, variables, context.as_ref()).await
        {
            Ok(s) => s,
            Err(err) => {
                error_pool.record(
                    &err,
                    field_path,
                    field_location(doc, field),
                    schema.error_handlers(),
                    debug,
                );
                return finish_null(map);
            }
        };
    let mut args = argument_set.to_value_map();

    if let Err(err) = check_throttle_and_validation(
        schema,
        runtime_type,
        field,
        &argument_set,
        &args,
        context.as_ref(),
    )
    .await
    {
        error_pool.record(
            &err,
            field_path,
            field_location(doc, field),
            schema.error_handlers(),
            debug,
        );
        return finish_null(map);
    }

    let pre_auth = match enforce_pre_resolution_auth(
        schema,
        runtime_type,
        field,
        parent,
        &args,
        context.as_ref(),
        auth_cache,
    )
    .await
    {
        Ok(auth) => auth,
        Err(err) => {
            error_pool.record(
                &err,
                field_path,
                field_location(doc, field),
                schema.error_handlers(),
                debug,
            );
            return finish_null(map);
        }
    };

    let effective_context: Arc<dyn GraphQLContext>;
    let field_context: &Arc<dyn GraphQLContext> = if let Some(ref auth_user) = pre_auth.auth_user {
        inject_authenticated_user_args(
            schema.schema(),
            field,
            &auth_user.id,
            &mut argument_set,
            &mut args,
        );
        if context.authenticated_user().is_none() || context.user_id().is_none() {
            effective_context = Arc::new(AuthenticatedContextWrapper::new(
                Arc::clone(context),
                auth_user.clone(),
            ));
            &effective_context
        } else {
            context
        }
    } else {
        context
    };

    let prepared_cache = match prepare_field_cache(PrepareFieldCacheParams {
        schema,
        doc,
        runtime_type,
        field,
        parent,
        args: &args,
        variables,
        auth_user: pre_auth.auth_user.as_ref(),
        context: field_context.as_ref(),
    }) {
        Ok(c) => c,
        Err(err) => {
            error_pool.record(
                &err,
                field_path,
                field_location(doc, field),
                schema.error_handlers(),
                debug,
            );
            return finish_null(map);
        }
    };

    if let Some(ref cache_entry) = prepared_cache {
        match schema
            .query_cache()
            .get_with_strict::<JsonValue>(&cache_entry.key, !debug)
            .await
        {
            Ok(Some(cached_json)) => {
                if cached_json.is_null() && is_non_null {
                    let err = MeridiasBeaconError::Execution(format!(
                        "Cannot return null for non-nullable field `{runtime_type}.{}`.",
                        field.name
                    ));
                    error_pool.record(
                        &err,
                        field_path,
                        field_location(doc, field),
                        schema.error_handlers(),
                        debug,
                    );
                    return false;
                }
                if !field.selection_set.selections.is_empty() {
                    apply_cache_control_for_cached_selection(
                        schema,
                        doc,
                        &field.selection_set,
                        &cached_json,
                        variables,
                        cache_control,
                        field_max_age,
                    );
                }
                map.insert(response_key, cached_json);
                return true;
            }
            Ok(None) => {}
            Err(err) => {
                error_pool.record(
                    &err,
                    field_path,
                    field_location(doc, field),
                    schema.error_handlers(),
                    debug,
                );
                return finish_null(map);
            }
        }
    }

    let resolve_fut = execute_resolved_field_pipeline(FieldPipelineParams {
        schema,
        doc: Some(doc),
        parent_selection_ty,
        runtime_type,
        field,
        parent,
        variables,
        argument_set,
        args,
        query_auth: pre_auth.query_auth,
        pre_auth_user: pre_auth.auth_user.as_ref(),
        auth_cache,
        context: field_context,
        field_path: &field_path,
        #[cfg(feature = "database")]
        batch_registry,
        broadcast_root,
        debug,
    });

    #[cfg(feature = "tracing")]
    let resolved_res = {
        let mut _span_guard =
            trace.and_then(|t| t.start_field_span(schema, runtime_type, field, &field_path));
        if ::tracing::enabled!(::tracing::Level::DEBUG) {
            let otel_field_span = crate::tracing::field_span(
                runtime_type,
                field.name.as_str(),
                &field.ty().to_string(),
            );
            let out = ::tracing::Instrument::instrument(resolve_fut, otel_field_span.clone()).await;
            if let Err(ref err) = out {
                let span_msg = if err.is_client_safe() || debug {
                    err.to_string()
                } else {
                    "Internal server error".to_owned()
                };
                crate::tracing::record_span_error(
                    &otel_field_span,
                    err.get_category(),
                    &span_msg,
                );
                if let Some(g) = _span_guard.take() {
                    g.finish_with_error(span_msg);
                }
            } else if let Some(g) = _span_guard.take() {
                g.finish();
            }
            out
        } else {
            let out = resolve_fut.await;
            if let Err(ref err) = out {
                if let Some(g) = _span_guard.take() {
                    let span_msg = if err.is_client_safe() || debug {
                        err.to_string()
                    } else {
                        "Internal server error".to_owned()
                    };
                    g.finish_with_error(span_msg);
                }
            } else if let Some(g) = _span_guard.take() {
                g.finish();
            }
            out
        }
    };
    #[cfg(not(feature = "tracing"))]
    let resolved_res = {
        let _ = trace;
        resolve_fut.await
    };

    let resolved = match resolved_res {
        Ok(val) => val,
        Err(err) => {
            error_pool.record(
                &err,
                field_path,
                field_location(doc, field),
                schema.error_handlers(),
                debug,
            );
            return finish_null(map);
        }
    };

    #[cfg(feature = "database")]
    let resolved = match crate::execution::batching::apply_eager_load_directives(
        schema,
        field,
        resolved,
        batch_registry,
    )
    .await
    {
        Ok(val) => val,
        Err(err) => {
            error_pool.record(
                &err,
                field_path,
                field_location(doc, field),
                schema.error_handlers(),
                debug,
            );
            return finish_null(map);
        }
    };

    #[cfg(not(feature = "database"))]
    if !field.definition.directives.has("mock")
        && let Some(eager_dir) = field.definition.directives.iter().find(|d| {
            matches!(
                d.name.as_str(),
                "with" | "withCount" | "withRelation" | "lazyLoad"
            )
        })
    {
        let err = MeridiasBeaconError::directive(format!(
            "@{} on field `{}` requires the `database` feature on `meridias-beacon`",
            eager_dir.name, field.name
        ));
        error_pool.record(
            &err,
            field_path,
            field_location(doc, field),
            schema.error_handlers(),
            debug,
        );
        return finish_null(map);
    }

    #[cfg(feature = "database")]
    if let Some(reg) = batch_registry
        && !field.selection_set.selections.is_empty()
        && crate::execution::batching::selection_set_may_need_priming(doc, &field.selection_set)
        && let Err(err) = crate::execution::batching::prime_selection_cohorts_for_value(
            schema,
            doc,
            &field.selection_set,
            &resolved,
            variables,
            field_context,
            reg,
        )
        .await
    {
        error_pool.record(
            &err,
            field_path,
            field_location(doc, field),
            schema.error_handlers(),
            debug,
        );
        return finish_null(map);
    }

    let err_before = error_pool.len();
    let completed = if field.selection_set.selections.is_empty()
        && !matches!(field.ty(), AstType::List(_) | AstType::NonNullList(_))
        && !matches!(resolved, ResolvedValue::List(_))
    {
        let val = if matches!(resolved, ResolvedValue::Null) {
            JsonValue::Null
        } else {
            serialize_leaf_value(LeafSerializeParams {
                schema,
                parent_type: runtime_type,
                field,
                value: &resolved,
                path: field_path.clone(),
                doc,
                error_pool,
                debug,
            })
        };
        if val.is_null() && is_non_null {
            if error_pool.len() == err_before {
                let err = MeridiasBeaconError::Execution(format!(
                    "Cannot return null for non-nullable field `{runtime_type}.{}`.",
                    field.name
                ));
                error_pool.record(
                    &err,
                    field_path,
                    field_location(doc, field),
                    schema.error_handlers(),
                    debug,
                );
            }
            return false;
        }
        val
    } else {
        let Some(completed) = complete_value(CompleteValueParams {
            schema,
            doc,
            parent_type: runtime_type,
            field,
            expected_ty: field.ty(),
            value: &resolved,
            variables,
            context: field_context,
            auth_cache,
            path: field_path.clone(),
            error_pool,
            cache_control,
            field_max_age,
            #[cfg(feature = "database")]
            batch_registry,
            #[cfg(feature = "defer")]
            deferred_tasks,
            broadcast_root,
            trace,
            debug,
        })
        .await
        else {
            return false;
        };
        completed
    };

    if let Some(ref cache_entry) = prepared_cache
        && error_pool.len() == err_before
        && let Err(err) = store_cached_field(
            schema,
            runtime_type,
            field,
            cache_entry,
            &resolved,
            &completed,
            !debug,
        )
        .await
    {
        error_pool.record(
            &err,
            field_path,
            field_location(doc, field),
            schema.error_handlers(),
            debug,
        );
        return finish_null(map);
    }

    map.insert(response_key, completed);
    true
}

struct CompleteValueParams<'a> {
    schema: &'a ExecutableSchema,
    doc: &'a Valid<ExecutableDocument>,
    parent_type: &'a str,
    field: &'a Field,
    expected_ty: &'a AstType,
    value: &'a ResolvedValue,
    variables: &'a JsonMap<String, JsonValue>,
    context: &'a Arc<dyn GraphQLContext>,
    auth_cache: Option<&'a RequestAuthCache>,
    path: Vec<JsonValue>,
    error_pool: &'a ErrorPool,
    cache_control: Option<&'a CacheControl>,
    field_max_age: Option<u64>,
    #[cfg(feature = "database")]
    batch_registry: Option<&'a BatchLoaderRegistry>,
    #[cfg(feature = "defer")]
    deferred_tasks: Option<&'a mut Vec<crate::defer::DeferredTask>>,
    broadcast_root: Option<&'a JsonValue>,
    trace: Option<&'a OperationTraceHandle>,
    debug: bool,
}

fn complete_value<'a>(params: CompleteValueParams<'a>) -> BoxExecFuture<'a, Option<JsonValue>> {
    Box::pin(async move {
        let CompleteValueParams {
            schema,
            doc,
            parent_type,
            field,
            expected_ty,
            value,
            variables,
            context,
            auth_cache,
            path,
            error_pool,
            cache_control,
            field_max_age,
            #[cfg(feature = "database")]
            batch_registry,
            #[cfg(feature = "defer")]
            mut deferred_tasks,
            broadcast_root,
            trace,
            debug,
        } = params;

        let is_non_null = expected_ty.is_non_null();
        let err_before = error_pool.len();

        let nullable_result: Option<JsonValue> = match expected_ty {
            AstType::List(inner_ty) | AstType::NonNullList(inner_ty) => match value {
                ResolvedValue::Null => Some(JsonValue::Null),
                ResolvedValue::List(items) => {
                    // Hoist concrete Object selection-set field collection outside the list loop.
                    let can_hoist_object_list = !items.is_empty()
                        && !field.selection_set.selections.is_empty()
                        && matches!(inner_ty.as_ref(), AstType::Named(_) | AstType::NonNullNamed(_))
                        && matches!(
                            schema.schema().types.get(field.selection_set.ty.as_str()),
                            Some(ExtendedType::Object(_))
                        )
                        && {
                            #[cfg(feature = "defer")]
                            {
                                deferred_tasks.is_none()
                                    || !selection_set_has_defer(doc, &field.selection_set)
                            }
                            #[cfg(not(feature = "defer"))]
                            {
                                true
                            }
                        };

                    if can_hoist_object_list {
                        let runtime_type = field.selection_set.ty.as_str();
                        let type_max_age = apply_type_cache_control(
                            schema,
                            runtime_type,
                            runtime_type,
                            cache_control,
                            field_max_age,
                        );
                        #[cfg(not(feature = "defer"))]
                        if let Err(err) =
                            crate::execution::async_subscriptions::check_selection_set_defer_disabled(
                                doc,
                                &field.selection_set,
                                variables,
                            )
                        {
                            error_pool.record(&err, path, Vec::new(), schema.error_handlers(), debug);
                            return if is_non_null { None } else { Some(JsonValue::Null) };
                        }
                        let mut raw = Vec::new();
                        collect_fields(
                            schema.schema(),
                            doc,
                            &field.selection_set,
                            runtime_type,
                            variables,
                            &mut raw,
                        );
                        let collected_fields =
                            merge_repeated_fields(raw.into_iter().cloned().collect());
                        let field_plans = build_hoisted_field_plans(
                            schema,
                            runtime_type,
                            &collected_fields,
                            broadcast_root,
                            trace,
                        );

                        let item_non_null = inner_ty.is_non_null();
                        let empty_intro = JsonMap::new();
                        let mut out = Vec::with_capacity(items.len());
                        let mut item_path = Vec::with_capacity(path.len() + 1);
                        item_path.extend_from_slice(&path);
                        item_path.push(JsonValue::from(0usize));

                        for (idx, item) in items.iter().enumerate() {
                            *item_path.last_mut().expect("pushed index slot") = JsonValue::from(idx);
                            match item {
                                ResolvedValue::Null => {
                                    if item_non_null {
                                        let err = MeridiasBeaconError::Execution(format!(
                                            "Cannot return null for non-nullable field `{parent_type}.{}`.",
                                            field.name
                                        ));
                                        error_pool.record(
                                            &err,
                                            item_path,
                                            field_location(doc, field),
                                            schema.error_handlers(),
                                            debug,
                                        );
                                        return if is_non_null {
                                            None
                                        } else {
                                            Some(JsonValue::Null)
                                        };
                                    }
                                    out.push(JsonValue::Null);
                                }
                                ResolvedValue::Object(_) | ResolvedValue::Map(_) => {
                                    let mut obj_map = JsonMap::with_capacity(collected_fields.len());
                                    let mut ok = true;
                                    for (sub_field, plan) in
                                        collected_fields.iter().zip(&field_plans)
                                    {
                                        match *plan {
                                            HoistedFieldPlan::Typename => {
                                                obj_map.insert(
                                                    sub_field.response_key().as_str().to_owned(),
                                                    JsonValue::String(runtime_type.to_owned()),
                                                );
                                                continue;
                                            }
                                            HoistedFieldPlan::PlainBuiltinScalar {
                                                scalar_name,
                                                is_non_null: field_non_null,
                                            } => {
                                                if let Some(step_ok) =
                                                    execute_hoisted_builtin_scalar_sync(
                                                        schema,
                                                        doc,
                                                        runtime_type,
                                                        sub_field,
                                                        scalar_name,
                                                        field_non_null,
                                                        item,
                                                        &item_path,
                                                        error_pool,
                                                        debug,
                                                        &mut obj_map,
                                                    )
                                                {
                                                    if !step_ok {
                                                        ok = false;
                                                        break;
                                                    }
                                                    continue;
                                                }
                                            }
                                            HoistedFieldPlan::Generic => {
                                                if let Some(step_ok) = try_execute_leaf_scalar_sync(
                                                    schema,
                                                    doc,
                                                    runtime_type,
                                                    sub_field,
                                                    item,
                                                    &item_path,
                                                    error_pool,
                                                    broadcast_root,
                                                    trace,
                                                    debug,
                                                    &mut obj_map,
                                                ) {
                                                    if !step_ok {
                                                        ok = false;
                                                        break;
                                                    }
                                                    continue;
                                                }
                                            }
                                        }
                                        if !execute_single_field_into_map(
                                            SingleFieldExecParams {
                                                schema,
                                                doc,
                                                parent_selection_ty: &field.selection_set.ty,
                                                runtime_type,
                                                field: sub_field,
                                                parent: item,
                                                variables,
                                                introspection_root_fields: &empty_intro,
                                                context,
                                                auth_cache,
                                                path: &item_path,
                                                error_pool,
                                                cache_control,
                                                type_max_age,
                                                #[cfg(feature = "database")]
                                                batch_registry,
                                                #[cfg(feature = "defer")]
                                                deferred_tasks: deferred_tasks.as_deref_mut(),
                                                broadcast_root,
                                                trace,
                                                debug,
                                            },
                                            &mut obj_map,
                                        )
                                        .await
                                        {
                                            ok = false;
                                            break;
                                        }
                                    }
                                    if ok {
                                        out.push(JsonValue::Object(obj_map));
                                    } else if item_non_null {
                                        return if is_non_null {
                                            None
                                        } else {
                                            Some(JsonValue::Null)
                                        };
                                    } else {
                                        out.push(JsonValue::Null);
                                    }
                                }
                                _ => {
                                    let Some(completed) = complete_value(CompleteValueParams {
                                        schema,
                                        doc,
                                        parent_type,
                                        field,
                                        expected_ty: inner_ty,
                                        value: item,
                                        variables,
                                        context,
                                        auth_cache,
                                        path: item_path.clone(),
                                        error_pool,
                                        cache_control,
                                        field_max_age,
                                        #[cfg(feature = "database")]
                                        batch_registry,
                                        #[cfg(feature = "defer")]
                                        deferred_tasks: deferred_tasks.as_deref_mut(),
                                        broadcast_root,
                                        trace,
                                        debug,
                                    })
                                    .await
                                    else {
                                        return if is_non_null {
                                            None
                                        } else {
                                            Some(JsonValue::Null)
                                        };
                                    };
                                    out.push(completed);
                                }
                            }
                        }
                        Some(JsonValue::Array(out))
                    } else {
                        let mut out = Vec::with_capacity(items.len());
                        for (idx, item) in items.iter().enumerate() {
                            let mut item_path = Vec::with_capacity(path.len() + 1);
                            item_path.extend_from_slice(&path);
                            item_path.push(JsonValue::from(idx));
                            let Some(completed) = complete_value(CompleteValueParams {
                                schema,
                                doc,
                                parent_type,
                                field,
                                expected_ty: inner_ty,
                                value: item,
                                variables,
                                context,
                                auth_cache,
                                path: item_path,
                                error_pool,
                                cache_control,
                                field_max_age,
                                #[cfg(feature = "database")]
                                batch_registry,
                                #[cfg(feature = "defer")]
                                deferred_tasks: deferred_tasks.as_deref_mut(),
                                broadcast_root,
                                trace,
                                debug,
                            })
                            .await
                            else {
                                return if is_non_null {
                                    None
                                } else {
                                    Some(JsonValue::Null)
                                };
                            };
                            out.push(completed);
                        }
                        Some(JsonValue::Array(out))
                    }
                }
                _ => {
                    let err = MeridiasBeaconError::Execution(format!(
                        "Expected iterable list for field `{parent_type}.{}`.",
                        field.name
                    ));
                    error_pool.record(
                        &err,
                        path.clone(),
                        field_location(doc, field),
                        schema.error_handlers(),
                        debug,
                    );
                    Some(JsonValue::Null)
                }
            },
            AstType::Named(_) | AstType::NonNullNamed(_) => match value {
                ResolvedValue::Null => Some(JsonValue::Null),
                ResolvedValue::List(items) => {
                    let mut out = Vec::with_capacity(items.len());
                    for (idx, item) in items.iter().enumerate() {
                        let mut item_path = Vec::with_capacity(path.len() + 1);
                        item_path.extend_from_slice(&path);
                        item_path.push(JsonValue::from(idx));
                        let completed = complete_value(CompleteValueParams {
                            schema,
                            doc,
                            parent_type,
                            field,
                            expected_ty,
                            value: item,
                            variables,
                            context,
                            auth_cache,
                            path: item_path,
                            error_pool,
                            cache_control,
                            field_max_age,
                            #[cfg(feature = "database")]
                            batch_registry,
                            #[cfg(feature = "defer")]
                            deferred_tasks: deferred_tasks.as_deref_mut(),
                            broadcast_root,
                            trace,
                            debug,
                        })
                        .await?;
                        out.push(completed);
                    }
                    Some(JsonValue::Array(out))
                }
                ResolvedValue::Map(_) | ResolvedValue::Object(_)
                    if !field.selection_set.selections.is_empty() =>
                {
                    let empty_intro = JsonMap::new();
                    let obj = execute_selection_set(SelectionExecutionParams {
                        schema,
                        doc,
                        selection_set: &field.selection_set,
                        parent: value,
                        variables,
                        introspection_root_fields: &empty_intro,
                        context,
                        auth_cache,
                        path: path.clone(),
                        error_pool,
                        cache_control,
                        parent_max_age: field_max_age,
                        #[cfg(feature = "database")]
                        batch_registry,
                        #[cfg(feature = "defer")]
                        deferred_tasks,
                        broadcast_root,
                        trace,
                        debug,
                    })
                    .await;
                    Some(obj.unwrap_or(JsonValue::Null))
                }
                leaf => Some(serialize_leaf_value(LeafSerializeParams {
                    schema,
                    parent_type,
                    field,
                    value: leaf,
                    path: path.clone(),
                    doc,
                    error_pool,
                    debug,
                })),
            },
        };

        if is_non_null {
            match nullable_result {
                None | Some(JsonValue::Null) => {
                    if error_pool.len() == err_before {
                        let err = MeridiasBeaconError::Execution(format!(
                            "Cannot return null for non-nullable field `{parent_type}.{}`.",
                            field.name
                        ));
                        error_pool.record(
                            &err,
                            path,
                            field_location(doc, field),
                            schema.error_handlers(),
                            debug,
                        );
                    }
                    None
                }
                some => some,
            }
        } else {
            nullable_result
        }
    })
}

struct LeafSerializeParams<'a> {
    schema: &'a ExecutableSchema,
    parent_type: &'a str,
    field: &'a Field,
    value: &'a ResolvedValue,
    path: Vec<JsonValue>,
    doc: &'a ExecutableDocument,
    error_pool: &'a ErrorPool,
    debug: bool,
}

fn serialize_leaf_value(params: LeafSerializeParams<'_>) -> JsonValue {
    let LeafSerializeParams {
        schema,
        parent_type,
        field,
        value,
        path,
        doc,
        error_pool,
        debug,
    } = params;
    let inner_type_name = field.ty().inner_named_type().as_str();
    let raw_json = match schema.schema().types.get(inner_type_name) {
        Some(ExtendedType::Scalar(_)) => {
            if let Some(scalar_impl) = schema.scalar_for(inner_type_name) {
                match scalar_impl.serialize(value) {
                    Ok(json) => json,
                    Err(err) => {
                        error_pool.record(
                            &err,
                            path,
                            field_location(doc, field),
                            schema.error_handlers(),
                            debug,
                        );
                        return JsonValue::Null;
                    }
                }
            } else {
                let raw = value.into_scalar_json();
                match validate_builtin_scalar_output(inner_type_name, &raw) {
                    Ok(valid) => valid,
                    Err(err) => {
                        error_pool.record(
                            &err,
                            path,
                            field_location(doc, field),
                            schema.error_handlers(),
                            debug,
                        );
                        return JsonValue::Null;
                    }
                }
            }
        }
        Some(ExtendedType::Enum(_)) => {
            let json = value.into_scalar_json();
            if let Some(enum_impl) = schema.enums().get(inner_type_name)
                && let Some(member) = enum_impl.to_graphql_name(&json)
            {
                JsonValue::String(member.to_owned())
            } else {
                json
            }
        }
        _ => value.into_scalar_json(),
    };

    match crate::execution::ecosystem::encode_global_id_field_value(
        schema,
        parent_type,
        field,
        raw_json,
    ) {
        Ok(val) => val,
        Err(err) => {
            error_pool.record(
                &err,
                path,
                field_location(doc, field),
                schema.error_handlers(),
                debug,
            );
            JsonValue::Null
        }
    }
}

fn validate_builtin_scalar_output(scalar_name: &str, value: &JsonValue) -> Result<JsonValue> {
    validate_builtin_scalar_output_owned(scalar_name, value.clone())
}

fn validate_builtin_scalar_output_owned(scalar_name: &str, value: JsonValue) -> Result<JsonValue> {
    if value.is_null() {
        return Ok(JsonValue::Null);
    }
    match scalar_name {
        "Boolean" => match value {
            JsonValue::Bool(_) => Ok(value),
            JsonValue::Number(ref n) if n.as_i64() == Some(0) => Ok(JsonValue::Bool(false)),
            JsonValue::Number(ref n) if n.as_i64() == Some(1) => Ok(JsonValue::Bool(true)),
            other => Err(MeridiasBeaconError::Execution(format!(
                "Boolean cannot represent a non boolean value: {other}"
            ))),
        },
        "Int" => match value {
            JsonValue::Number(ref n) if n.as_i64().is_some() => Ok(value),
            other => Err(MeridiasBeaconError::Execution(format!(
                "Int cannot represent non-integer value: {other}"
            ))),
        },
        "Float" => match value {
            JsonValue::Number(ref n) if n.as_f64().is_some_and(f64::is_finite) => Ok(value),
            other => Err(MeridiasBeaconError::Execution(format!(
                "Float cannot represent non numeric value: {other}"
            ))),
        },
        "String" => match value {
            JsonValue::String(_) => Ok(value),
            JsonValue::Number(_) | JsonValue::Bool(_) => Ok(JsonValue::String(value.to_string())),
            other => Err(MeridiasBeaconError::Execution(format!(
                "String cannot represent value: {other}"
            ))),
        },
        "ID" => match value {
            JsonValue::String(_) => Ok(value),
            JsonValue::Number(ref n) if n.as_i64().is_some() || n.as_u64().is_some() => {
                Ok(JsonValue::String(n.to_string()))
            }
            other => Err(MeridiasBeaconError::Execution(format!(
                "ID cannot represent value: {other}"
            ))),
        },
        _ => Ok(value),
    }
}

#[derive(Clone, Copy)]
enum HoistedFieldPlan<'a> {
    Typename,
    PlainBuiltinScalar {
        scalar_name: &'a str,
        is_non_null: bool,
    },
    Generic,
}

fn can_use_plain_leaf_fast_path(
    schema: &ExecutableSchema,
    runtime_type: &str,
    field: &Field,
    broadcast_root: Option<&JsonValue>,
    trace: Option<&OperationTraceHandle>,
) -> bool {
    let fast_flags = schema.fast_flags();
    #[cfg(feature = "tracing")]
    let debug_tracing_enabled = ::tracing::enabled!(::tracing::Level::DEBUG);
    #[cfg(not(feature = "tracing"))]
    let debug_tracing_enabled = false;

    field.selection_set.selections.is_empty()
        && field.definition.directives.is_empty()
        && field.arguments.is_empty()
        && field.definition.arguments.is_empty()
        && broadcast_root.is_none()
        && !matches!(field.ty(), AstType::List(_) | AstType::NonNullList(_))
        && !matches!(field.name.as_str(), "_service" | "_entities" | "node")
        && !fast_flags.has_visibility_directives
        && !fast_flags.has_feature_directives
        && !fast_flags.has_object_guard_directives
        && !fast_flags.has_cache_control_directives
        && !fast_flags.has_object_namespace_directives
        && schema.field_middlewares().is_empty()
        && schema.validation_engine().validators().is_empty()
        && schema.find_resolver(runtime_type, field.name.as_str()).is_none()
        && !debug_tracing_enabled
        && trace.is_none_or(|t| !t.is_active())
}

fn build_hoisted_field_plans<'a>(
    schema: &'a ExecutableSchema,
    runtime_type: &str,
    fields: &'a [Node<Field>],
    broadcast_root: Option<&JsonValue>,
    trace: Option<&OperationTraceHandle>,
) -> Vec<HoistedFieldPlan<'a>> {
    let fast_flags = schema.fast_flags();
    let mut plans = Vec::with_capacity(fields.len());
    for field in fields {
        if field.name == "__typename" {
            plans.push(HoistedFieldPlan::Typename);
            continue;
        }
        if !fast_flags.has_global_id_directives
            && can_use_plain_leaf_fast_path(schema, runtime_type, field, broadcast_root, trace)
        {
            let inner_type_name = field.ty().inner_named_type().as_str();
            if matches!(
                schema.schema().types.get(inner_type_name),
                Some(ExtendedType::Scalar(_))
            ) && schema.scalar_for(inner_type_name).is_none()
            {
                plans.push(HoistedFieldPlan::PlainBuiltinScalar {
                    scalar_name: inner_type_name,
                    is_non_null: field.ty().is_non_null(),
                });
                continue;
            }
        }
        plans.push(HoistedFieldPlan::Generic);
    }
    plans
}

#[allow(clippy::too_many_arguments)]
fn execute_hoisted_builtin_scalar_sync(
    schema: &ExecutableSchema,
    doc: &ExecutableDocument,
    runtime_type: &str,
    field: &Field,
    scalar_name: &str,
    is_non_null: bool,
    parent: &ResolvedValue,
    path: &[JsonValue],
    error_pool: &ErrorPool,
    debug: bool,
    map: &mut JsonMap<String, JsonValue>,
) -> Option<bool> {
    let resolved_res = match parent {
        ResolvedValue::Object(obj) => match obj.resolve_field(field.name.as_str()) {
            Ok(Some(val)) => Ok(val),
            Ok(None) => Err(MeridiasBeaconError::Execution(format!(
                "Field `{}` does not exist on Rust object `{}` (exact match required; use @rename to map differing names)",
                field.name,
                obj.type_name()
            ))),
            Err(err) => Err(err),
        },
        ResolvedValue::Map(m) => Ok(m
            .get(field.name.as_str())
            .cloned()
            .unwrap_or(ResolvedValue::Null)),
        _ => return None,
    };

    let response_key = field.response_key().as_str();
    let build_path = || {
        let mut p = Vec::with_capacity(path.len() + 1);
        p.extend_from_slice(path);
        p.push(JsonValue::String(response_key.to_owned()));
        p
    };

    let resolved = match resolved_res {
        Ok(v) => v,
        Err(err) => {
            error_pool.record(
                &err,
                build_path(),
                field_location(doc, field),
                schema.error_handlers(),
                debug,
            );
            return Some(if is_non_null {
                false
            } else {
                map.insert(response_key.to_owned(), JsonValue::Null);
                true
            });
        }
    };

    if matches!(resolved, ResolvedValue::List(_)) {
        return None;
    }

    let err_before = error_pool.len();
    let completed = if matches!(resolved, ResolvedValue::Null) {
        JsonValue::Null
    } else {
        let raw = resolved.into_scalar_json_owned();
        match validate_builtin_scalar_output_owned(scalar_name, raw) {
            Ok(valid) => valid,
            Err(err) => {
                error_pool.record(
                    &err,
                    build_path(),
                    field_location(doc, field),
                    schema.error_handlers(),
                    debug,
                );
                JsonValue::Null
            }
        }
    };

    if completed.is_null() && is_non_null {
        if error_pool.len() == err_before {
            let err = MeridiasBeaconError::Execution(format!(
                "Cannot return null for non-nullable field `{runtime_type}.{}`.",
                field.name
            ));
            error_pool.record(
                &err,
                build_path(),
                field_location(doc, field),
                schema.error_handlers(),
                debug,
            );
        }
        return Some(false);
    }

    map.insert(response_key.to_owned(), completed);
    Some(true)
}

#[allow(clippy::too_many_arguments)]
fn try_execute_leaf_scalar_sync(
    schema: &ExecutableSchema,
    doc: &ExecutableDocument,
    runtime_type: &str,
    field: &Field,
    parent: &ResolvedValue,
    path: &[JsonValue],
    error_pool: &ErrorPool,
    broadcast_root: Option<&JsonValue>,
    trace: Option<&OperationTraceHandle>,
    debug: bool,
    map: &mut JsonMap<String, JsonValue>,
) -> Option<bool> {
    if field.name == "__typename" {
        map.insert(
            field.response_key().as_str().to_owned(),
            JsonValue::String(runtime_type.to_owned()),
        );
        return Some(true);
    }

    if !matches!(parent, ResolvedValue::Object(_) | ResolvedValue::Map(_))
        || !can_use_plain_leaf_fast_path(schema, runtime_type, field, broadcast_root, trace)
    {
        return None;
    }

    let is_non_null = field.ty().is_non_null();
    let response_key = field.response_key().as_str();
    let resolved_res = match parent {
        ResolvedValue::Object(obj) => match obj.resolve_field(field.name.as_str()) {
            Ok(Some(val)) => Ok(val),
            Ok(None) => Err(MeridiasBeaconError::Execution(format!(
                "Field `{}` does not exist on Rust object `{}` (exact match required; use @rename to map differing names)",
                field.name,
                obj.type_name()
            ))),
            Err(err) => Err(err),
        },
        ResolvedValue::Map(m) => Ok(m
            .get(field.name.as_str())
            .cloned()
            .unwrap_or(ResolvedValue::Null)),
        _ => unreachable!(),
    };

    let resolved = match resolved_res {
        Ok(v) => v,
        Err(err) => {
            let mut field_path = Vec::with_capacity(path.len() + 1);
            field_path.extend_from_slice(path);
            field_path.push(JsonValue::String(response_key.to_owned()));
            error_pool.record(
                &err,
                field_path,
                field_location(doc, field),
                schema.error_handlers(),
                debug,
            );
            return Some(if is_non_null {
                false
            } else {
                map.insert(response_key.to_owned(), JsonValue::Null);
                true
            });
        }
    };

    if matches!(resolved, ResolvedValue::List(_)) {
        return None;
    }

    let err_before = error_pool.len();
    let completed = if matches!(resolved, ResolvedValue::Null) {
        JsonValue::Null
    } else {
        serialize_leaf_value_owned_lazy_path(
            schema,
            runtime_type,
            field,
            resolved,
            path,
            response_key,
            doc,
            error_pool,
            debug,
        )
    };
    if completed.is_null() && is_non_null {
        if error_pool.len() == err_before {
            let mut field_path = Vec::with_capacity(path.len() + 1);
            field_path.extend_from_slice(path);
            field_path.push(JsonValue::String(response_key.to_owned()));
            let err = MeridiasBeaconError::Execution(format!(
                "Cannot return null for non-nullable field `{runtime_type}.{}`.",
                field.name
            ));
            error_pool.record(
                &err,
                field_path,
                field_location(doc, field),
                schema.error_handlers(),
                debug,
            );
        }
        return Some(false);
    }
    map.insert(response_key.to_owned(), completed);
    Some(true)
}

#[allow(clippy::too_many_arguments)]
fn serialize_leaf_value_owned_lazy_path(
    schema: &ExecutableSchema,
    parent_type: &str,
    field: &Field,
    value: ResolvedValue,
    parent_path: &[JsonValue],
    response_key: &str,
    doc: &ExecutableDocument,
    error_pool: &ErrorPool,
    debug: bool,
) -> JsonValue {
    let build_path = || {
        let mut p = Vec::with_capacity(parent_path.len() + 1);
        p.extend_from_slice(parent_path);
        p.push(JsonValue::String(response_key.to_owned()));
        p
    };
    let inner_type_name = field.ty().inner_named_type().as_str();
    let raw_json = match schema.schema().types.get(inner_type_name) {
        Some(ExtendedType::Scalar(_)) => {
            if let Some(scalar_impl) = schema.scalar_for(inner_type_name) {
                match scalar_impl.serialize(&value) {
                    Ok(json) => json,
                    Err(err) => {
                        error_pool.record(
                            &err,
                            build_path(),
                            field_location(doc, field),
                            schema.error_handlers(),
                            debug,
                        );
                        return JsonValue::Null;
                    }
                }
            } else {
                let raw = value.into_scalar_json_owned();
                match validate_builtin_scalar_output_owned(inner_type_name, raw) {
                    Ok(valid) => valid,
                    Err(err) => {
                        error_pool.record(
                            &err,
                            build_path(),
                            field_location(doc, field),
                            schema.error_handlers(),
                            debug,
                        );
                        return JsonValue::Null;
                    }
                }
            }
        }
        Some(ExtendedType::Enum(_)) => {
            let json = value.into_scalar_json_owned();
            if let Some(enum_impl) = schema.enums().get(inner_type_name)
                && let Some(member) = enum_impl.to_graphql_name(&json)
            {
                JsonValue::String(member.to_owned())
            } else {
                json
            }
        }
        _ => value.into_scalar_json_owned(),
    };

    match crate::execution::ecosystem::encode_global_id_field_value(
        schema,
        parent_type,
        field,
        raw_json,
    ) {
        Ok(val) => val,
        Err(err) => {
            error_pool.record(
                &err,
                build_path(),
                field_location(doc, field),
                schema.error_handlers(),
                debug,
            );
            JsonValue::Null
        }
    }
}

pub(in crate::execution) fn is_field_visible(schema: &ExecutableSchema, field: &Field) -> bool {
    if !schema.fast_flags().has_visibility_directives {
        return true;
    }
    let env = schema.app_env();
    if !is_ast_element_visible(&field.definition.directives, env) {
        return false;
    }
    let inner_ty = field.ty().inner_named_type().as_str();
    if let Some(ty) = schema.schema().types.get(inner_ty)
        && !is_schema_element_visible(ty.directives(), env)
    {
        return false;
    }
    true
}

fn record_field_deprecation(schema: &ExecutableSchema, parent_type: &str, field: &Field) {
    if let Some(dep_dir) = field.definition.directives.get("deprecated") {
        schema.deprecated_usage().record(DeprecatedUsage {
            coordinate: format!("{parent_type}.{}", field.name),
            kind: DeprecatedKind::Field,
            reason: DeprecatedDirective::from_directive(dep_dir).reason,
        });
    }
}

pub(in crate::execution) async fn resolve_runtime_type(
    schema: &ExecutableSchema,
    selection_ty: &NamedType,
    parent: &ResolvedValue,
) -> Result<String> {
    let ty_name = selection_ty.as_str();
    match schema.schema().types.get(ty_name) {
        Some(ExtendedType::Object(_)) => return Ok(ty_name.to_owned()),
        Some(ExtendedType::Interface(iface)) => {
            let resolver_key = iface
                .directives
                .get("interface")
                .and_then(|dir| InterfaceDirective::from_directive(&dir.node))
                .map(|d| d.resolve_type);
            let resolver = resolver_key
                .as_deref()
                .and_then(|k| schema.type_resolvers().get(k))
                .or_else(|| schema.type_resolvers().get(ty_name));
            if let Some(tr) = resolver
                && let Some(resolved) = tr.resolve_type(parent, ty_name).await?
            {
                return Ok(resolved);
            }
            if let ResolvedValue::Object(obj) = parent
                && let Some(matched) =
                    find_concrete_type_for_object(schema, obj.type_name(), Some(ty_name), None)
            {
                return Ok(matched);
            }
        }
        Some(ExtendedType::Union(union_ty)) => {
            let resolver_key = union_ty
                .directives
                .get("union")
                .and_then(|dir| UnionDirective::from_directive(&dir.node))
                .map(|d| d.resolve_type);
            let resolver = resolver_key
                .as_deref()
                .and_then(|k| schema.type_resolvers().get(k))
                .or_else(|| schema.type_resolvers().get(ty_name));
            if let Some(tr) = resolver
                && let Some(resolved) = tr.resolve_type(parent, ty_name).await?
            {
                return Ok(resolved);
            }
            if let ResolvedValue::Object(obj) = parent
                && let Some(matched) =
                    find_concrete_type_for_object(schema, obj.type_name(), None, Some(union_ty))
            {
                return Ok(matched);
            }
        }
        _ => {}
    }
    Ok(parent_type_name(parent, ty_name).to_owned())
}

fn inject_authenticated_user_args(
    schema: &Schema,
    field: &Field,
    user_id: &str,
    argument_set: &mut ArgumentSet,
    args: &mut ArgumentMap,
) {
    let return_ty = field.ty().inner_named_type().as_str();
    for dir in ASTHelper::find_directives(&field.definition.directives, "inject") {
        let Some(inject) = InjectDirective::from_directive(dir) else {
            continue;
        };
        if !matches!(inject.context_path.as_str(), "user.id" | "user_id") {
            continue;
        }
        let target = inject.target_name();
        let target_ty = resolve_injected_target_type_name(
            schema,
            &field.definition.arguments,
            Some(return_ty),
            target,
        );
        let value = coerce_injected_scalar_value(
            JsonValue::String(user_id.to_owned()),
            target_ty.as_deref(),
        );
        let arg_ty_name = target_ty.unwrap_or_else(|| {
            if value.is_i64() {
                "Int".to_owned()
            } else {
                "String".to_owned()
            }
        });
        args.insert(target.to_owned(), value.clone());
        if let Some(existing) = argument_set.arguments.get_mut(target) {
            existing.value = value;
        } else {
            argument_set.arguments.insert(
                target.to_owned(),
                Argument::simple(
                    target,
                    value,
                    ArgumentType::Named(ArgNamedType {
                        name: arg_ty_name,
                        non_null: false,
                    }),
                ),
            );
        }
    }
}

fn find_concrete_type_for_object(
    schema: &ExecutableSchema,
    rust_type_name: &str,
    interface_name: Option<&str>,
    union_ty: Option<&apollo_compiler::schema::UnionType>,
) -> Option<String> {
    let matches_container = |obj: &apollo_compiler::schema::ObjectType| {
        if let Some(iface) = interface_name {
            return obj
                .implements_interfaces
                .iter()
                .any(|i| i.name.as_str() == iface);
        }
        if let Some(u) = union_ty {
            return u.members.iter().any(|m| m.name.as_str() == obj.name.as_str());
        }
        true
    };

    if let Some(ExtendedType::Object(obj)) = schema.schema().types.get(rust_type_name)
        && matches_container(obj)
    {
        return Some(rust_type_name.to_owned());
    }

    for (name, ty) in &schema.schema().types {
        if let ExtendedType::Object(obj) = ty
            && matches_container(obj)
            && obj
                .directives
                .get("model")
                .and_then(|d| directive_string_arg(&d.node, "class"))
                .is_some_and(|class| class == rust_type_name)
        {
            return Some(name.as_str().to_owned());
        }
    }
    None
}

#[cfg(feature = "subscriptions")]
pub(in crate::execution) fn collect_fields_ignoring_defer<'doc>(
    schema: &Schema,
    doc: &'doc Valid<ExecutableDocument>,
    selection_set: &'doc SelectionSet,
    runtime_type: &str,
    variables: &JsonMap<String, JsonValue>,
    out: &mut Vec<&'doc apollo_compiler::Node<Field>>,
) {
    collect_fields(schema, doc, selection_set, runtime_type, variables, out);
}

pub(in crate::execution) fn collect_fields<'doc>(
    schema: &Schema,
    doc: &'doc Valid<ExecutableDocument>,
    selection_set: &'doc SelectionSet,
    runtime_type: &str,
    variables: &JsonMap<String, JsonValue>,
    out: &mut Vec<&'doc apollo_compiler::Node<Field>>,
) {
    for selection in &selection_set.selections {
        match selection {
            Selection::Field(field) => {
                if should_include(&field.directives, variables) {
                    out.push(field);
                }
            }
            Selection::InlineFragment(inline) => {
                if !should_include(&inline.directives, variables) {
                    continue;
                }
                if inline
                    .type_condition
                    .as_ref()
                    .is_none_or(|cond| type_matches_condition(schema, runtime_type, cond.as_str()))
                {
                    collect_fields(
                        schema,
                        doc,
                        &inline.selection_set,
                        runtime_type,
                        variables,
                        out,
                    );
                }
            }
            Selection::FragmentSpread(spread) => {
                if !should_include(&spread.directives, variables) {
                    continue;
                }
                if let Some(frag) = doc.fragments.get(&spread.fragment_name)
                    && type_matches_condition(schema, runtime_type, frag.selection_set.ty.as_str())
                {
                    collect_fields(
                        schema,
                        doc,
                        &frag.selection_set,
                        runtime_type,
                        variables,
                        out,
                    );
                }
            }
        }
    }
}

pub(in crate::execution) fn should_include(
    directives: &DirectiveList,
    variables: &JsonMap<String, JsonValue>,
) -> bool {
    if let Some(skip) = directives.get("skip")
        && directive_bool_arg_with_vars(skip, "if", variables) == Some(true)
    {
        return false;
    }
    if let Some(include) = directives.get("include")
        && directive_bool_arg_with_vars(include, "if", variables) == Some(false)
    {
        return false;
    }
    true
}

pub(in crate::execution) fn directive_bool_arg_with_vars(
    dir: &apollo_compiler::ast::Directive,
    arg_name: &str,
    variables: &JsonMap<String, JsonValue>,
) -> Option<bool> {
    let val = dir.specified_argument_by_name(arg_name)?;
    ast_value_to_json(val, variables)?.as_bool()
}

pub(in crate::execution) fn type_matches_condition(
    schema: &Schema,
    runtime_type: &str,
    condition: &str,
) -> bool {
    if runtime_type == condition {
        return true;
    }
    if let Some(ExtendedType::Object(obj)) = schema.types.get(runtime_type)
        && obj
            .implements_interfaces
            .iter()
            .any(|iface| iface.name.as_str() == condition)
    {
        return true;
    }
    if let Some(ExtendedType::Union(union_ty)) = schema.types.get(condition)
        && union_ty
            .members
            .iter()
            .any(|member| member.name.as_str() == runtime_type)
    {
        return true;
    }
    false
}

fn parent_type_name<'a>(parent: &'a ResolvedValue, fallback: &'a str) -> &'a str {
    match parent {
        ResolvedValue::Object(obj) => obj.type_name(),
        ResolvedValue::Map(map) => match map.get("__typename") {
            Some(ResolvedValue::Scalar(JsonValue::String(s))) => s.as_str(),
            _ => fallback,
        },
        _ => fallback,
    }
}

pub(in crate::execution) fn field_location(doc: &ExecutableDocument, field: &Field) -> Vec<GraphQLLocation> {
    field
        .name
        .location()
        .and_then(|span| span.line_column(&doc.sources))
        .map(GraphQLLocation::from)
        .into_iter()
        .collect()
}
