//! Async GraphQL execution integration for Subscriptions (`@subscription`,
//! `@broadcast`), Async Mutations (`@async`, `AsyncRoot`, `AsyncMutationQueue`), and
//! Incremental Delivery (`@defer`, `Defer`).

#[cfg(feature = "subscriptions")]
use std::collections::BTreeMap;
#[cfg(any(feature = "defer", feature = "async-mutations", feature = "subscriptions"))]
use std::sync::Arc;

#[cfg(any(feature = "defer", feature = "async-mutations"))]
use apollo_compiler::ast::NamedType;
#[cfg(any(feature = "defer", feature = "async-mutations", feature = "subscriptions"))]
use apollo_compiler::executable::Field;
#[cfg(feature = "subscriptions")]
use apollo_compiler::executable::Operation;
use apollo_compiler::executable::{Selection, SelectionSet};
#[cfg(any(feature = "async-mutations", feature = "subscriptions"))]
use apollo_compiler::schema::ExtendedType;
use apollo_compiler::validation::Valid;
use apollo_compiler::ExecutableDocument;
#[cfg(feature = "async-mutations")]
use apollo_compiler::Name;
#[cfg(any(feature = "defer", feature = "async-mutations"))]
use apollo_compiler::Node;
use serde_json::{Map as JsonMap, Value as JsonValue};

#[cfg(any(feature = "async-mutations", feature = "subscriptions", not(feature = "defer")))]
use crate::error::MeridiasBeaconError;
use crate::error::Result;

#[cfg(any(feature = "defer", feature = "async-mutations", feature = "subscriptions"))]
use super::context::GraphQLContext;
#[cfg(any(feature = "defer", feature = "subscriptions"))]
use super::error_handler::ErrorPool;
#[cfg(feature = "defer")]
use super::executor::{
    SingleFieldExecParams, execute_single_field_into_map, should_include, type_matches_condition,
};
#[cfg(feature = "async-mutations")]
use super::executor::{FieldPipelineParams, execute_resolved_field_pipeline};
#[cfg(feature = "subscriptions")]
use super::executor::{
    collect_fields_ignoring_defer, execute_inner_with_options, field_location,
    prepare_field_arguments,
};
#[cfg(not(feature = "defer"))]
use super::executor::directive_bool_arg_with_vars;
#[cfg(feature = "subscriptions")]
use super::response::SingleResponse;
#[cfg(any(feature = "defer", feature = "async-mutations", feature = "subscriptions"))]
use super::schema::ExecutableSchema;
#[cfg(feature = "async-mutations")]
use super::schema::ArgumentMap;
#[cfg(any(feature = "defer", feature = "async-mutations", feature = "subscriptions"))]
use super::value::ResolvedValue;

#[cfg(feature = "async-mutations")]
use super::arguments::ArgumentSetFactory;
#[cfg(feature = "async-mutations")]
use crate::async_mutations::{AsyncDirective, AsyncMutation, AsyncRoot};
#[cfg(feature = "defer")]
use crate::defer::{DeferrableDirective, DeferredResolution, DeferredTask};
#[cfg(feature = "subscriptions")]
use crate::subscriptions::{BroadcastDirective, Subscriber, SubscriptionDirective};

/// Checks whether a non-defer build encounters an active `@defer` directive on `directives`.
#[cfg(not(feature = "defer"))]
pub(crate) fn check_defer_disabled_error(
    directives: &apollo_compiler::ast::DirectiveList,
    variables: &JsonMap<String, JsonValue>,
) -> Result<()> {
    if let Some(dir) = directives.get("defer") {
        let is_active = directive_bool_arg_with_vars(dir, "if", variables).unwrap_or(true);
        if is_active {
            return Err(MeridiasBeaconError::directive(
                "@defer requires the `defer` feature on `meridias-beacon`",
            ));
        }
    }
    Ok(())
}

/// Inspects a selection's `@defer` directive under `--no-default-features`.
#[cfg(not(feature = "defer"))]
pub(crate) fn check_selection_defer_disabled(
    selection: &Selection,
    variables: &JsonMap<String, JsonValue>,
) -> Result<()> {
    match selection {
        Selection::Field(f) => check_defer_disabled_error(&f.directives, variables),
        Selection::InlineFragment(i) => check_defer_disabled_error(&i.directives, variables),
        Selection::FragmentSpread(s) => check_defer_disabled_error(&s.directives, variables),
    }
}

/// Recursively inspects a selection set for active `@defer` directives under `--no-default-features`.
#[cfg(not(feature = "defer"))]
pub(crate) fn check_selection_set_defer_disabled(
    doc: &Valid<ExecutableDocument>,
    selection_set: &SelectionSet,
    variables: &JsonMap<String, JsonValue>,
) -> Result<()> {
    for selection in &selection_set.selections {
        check_selection_defer_disabled(selection, variables)?;
        match selection {
            Selection::Field(_) => {}
            Selection::InlineFragment(inline) => {
                check_selection_set_defer_disabled(doc, &inline.selection_set, variables)?;
            }
            Selection::FragmentSpread(spread) => {
                if let Some(frag) = doc.fragments.get(&spread.fragment_name) {
                    check_selection_set_defer_disabled(doc, &frag.selection_set, variables)?;
                }
            }
        }
    }
    Ok(())
}

/// Description of a deferred selection captured during `collect_fields_with_defer`.
#[cfg(feature = "defer")]
#[derive(Debug, Clone)]
pub(crate) enum DeferredSelectionSpec {
    Field {
        field: Node<Field>,
        label: Option<String>,
    },
    SelectionSet {
        selection_set: SelectionSet,
        label: Option<String>,
    },
}

/// Collects eager fields for the current payload while separating active `@defer` selections.
#[cfg(feature = "defer")]
pub(crate) fn collect_fields_with_defer<'doc>(
    schema: &apollo_compiler::Schema,
    doc: &'doc Valid<ExecutableDocument>,
    selection_set: &'doc SelectionSet,
    runtime_type: &str,
    variables: &JsonMap<String, JsonValue>,
    out_fields: &mut Vec<Node<Field>>,
    out_deferred: &mut Vec<DeferredSelectionSpec>,
) -> Result<()> {
    for selection in &selection_set.selections {
        match selection {
            Selection::Field(field) => {
                if !should_include(&field.directives, variables) {
                    continue;
                }
                if let Some(defer_dir) =
                    DeferrableDirective::from_selection(selection, Some(variables))?
                    && defer_dir.is_deferred()
                {
                    out_deferred.push(DeferredSelectionSpec::Field {
                        field: field.clone(),
                        label: defer_dir.label.clone(),
                    });
                    continue;
                }
                out_fields.push(field.clone());
            }
            Selection::InlineFragment(inline) => {
                if !should_include(&inline.directives, variables) {
                    continue;
                }
                if !inline
                    .type_condition
                    .as_ref()
                    .is_none_or(|cond| type_matches_condition(schema, runtime_type, cond.as_str()))
                {
                    continue;
                }
                if let Some(defer_dir) =
                    DeferrableDirective::from_selection(selection, Some(variables))?
                    && defer_dir.is_deferred()
                {
                    out_deferred.push(DeferredSelectionSpec::SelectionSet {
                        selection_set: inline.selection_set.clone(),
                        label: defer_dir.label.clone(),
                    });
                    continue;
                }
                collect_fields_with_defer(
                    schema,
                    doc,
                    &inline.selection_set,
                    runtime_type,
                    variables,
                    out_fields,
                    out_deferred,
                )?;
            }
            Selection::FragmentSpread(spread) => {
                if !should_include(&spread.directives, variables) {
                    continue;
                }
                let Some(frag) = doc.fragments.get(&spread.fragment_name) else {
                    continue;
                };
                if !type_matches_condition(schema, runtime_type, frag.selection_set.ty.as_str()) {
                    continue;
                }
                if let Some(defer_dir) =
                    DeferrableDirective::from_selection(selection, Some(variables))?
                    && defer_dir.is_deferred()
                {
                    out_deferred.push(DeferredSelectionSpec::SelectionSet {
                        selection_set: frag.selection_set.clone(),
                        label: defer_dir.label.clone(),
                    });
                    continue;
                }
                collect_fields_with_defer(
                    schema,
                    doc,
                    &frag.selection_set,
                    runtime_type,
                    variables,
                    out_fields,
                    out_deferred,
                )?;
            }
        }
    }
    Ok(())
}

/// Parameters for scheduling deferred `@defer` selections via [`schedule_deferred_specs`].
#[cfg(feature = "defer")]
pub(crate) struct DeferredScheduleParams<'a> {
    pub(crate) schema: &'a ExecutableSchema,
    pub(crate) doc: &'a Valid<ExecutableDocument>,
    pub(crate) parent: &'a ResolvedValue,
    pub(crate) runtime_type: &'a str,
    pub(crate) variables: &'a JsonMap<String, JsonValue>,
    pub(crate) context: &'a Arc<dyn GraphQLContext>,
    pub(crate) path: &'a [JsonValue],
    pub(crate) specs: Vec<DeferredSelectionSpec>,
    pub(crate) debug: bool,
}

/// Schedules deferred fragment/field selections onto `deferred_tasks` as `'static` tasks.
#[cfg(feature = "defer")]
pub(crate) fn schedule_deferred_specs(
    params: DeferredScheduleParams<'_>,
    out_tasks: &mut Vec<DeferredTask>,
) {
    let DeferredScheduleParams {
        schema,
        doc,
        parent,
        runtime_type,
        variables,
        context,
        path,
        specs,
        debug,
    } = params;
    for spec in specs {
        let schema_owned = schema.clone();
        let doc_owned = doc.clone();
        let parent_owned = parent.clone();
        let runtime_type_owned = runtime_type.to_owned();
        let variables_owned = variables.clone();
        let context_owned = Arc::clone(context);
        let path_owned = path.to_vec();

        match spec {
            DeferredSelectionSpec::Field { field, label } => {
                out_tasks.push(DeferredTask::new(path.to_vec(), label, async move {
                    let error_pool = ErrorPool::new();
                    let mut nested_tasks = Vec::new();
                    let mut map = JsonMap::new();
                    #[cfg(feature = "database")]
                    let batch_registry = schema_owned
                        .effective_batchload_relations()
                        .then(crate::orm::BatchLoaderRegistry::new);

                    let rt_named = NamedType::new_unchecked(&runtime_type_owned);
                    let empty_intro = JsonMap::new();
                    let ok = execute_single_field_into_map(
                        SingleFieldExecParams {
                            schema: &schema_owned,
                            doc: &doc_owned,
                            parent_selection_ty: &rt_named,
                            runtime_type: &runtime_type_owned,
                            field: &field,
                            parent: &parent_owned,
                            variables: &variables_owned,
                            introspection_root_fields: &empty_intro,
                            context: &context_owned,
                            auth_cache: None,
                            path: &path_owned,
                            error_pool: &error_pool,
                            cache_control: None,
                            type_max_age: None,
                            #[cfg(feature = "database")]
                            batch_registry: batch_registry.as_ref(),
                            deferred_tasks: Some(&mut nested_tasks),
                            broadcast_root: None,
                            trace: None,
                            debug,
                        },
                        &mut map,
                    )
                    .await;

                    DeferredResolution::with_data_and_errors(
                        ok.then_some(JsonValue::Object(map)),
                        error_pool.take_all(),
                    )
                    .with_nested(nested_tasks)
                }));
            }
            DeferredSelectionSpec::SelectionSet {
                selection_set,
                label,
            } => {
                out_tasks.push(DeferredTask::new(path.to_vec(), label, async move {
                    let error_pool = ErrorPool::new();
                    let mut nested_tasks = Vec::new();
                    #[cfg(feature = "database")]
                    let batch_registry = schema_owned
                        .effective_batchload_relations()
                        .then(crate::orm::BatchLoaderRegistry::new);

                    let mut fields = Vec::new();
                    let mut inner_deferred = Vec::new();
                    if let Err(err) = collect_fields_with_defer(
                        schema_owned.schema(),
                        &doc_owned,
                        &selection_set,
                        &runtime_type_owned,
                        &variables_owned,
                        &mut fields,
                        &mut inner_deferred,
                    ) {
                        error_pool.record(
                            &err,
                            path_owned,
                            Vec::new(),
                            schema_owned.error_handlers(),
                            debug,
                        );
                        return DeferredResolution::with_data_and_errors(
                            None,
                            error_pool.take_all(),
                        );
                    }

                    if !inner_deferred.is_empty() {
                        schedule_deferred_specs(
                            DeferredScheduleParams {
                                schema: &schema_owned,
                                doc: &doc_owned,
                                parent: &parent_owned,
                                runtime_type: &runtime_type_owned,
                                variables: &variables_owned,
                                context: &context_owned,
                                path: &path_owned,
                                specs: inner_deferred,
                                debug,
                            },
                            &mut nested_tasks,
                        );
                    }

                    let mut map = JsonMap::new();
                    let rt_named = NamedType::new_unchecked(&runtime_type_owned);
                    let empty_intro = JsonMap::new();
                    let mut all_ok = true;
                    for field in &fields {
                        if !execute_single_field_into_map(
                            SingleFieldExecParams {
                                schema: &schema_owned,
                                doc: &doc_owned,
                                parent_selection_ty: &rt_named,
                                runtime_type: &runtime_type_owned,
                                field,
                                parent: &parent_owned,
                                variables: &variables_owned,
                                introspection_root_fields: &empty_intro,
                                context: &context_owned,
                                auth_cache: None,
                                path: &path_owned,
                                error_pool: &error_pool,
                                cache_control: None,
                                type_max_age: None,
                                #[cfg(feature = "database")]
                                batch_registry: batch_registry.as_ref(),
                                deferred_tasks: Some(&mut nested_tasks),
                                broadcast_root: None,
                                trace: None,
                                debug,
                            },
                            &mut map,
                        )
                        .await
                        {
                            all_ok = false;
                            break;
                        }
                    }

                    DeferredResolution::with_data_and_errors(
                        all_ok.then_some(JsonValue::Object(map)),
                        error_pool.take_all(),
                    )
                    .with_nested(nested_tasks)
                }));
            }
        }
    }
}

/// Checks and enqueues an `@async` mutation field if present and not already running as `AsyncRoot`.
#[cfg(feature = "async-mutations")]
pub(crate) async fn maybe_dispatch_async_mutation(
    schema: &ExecutableSchema,
    parent_type: &str,
    field: &Field,
    parent: &ResolvedValue,
    args: &ArgumentMap,
    context: &dyn GraphQLContext,
) -> Result<Option<ResolvedValue>> {
    if AsyncRoot::is_async_root(parent) {
        return Ok(None);
    }

    let Some(async_dir) = AsyncDirective::from_field(&field.definition)? else {
        return Ok(None);
    };

    let job = AsyncMutation::from_context(
        parent_type,
        field.name.as_str(),
        args.clone(),
        async_dir.queue_name().map(str::to_owned),
        context,
    )?;
    let _ = schema.async_mutation_queue().dispatch(job).await?;
    Ok(Some(ResolvedValue::Scalar(JsonValue::Bool(true))))
}

/// Executes a queued [`AsyncMutation`] job against `schema` with `AsyncRoot` as `$root`
/// and the restored [`GraphQLContext`].
#[cfg(feature = "async-mutations")]
pub async fn execute_queued_async_mutation(
    schema: &ExecutableSchema,
    job: AsyncMutation,
    root: AsyncRoot,
    context: Arc<dyn GraphQLContext>,
) -> Result<ResolvedValue> {
    let Some(ExtendedType::Object(parent_obj)) =
        schema.schema().types.get(job.parent_type.as_str())
    else {
        return Err(MeridiasBeaconError::Execution(format!(
            "Parent type `{}` for async mutation `{}` not found in schema",
            job.parent_type, job.field_name
        )));
    };

    let Some(field_def) = parent_obj.fields.get(job.field_name.as_str()) else {
        return Err(MeridiasBeaconError::Execution(format!(
            "Field `{}.{}` for async mutation not found in schema",
            job.parent_type, job.field_name
        )));
    };

    let mut exec_field = Field::new(Name::new_unchecked(&job.field_name), field_def.node.clone());
    let return_named = NamedType::new_unchecked(field_def.ty.inner_named_type().as_str());
    exec_field.selection_set = SelectionSet::new(return_named);
    let field_node = Node::new(exec_field);

    let arg_set =
        ArgumentSetFactory::from_field_args_map(schema.schema(), &field_def.node, &job.args);
    let args_map = job.args.clone();
    let parent_value = root.into_resolved();
    let rt_named = NamedType::new_unchecked(&job.parent_type);
    let path = vec![JsonValue::String(job.field_name.clone())];

    let pre_auth = super::auth_cache::enforce_pre_resolution_auth(
        schema,
        &job.parent_type,
        &field_node,
        &parent_value,
        &args_map,
        context.as_ref(),
        None,
    )
    .await?;

    #[cfg(feature = "database")]
    let batch_registry = schema
        .effective_batchload_relations()
        .then(crate::orm::BatchLoaderRegistry::new);

    let empty_vars = JsonMap::new();
    let effective_ctx: Arc<dyn GraphQLContext>;
    let worker_context = if context.request_headers().is_none()
        && let Some(ref auth_user) = pre_auth.auth_user
        && (context.authenticated_user().is_none() || context.user_id().is_none())
    {
        effective_ctx = Arc::new(crate::execution::context::AuthenticatedContextWrapper::new(
            Arc::clone(&context),
            auth_user.clone(),
        ));
        &effective_ctx
    } else {
        &context
    };

    execute_resolved_field_pipeline(FieldPipelineParams {
        schema,
        doc: None,
        parent_selection_ty: &rt_named,
        runtime_type: &job.parent_type,
        field: &field_node,
        parent: &parent_value,
        variables: &empty_vars,
        argument_set: arg_set,
        args: args_map,
        query_auth: pre_auth.query_auth,
        pre_auth_user: pre_auth.auth_user.as_ref(),
        auth_cache: None,
        context: worker_context,
        field_path: &path,
        #[cfg(feature = "database")]
        batch_registry: batch_registry.as_ref(),
        broadcast_root: None,
        debug: false,
    })
    .await
}

/// Broadcasts mutation result payload to all `@broadcast` directives on `field`.
#[cfg(feature = "subscriptions")]
pub(crate) async fn broadcast_mutation_field(
    schema: &ExecutableSchema,
    field: &Field,
    resolved: &ResolvedValue,
) -> Result<()> {
    let directives = BroadcastDirective::from_directives(&field.definition.directives)?;
    if directives.is_empty() {
        return Ok(());
    }

    let root_json = resolved_value_to_broadcast_json(schema, resolved, 0);
    for dir in directives {
        let _ = schema
            .subscription_service()
            .broadcast(&dir.subscription, root_json.clone(), dir.should_queue)
            .await?;
    }
    Ok(())
}

#[cfg(feature = "subscriptions")]
fn resolved_value_to_broadcast_json(
    schema: &ExecutableSchema,
    value: &ResolvedValue,
    depth: usize,
) -> JsonValue {
    if depth > 8 {
        return value.into_scalar_json();
    }
    match value {
        ResolvedValue::Null => JsonValue::Null,
        ResolvedValue::Scalar(v) => v.clone(),
        ResolvedValue::List(items) => JsonValue::Array(
            items
                .iter()
                .map(|item| resolved_value_to_broadcast_json(schema, item, depth + 1))
                .collect(),
        ),
        ResolvedValue::Map(map) => JsonValue::Object(
            map.iter()
                .map(|(k, v)| {
                    (
                        k.clone(),
                        resolved_value_to_broadcast_json(schema, v, depth + 1),
                    )
                })
                .collect(),
        ),
        ResolvedValue::Object(obj) => {
            if let Some(ExtendedType::Object(obj_ty)) = schema.schema().types.get(obj.type_name()) {
                let mut out = JsonMap::new();
                for (sdl_name, field_def) in &obj_ty.fields {
                    if sdl_name.starts_with("__") {
                        continue;
                    }
                    let attr = field_def
                        .directives
                        .get("rename")
                        .and_then(|d| super::schema::directive_string_arg(d, "attribute"))
                        .unwrap_or_else(|| sdl_name.as_str().to_owned());
                    if let Ok(Some(field_val)) = obj.resolve_field(&attr) {
                        out.insert(
                            sdl_name.as_str().to_owned(),
                            resolved_value_to_broadcast_json(schema, &field_val, depth + 1),
                        );
                    }
                }
                if !out.is_empty() {
                    return JsonValue::Object(out);
                }
            }
            value.into_scalar_json()
        }
    }
}

/// Parameters for [`execute_subscription_handshake`].
#[cfg(feature = "subscriptions")]
pub(crate) struct SubscriptionHandshakeParams<'a> {
    pub(crate) schema: &'a ExecutableSchema,
    pub(crate) doc: &'a Valid<ExecutableDocument>,
    pub(crate) operation: &'a Operation,
    pub(crate) query: &'a str,
    pub(crate) operation_name: Option<&'a str>,
    pub(crate) variables: &'a JsonMap<String, JsonValue>,
    pub(crate) context: &'a Arc<dyn GraphQLContext>,
    pub(crate) debug: bool,
}

/// Handles a GraphQL `subscription { ... }` handshake operation.
#[cfg(feature = "subscriptions")]
pub(crate) async fn execute_subscription_handshake(
    params: SubscriptionHandshakeParams<'_>,
) -> SingleResponse {
    let SubscriptionHandshakeParams {
        schema,
        doc,
        operation,
        query,
        operation_name,
        variables,
        context,
        debug,
    } = params;
    let sub_type_name = operation.object_type().as_str();
    let mut fields = Vec::new();
    collect_fields_ignoring_defer(
        schema.schema(),
        doc,
        &operation.selection_set,
        sub_type_name,
        variables,
        &mut fields,
    );

    if fields.is_empty() {
        let pool = ErrorPool::new();
        pool.record(
            &MeridiasBeaconError::Execution(
                "Subscription operation must select at least one subscription field.".to_owned(),
            ),
            Vec::new(),
            Vec::new(),
            schema.error_handlers(),
            debug,
        );
        return SingleResponse::from_errors(pool.take_all());
    }

    let error_pool = ErrorPool::new();
    let mut data_map = JsonMap::new();
    let mut response_extensions = JsonMap::new();

    for field in fields {
        let response_key = field.response_key().as_str().to_owned();
        let field_path = vec![JsonValue::String(response_key.clone())];
        let locations = field_location(doc, field);

        let arg_set = match prepare_field_arguments(
            schema,
            sub_type_name,
            field,
            variables,
            context.as_ref(),
        )
        .await
        {
            Ok(s) => s,
            Err(err) => {
                error_pool.record(&err, field_path, locations, schema.error_handlers(), debug);
                data_map.insert(response_key, JsonValue::Null);
                continue;
            }
        };
        let args = arg_set.to_value_map();

        if let Err(err) = super::auth_cache::enforce_pre_resolution_auth(
            schema,
            sub_type_name,
            field,
            &ResolvedValue::Map(BTreeMap::new()),
            &args,
            context.as_ref(),
            None,
        )
        .await
        {
            error_pool.record(&err, field_path, locations, schema.error_handlers(), debug);
            data_map.insert(response_key, JsonValue::Null);
            continue;
        }

        let sub_name = match field.definition.directives.get("subscription") {
            Some(dir) => match SubscriptionDirective::from_directive(dir) {
                Ok(parsed) => parsed
                    .class
                    .unwrap_or_else(|| field.name.as_str().to_owned()),
                Err(err) => {
                    error_pool.record(&err, field_path, locations, schema.error_handlers(), debug);
                    data_map.insert(response_key, JsonValue::Null);
                    continue;
                }
            },
            None => field.name.as_str().to_owned(),
        };

        let subscriber = match Subscriber::from_context(
            field.name.as_str(),
            "",
            query,
            operation_name.map(str::to_owned),
            (!variables.is_empty()).then(|| variables.clone()),
            context.as_ref(),
            args,
        ) {
            Ok(sub) => sub,
            Err(err) => {
                error_pool.record(&err, field_path, locations, schema.error_handlers(), debug);
                data_map.insert(response_key, JsonValue::Null);
                continue;
            }
        };

        match schema
            .subscription_service()
            .subscribe(&sub_name, subscriber, context.as_ref())
            .await
        {
            Ok((_stored, ext_val)) => {
                data_map.insert(response_key, JsonValue::Null);
                if let JsonValue::Object(ext_obj) = ext_val {
                    for (k, v) in ext_obj {
                        response_extensions.insert(k, v);
                    }
                }
            }
            Err(err) => {
                error_pool.record(&err, field_path, locations, schema.error_handlers(), debug);
                data_map.insert(response_key, JsonValue::Null);
            }
        }
    }

    SingleResponse {
        data: Some(JsonValue::Object(data_map)),
        errors: error_pool.take_all(),
        extensions: response_extensions,
        cache_control_header: None,
    }
}

/// Re-executes a stored [`Subscriber`]'s GraphQL subscription document with `broadcast_root`
/// when `@broadcast` fires, returning the serialized GraphQL JSON payload (`{"data": ...}`).
#[cfg(feature = "subscriptions")]
pub async fn execute_subscription_broadcast(
    schema: &ExecutableSchema,
    subscriber: Subscriber,
    broadcast_root: JsonValue,
) -> Result<JsonValue> {
    let context = subscriber.restore_context()?;
    let request = super::executor::ExecutionRequest {
        query: subscriber.query,
        operation_name: subscriber.operation_name,
        variables: subscriber.variables,
    };
    let response = execute_inner_with_options(
        schema,
        &request,
        context,
        false,
        Some(&broadcast_root),
    )
    .await;
    Ok(response.into_single().into_json())
}
