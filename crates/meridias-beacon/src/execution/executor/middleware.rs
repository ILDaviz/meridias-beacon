//! Field resolution pipeline, throttle/validation checks, middleware chains,
//! namespaced resolver lookup, and `@event` dispatching.

#[cfg(feature = "database")]
use std::collections::BTreeMap;
use std::sync::Arc;

use apollo_compiler::ExecutableDocument;
use apollo_compiler::ast::NamedType;
#[cfg(feature = "subscriptions")]
use apollo_compiler::ast::OperationType;
use apollo_compiler::executable::Field;
use apollo_compiler::schema::ExtendedType;
use apollo_compiler::validation::Valid;
use serde_json::{Map as JsonMap, Value as JsonValue};

use crate::auth::RequestAuthCache;

use crate::directives::contracts::{FieldMiddleware, FieldValue, NextField};
use crate::directives::mock::MockDirective;
use crate::directives::types::{
    ClientDirectiveLocation, EventDirective, MethodDirective, NamespaceDirective,
    NamespacedDirective, extract_client_directives,
};
use crate::error::{MeridiasBeaconError, Result};
#[cfg(feature = "database")]
use crate::orm::{BatchLoaderRegistry, ModelBinding, resolve_bindings};
use crate::validation::{ThrottleContext, ThrottleDirective};

use super::{BoxExecFuture, OrmResolveParams, orm_resolvers};
use crate::execution::arguments::ArgumentSet;
use crate::execution::auth_cache::{
    enforce_can_resolved, invalidate_clear_cache, resolve_auth_directive,
};
use crate::execution::context::GraphQLContext;
use crate::execution::schema::{
    ArgumentMap, ExecutableSchema, FieldResolverFn, QueryAuthContext, ResolveInfo,
    directive_string_arg,
};
use crate::execution::value::{Resolved, ResolvedValue};

pub(in crate::execution) struct FieldPipelineParams<'a> {
    pub(in crate::execution) schema: &'a ExecutableSchema,
    pub(in crate::execution) doc: Option<&'a Valid<ExecutableDocument>>,
    pub(in crate::execution) parent_selection_ty: &'a NamedType,
    pub(in crate::execution) runtime_type: &'a str,
    pub(in crate::execution) field: &'a Field,
    pub(in crate::execution) parent: &'a ResolvedValue,
    pub(in crate::execution) variables: &'a JsonMap<String, JsonValue>,
    pub(in crate::execution) argument_set: ArgumentSet,
    pub(in crate::execution) args: ArgumentMap,
    pub(in crate::execution) query_auth: QueryAuthContext,
    pub(in crate::execution) pre_auth_user: Option<&'a crate::auth::AuthenticatedUser>,
    pub(in crate::execution) auth_cache: Option<&'a RequestAuthCache>,
    pub(in crate::execution) context: &'a Arc<dyn GraphQLContext>,
    pub(in crate::execution) field_path: &'a [JsonValue],
    #[cfg(feature = "database")]
    pub(in crate::execution) batch_registry: Option<&'a BatchLoaderRegistry>,
    pub(in crate::execution) broadcast_root: Option<&'a JsonValue>,
    pub(in crate::execution) debug: bool,
}

struct MiddlewareCallParams<'a> {
    schema: &'a ExecutableSchema,
    doc: Option<&'a Valid<ExecutableDocument>>,
    parent_type: &'a NamedType,
    field: &'a Field,
    parent: &'a ResolvedValue,
    variables: &'a JsonMap<String, JsonValue>,
    argument_set: ArgumentSet,
    args: ArgumentMap,
    query_auth: QueryAuthContext,
    auth_cache: Option<&'a RequestAuthCache>,
    context: &'a Arc<dyn GraphQLContext>,
    path: &'a [JsonValue],
    #[cfg(feature = "database")]
    batch_registry: Option<&'a BatchLoaderRegistry>,
    broadcast_root: Option<&'a JsonValue>,
}

struct MiddlewareChainState<'a> {
    schema: &'a ExecutableSchema,
    doc: Option<&'a Valid<ExecutableDocument>>,
    parent_type: &'a NamedType,
    field: &'a Field,
    info_template: ResolveInfo,
    query_auth: QueryAuthContext,
    auth_cache: Option<&'a RequestAuthCache>,
    #[cfg(feature = "database")]
    batch_registry: Option<&'a BatchLoaderRegistry>,
    broadcast_root: Option<&'a JsonValue>,
}

struct TerminalResolveParams<'a> {
    schema: &'a ExecutableSchema,
    doc: Option<&'a Valid<ExecutableDocument>>,
    parent_type: &'a NamedType,
    field: &'a Field,
    parent: &'a ResolvedValue,
    argument_set: ArgumentSet,
    args: ArgumentMap,
    variables: &'a JsonMap<String, JsonValue>,
    client_directives: Vec<crate::directives::types::ClientDirective>,
    query_auth: QueryAuthContext,
    auth_cache: Option<&'a RequestAuthCache>,
    #[cfg(feature = "database")]
    bound_models: BTreeMap<String, ModelBinding>,
    #[cfg(feature = "database")]
    batch_registry: Option<&'a BatchLoaderRegistry>,
    context: &'a Arc<dyn GraphQLContext>,
    path: &'a [JsonValue],
    broadcast_root: Option<&'a JsonValue>,
}

pub(in crate::execution) async fn execute_resolved_field_pipeline(
    params: FieldPipelineParams<'_>,
) -> Result<ResolvedValue> {
    let FieldPipelineParams {
        schema,
        doc,
        parent_selection_ty,
        runtime_type,
        field,
        parent,
        variables,
        argument_set,
        args,
        query_auth,
        pre_auth_user,
        auth_cache,
        context,
        field_path,
        #[cfg(feature = "database")]
        batch_registry,
        broadcast_root,
        debug,
    } = params;

    let has_field_directives = !field.definition.directives.is_empty();

    if has_field_directives && field.definition.directives.has("async") {
        #[cfg(feature = "async-mutations")]
        if let Some(dispatched) =
            crate::execution::async_subscriptions::maybe_dispatch_async_mutation(
                schema,
                runtime_type,
                field,
                parent,
                &args,
                context.as_ref(),
            )
            .await?
        {
            if field.definition.directives.has("void") {
                return Ok(ResolvedValue::Scalar(JsonValue::String(
                    crate::directives::VOID_ENUM_VALUE.to_owned(),
                )));
            }
            return Ok(dispatched);
        }
        #[cfg(not(feature = "async-mutations"))]
        if !field.definition.directives.has("mock") {
            return Err(MeridiasBeaconError::directive(format!(
                "@async on field `{}` requires the `async-mutations` feature on `meridias-beacon`",
                field.name
            )));
        }
    }

    let need_post_args = has_field_directives
        && (field.definition.directives.has("canResolved")
            || field.definition.directives.has("event")
            || field.definition.directives.has("clearCache"));
    let post_args = if need_post_args {
        Some(args.clone())
    } else {
        None
    };

    let resolved = resolve_field_with_middleware(MiddlewareCallParams {
        schema,
        doc,
        parent_type: parent_selection_ty,
        field,
        parent,
        variables,
        argument_set,
        args,
        query_auth,
        auth_cache,
        context,
        path: field_path,
        #[cfg(feature = "database")]
        batch_registry,
        broadcast_root,
    })
    .await?;

    if has_field_directives {
        if let Some(ref args_ref) = post_args {
            if field.definition.directives.has("canResolved") {
                let resolved_user;
                let auth_user = if let Some(u) = pre_auth_user {
                    Some(u)
                } else {
                    resolved_user = schema
                        .authenticate_for_guards_cached(context.as_ref(), None, auth_cache)
                        .await
                        .ok()
                        .flatten();
                    resolved_user.as_ref()
                };

                enforce_can_resolved(
                    schema,
                    runtime_type,
                    field,
                    &resolved,
                    args_ref,
                    auth_user,
                    context.as_ref(),
                )
                .await?;
            }

            dispatch_field_events(schema, runtime_type, field, &resolved, args_ref).await?;
            invalidate_clear_cache(schema, field, args_ref, &resolved, !debug).await?;
        }

        if field.definition.directives.has("broadcast") {
            #[cfg(feature = "subscriptions")]
            crate::execution::async_subscriptions::broadcast_mutation_field(
                schema, field, &resolved,
            )
            .await?;
            #[cfg(not(feature = "subscriptions"))]
            if !field.definition.directives.has("mock") {
                return Err(MeridiasBeaconError::directive(format!(
                    "@broadcast on field `{}` requires the `subscriptions` feature on `meridias-beacon`",
                    field.name
                )));
            }
        }
    }

    if has_field_directives && field.definition.directives.has("void") {
        return Ok(ResolvedValue::Scalar(JsonValue::String(
            crate::directives::VOID_ENUM_VALUE.to_owned(),
        )));
    }

    Ok(resolved)
}

pub(super) async fn check_throttle_and_validation(
    schema: &ExecutableSchema,
    parent_type: &str,
    field: &Field,
    argument_set: &ArgumentSet,
    args: &ArgumentMap,
    context: &dyn GraphQLContext,
) -> Result<()> {
    if field.definition.directives.is_empty()
        && argument_set.arguments.is_empty()
        && schema.validation_engine().validators().is_empty()
    {
        return Ok(());
    }

    for dir in &field.definition.directives {
        if dir.name == "throttle" {
            let throttle_dir = ThrottleDirective::from_ast(dir)?;
            let throttle_ctx = ThrottleContext::from_graphql_context(
                parent_type,
                field.name.as_str(),
                args,
                context,
            )
            .with_prefix(throttle_dir.prefix.as_deref());
            schema
                .rate_limiters()
                .check_and_hit(&throttle_dir, &throttle_ctx)
                .await?;
        }
    }

    schema
        .validation_engine()
        .validate_field(
            parent_type,
            field.name.as_str(),
            &field.definition.directives,
            argument_set,
            Some(schema.schema()),
        )
        .await
}

async fn resolve_field_with_middleware(params: MiddlewareCallParams<'_>) -> Result<ResolvedValue> {
    let MiddlewareCallParams {
        schema,
        doc,
        parent_type,
        field,
        parent,
        variables,
        argument_set,
        args,
        query_auth,
        auth_cache,
        context,
        path,
        #[cfg(feature = "database")]
        batch_registry,
        broadcast_root,
    } = params;

    #[cfg(feature = "database")]
    let bound_models = if (field.definition.directives.is_empty()
        && argument_set.arguments.is_empty())
        || field.definition.directives.has("mock")
    {
        BTreeMap::new()
    } else {
        resolve_bindings(&field.definition.directives, &argument_set, schema.models()).await?
    };

    #[cfg(not(feature = "database"))]
    if !field.definition.directives.has("mock")
        && (field.definition.directives.has("bind")
            || argument_set
                .arguments
                .values()
                .any(|a| a.directive("bind").is_some()))
    {
        return Err(MeridiasBeaconError::directive(format!(
            "@bind on field `{}` requires the `database` feature on `meridias-beacon`",
            field.name
        )));
    }

    let client_directives = if field.directives.is_empty() {
        Vec::new()
    } else {
        extract_client_directives(&field.directives, ClientDirectiveLocation::Field)
    };

    let mut middlewares: Vec<Arc<dyn FieldMiddleware>> = schema.field_middlewares().to_vec();
    for dir in &field.definition.directives {
        middlewares.extend(
            schema
                .directive_middlewares(dir.name.as_str())
                .iter()
                .cloned(),
        );
    }

    if middlewares.is_empty() {
        resolve_terminal_field(TerminalResolveParams {
            schema,
            doc,
            parent_type,
            field,
            parent,
            argument_set,
            args,
            variables,
            client_directives,
            query_auth,
            auth_cache,
            #[cfg(feature = "database")]
            bound_models,
            #[cfg(feature = "database")]
            batch_registry,
            context,
            path,
            broadcast_root,
        })
        .await
        .resolve()
        .await
    } else {
        let mut field_value = FieldValue::new(
            parent.clone(),
            parent_type.as_str(),
            field.name.as_str(),
            args,
        )
        .with_context(Arc::new(Arc::clone(context)));

        if let Some(first_dir) = field.definition.directives.first() {
            field_value = field_value.with_directive(first_dir.as_ref().clone());
        }

        let info_template = ResolveInfo {
            parent_type: parent_type.to_string(),
            field_name: field.name.to_string(),
            return_type: field.ty().to_string(),
            path: path.to_vec(),
            selection_fields: field
                .selection_set
                .fields()
                .map(|f| f.name.as_str().to_owned())
                .collect(),
            variable_values: variables.clone(),
            argument_set,
            args: field_value.args.clone(),
            client_directives,
            #[cfg(feature = "database")]
            bound_models,
            context: Arc::clone(context),
        };

        run_middleware_chain(
            &middlewares,
            field_value,
            MiddlewareChainState {
                schema,
                doc,
                parent_type,
                field,
                info_template,
                query_auth,
                auth_cache,
                #[cfg(feature = "database")]
                batch_registry,
                broadcast_root,
            },
        )
        .await
    }
}

fn run_middleware_chain<'a>(
    middlewares: &'a [Arc<dyn FieldMiddleware>],
    field_value: FieldValue,
    mut state: MiddlewareChainState<'a>,
) -> BoxExecFuture<'a, Result<ResolvedValue>> {
    Box::pin(async move {
        if let Some((first, rest)) = middlewares.split_first() {
            let next = NextField::new(move |fv| run_middleware_chain(rest, fv, state));
            first.handle_field(field_value, next).await
        } else {
            state.info_template.args = field_value.args.clone();
            resolve_terminal_field(TerminalResolveParams {
                schema: state.schema,
                doc: state.doc,
                parent_type: state.parent_type,
                field: state.field,
                parent: &field_value.root,
                argument_set: state.info_template.argument_set.clone(),
                args: field_value.args,
                variables: &state.info_template.variable_values,
                client_directives: state.info_template.client_directives.clone(),
                query_auth: state.query_auth,
                auth_cache: state.auth_cache,
                #[cfg(feature = "database")]
                bound_models: state.info_template.bound_models,
                #[cfg(feature = "database")]
                batch_registry: state.batch_registry,
                context: &state.info_template.context,
                path: &state.info_template.path,
                broadcast_root: state.broadcast_root,
            })
            .await
            .resolve()
            .await
        }
    })
}

async fn resolve_terminal_field(params: TerminalResolveParams<'_>) -> Resolved {
    let TerminalResolveParams {
        schema,
        doc,
        parent_type,
        field,
        parent,
        argument_set,
        args,
        variables,
        client_directives,
        query_auth,
        auth_cache,
        #[cfg(feature = "database")]
        bound_models,
        #[cfg(feature = "database")]
        batch_registry,
        context,
        path,
        broadcast_root,
    } = params;
    let has_directives = !field.definition.directives.is_empty();

    // 1. `@mock` directive takes precedence when present (testing support)
    if has_directives && let Some(mock_dir) = field.definition.directives.get("mock") {
        let key = MockDirective::extract_key(mock_dir);
        let fv = FieldValue::new(
            parent.clone(),
            parent_type.as_str(),
            field.name.as_str(),
            args,
        )
        .with_directive(mock_dir.as_ref().clone())
        .with_context(Arc::new(Arc::clone(context)));
        return Resolved::sync(schema.mocks().invoke(&key, fv).await);
    }

    // 1b. Subscription broadcast re-execution delegates `Subscription` root fields to
    // the registered `GraphQLSubscription::resolve(...)` implementation.
    #[cfg(feature = "subscriptions")]
    if let Some(root_json) = broadcast_root {
        let sub_root_name = schema
            .schema()
            .root_operation(OperationType::Subscription)
            .map_or("Subscription", apollo_compiler::Name::as_str);
        if parent_type.as_str() == sub_root_name {
            let sub = match schema
                .subscription_service()
                .resolver_provider()
                .resolve_for_field(&field.definition)
            {
                Ok(s) => s,
                Err(err) => return Resolved::sync(Err(err)),
            };
            let info = ResolveInfo {
                parent_type: parent_type.to_string(),
                field_name: field.name.to_string(),
                return_type: field.ty().to_string(),
                path: path.to_vec(),
                selection_fields: field
                    .selection_set
                    .fields()
                    .map(|f| f.name.as_str().to_owned())
                    .collect(),
                variable_values: variables.clone(),
                argument_set,
                args,
                client_directives,
                #[cfg(feature = "database")]
                bound_models,
                context: Arc::clone(context),
            };
            return Resolved::sync(sub.resolve(root_json, &info, context.as_ref()).await);
        }
    }
    #[cfg(not(feature = "subscriptions"))]
    let _ = broadcast_root;

    let make_info = |args_map: ArgumentMap| ResolveInfo {
        parent_type: parent_type.to_string(),
        field_name: field.name.to_string(),
        return_type: field.ty().to_string(),
        path: path.to_vec(),
        selection_fields: field
            .selection_set
            .fields()
            .map(|f| f.name.as_str().to_owned())
            .collect(),
        variable_values: variables.clone(),
        argument_set: argument_set.clone(),
        args: args_map,
        client_directives: client_directives.clone(),
        #[cfg(feature = "database")]
        bound_models: bound_models.clone(),
        context: Arc::clone(context),
    };

    if has_directives {
        // 2. `@method(name: "...")` invokes a method on the parent `GraphQLObject`
        if let Some(method_dir) = field.definition.directives.get("method") {
            let Some(parsed) = MethodDirective::from_directive(method_dir) else {
                return Resolved::sync(Err(MeridiasBeaconError::directive(format!(
                    "@method on `{}.{}` requires a `name` argument",
                    parent_type, field.name
                ))));
            };
            let res = match parent {
                ResolvedValue::Object(obj) => {
                    match obj.call_method(&parsed.method_name, &argument_set, context.as_ref()) {
                        Ok(Some(val)) => Ok(val),
                        Ok(None) => Err(MeridiasBeaconError::Execution(format!(
                            "Method `{}` does not exist on Rust object `{}`",
                            parsed.method_name,
                            obj.type_name()
                        ))),
                        Err(err) => Err(err),
                    }
                }
                _ => Err(MeridiasBeaconError::Execution(format!(
                    "@method(name: \"{}\") on `{}.{}` requires a typed GraphQLObject parent",
                    parsed.method_name, parent_type, field.name
                ))),
            };
            return Resolved::sync(res);
        }

        // 2b. `@auth(guard: "...")` returns the currently authenticated user or null
        if let Some(auth_dir) = field.definition.directives.get("auth") {
            return Resolved::sync(
                resolve_auth_directive(schema, auth_dir, context.as_ref(), auth_cache).await,
            );
        }

        // 3. Explicit `@field(resolver: "...")` directive (with `@namespace` / `@namespaced`)
        if let Some(field_dir) = field.definition.directives.get("field")
            && let Some(resolver_name) = directive_string_arg(field_dir, "resolver")
        {
            let Some(resolver) =
                resolve_namespaced_resolver(schema, parent_type.as_str(), field, &resolver_name)
            else {
                return Resolved::sync(Err(MeridiasBeaconError::directive(format!(
                    "Resolver `{resolver_name}` referenced by @field on `{}.{}` is not registered",
                    parent_type, field.name
                ))));
            };
            let info = make_info(args);
            return Resolved::sync(resolver(parent.clone(), info).await);
        }
    }

    // 4. ORM query, pagination, mutation, and relation directives
    #[cfg(not(feature = "search"))]
    if (has_directives || !argument_set.arguments.is_empty())
        && let Err(err) = crate::execution::ecosystem::check_search_disabled(field, &argument_set)
    {
        return Resolved::sync(Err(err));
    }

    if has_directives {
        if let Some(all_dir) = field.definition.directives.get("all") {
            return Resolved::sync(
                orm_resolvers::resolve_all_directive(
                    schema,
                    doc,
                    parent_type.as_str(),
                    field,
                    all_dir,
                    &argument_set,
                    variables,
                    &query_auth,
                    context.as_ref(),
                )
                .await,
            );
        }
        if let Some(find_dir) = field.definition.directives.get("find") {
            return Resolved::sync(
                orm_resolvers::resolve_find_directive(
                    schema,
                    doc,
                    parent_type.as_str(),
                    field,
                    find_dir,
                    &argument_set,
                    variables,
                    &query_auth,
                )
                .await,
            );
        }
        if let Some(first_dir) = field.definition.directives.get("first") {
            return Resolved::sync(
                orm_resolvers::resolve_first_directive(
                    schema,
                    doc,
                    parent_type.as_str(),
                    field,
                    first_dir,
                    &argument_set,
                    variables,
                    &query_auth,
                )
                .await,
            );
        }
        if let Some(count_dir) = field.definition.directives.get("count") {
            return Resolved::sync(
                orm_resolvers::resolve_count_directive(
                    count_dir,
                    OrmResolveParams {
                        schema,
                        doc,
                        parent_type: parent_type.as_str(),
                        field,
                        parent,
                        argument_set: &argument_set,
                        args: &args,
                        variables,
                        query_auth: &query_auth,
                        #[cfg(feature = "database")]
                        batch_registry,
                    },
                )
                .await,
            );
        }
        if let Some(agg_dir) = field.definition.directives.get("aggregate") {
            return Resolved::sync(
                orm_resolvers::resolve_aggregate_directive(
                    agg_dir,
                    OrmResolveParams {
                        schema,
                        doc,
                        parent_type: parent_type.as_str(),
                        field,
                        parent,
                        argument_set: &argument_set,
                        args: &args,
                        variables,
                        query_auth: &query_auth,
                        #[cfg(feature = "database")]
                        batch_registry,
                    },
                )
                .await,
            );
        }
        if let Some(paginate_dir) = field.definition.directives.get("paginate") {
            return Resolved::sync(
                orm_resolvers::resolve_paginate_directive(
                    schema,
                    doc,
                    field,
                    paginate_dir,
                    &argument_set,
                    &args,
                    variables,
                    Some(&query_auth),
                    context.as_ref(),
                )
                .await,
            );
        }

        match orm_resolvers::try_resolve_mutation_directive(schema, field, &argument_set, &args)
            .await
        {
            Ok(Some(val)) => return Resolved::sync(Ok(val)),
            Ok(None) => {}
            Err(err) => return Resolved::sync(Err(err)),
        }

        match orm_resolvers::try_resolve_relation_directive(OrmResolveParams {
            schema,
            doc,
            parent_type: parent_type.as_str(),
            field,
            parent,
            argument_set: &argument_set,
            args: &args,
            variables,
            query_auth: &query_auth,
            #[cfg(feature = "database")]
            batch_registry,
        })
        .await
        {
            Ok(Some(val)) => return Resolved::sync(Ok(val)),
            Ok(None) => {}
            Err(err) => return Resolved::sync(Err(err)),
        }
    }

    // 5. Registered custom resolver by namespace, coordinate (`Type.field`), or field name
    if let Some(resolver) =
        resolve_namespaced_resolver(schema, parent_type.as_str(), field, field.name.as_str())
    {
        let info = make_info(args);
        return Resolved::sync(resolver(parent.clone(), info).await);
    }

    // 5b. Ecosystem automatic resolvers: Federation `_service` / `_entities`, Relay `Query.node`, and standalone `@search`
    if matches!(field.name.as_str(), "_service" | "_entities") {
        match crate::execution::ecosystem::try_resolve_federation_field(
            schema,
            parent_type.as_str(),
            field,
            &args,
            context,
        )
        .await
        {
            Ok(Some(val)) => return Resolved::sync(Ok(val)),
            Ok(None) => {}
            Err(err) => return Resolved::sync(Err(err)),
        }
    }

    if field.name.as_str() == "node" {
        match crate::execution::ecosystem::try_resolve_node_field(
            schema,
            parent_type.as_str(),
            field,
            &args,
            context,
        )
        .await
        {
            Ok(Some(val)) => return Resolved::sync(Ok(val)),
            Ok(None) => {}
            Err(err) => return Resolved::sync(Err(err)),
        }
    }

    #[cfg(feature = "search")]
    if !argument_set.arguments.is_empty() {
        let search_model = crate::execution::ecosystem::infer_search_model_name(schema, field);
        match crate::execution::ecosystem::try_resolve_search_list(
            schema,
            &search_model,
            field,
            &argument_set,
            context.as_ref(),
        )
        .await
        {
            Ok(Some(val)) => return Resolved::sync(Ok(val)),
            Ok(None) => {}
            Err(err) => return Resolved::sync(Err(err)),
        }
    }

    // 6. Default property resolution on parent with strict exact name matching
    //    (unless overridden explicitly with `@rename(attribute: "...")`).
    let renamed = if has_directives {
        field
            .definition
            .directives
            .get("rename")
            .and_then(|dir| directive_string_arg(dir, "attribute"))
    } else {
        None
    };
    let rust_attr = renamed.as_deref().unwrap_or(field.name.as_str());

    let res = match parent {
        ResolvedValue::Object(obj) => match obj.resolve_field(rust_attr) {
            Ok(Some(val)) => Ok(val),
            Ok(None) => Err(MeridiasBeaconError::Execution(format!(
                "Field `{rust_attr}` does not exist on Rust object `{}` (exact match required; use @rename to map differing names)",
                obj.type_name()
            ))),
            Err(err) => Err(err),
        },
        ResolvedValue::Map(map) => Ok(map.get(rust_attr).cloned().unwrap_or(ResolvedValue::Null)),
        _ => Ok(ResolvedValue::Null),
    };
    Resolved::sync(res)
}

fn resolve_namespaced_resolver<'a>(
    schema: &'a ExecutableSchema,
    parent_type: &str,
    field: &Field,
    base_name: &str,
) -> Option<&'a FieldResolverFn> {
    if field.definition.directives.is_empty() && !schema.fast_flags().has_object_namespace_directives
    {
        return schema.find_resolver(parent_type, base_name);
    }

    let obj_directives = match schema.schema().types.get(parent_type) {
        Some(ExtendedType::Object(obj)) => Some(&obj.directives),
        _ => None,
    };

    // Field-level `@namespace` takes precedence over object-level `@namespace`.
    let ns_dir = field
        .definition
        .directives
        .get("namespace")
        .map(|d| NamespaceDirective::from_directive(d))
        .or_else(|| {
            obj_directives
                .and_then(|dirs| dirs.get("namespace"))
                .map(|d| NamespaceDirective::from_directive(&d.node))
        });

    if let Some(ns) = ns_dir {
        let qualified = ns.qualify_field_resolver(base_name);
        if let Some(found) = schema.find_resolver(parent_type, &qualified) {
            return Some(found);
        }
    }

    let is_namespaced = field.definition.directives.has("namespaced")
        || obj_directives.is_some_and(|dirs| dirs.has("namespaced"));

    if is_namespaced {
        let namespaces = schema.effective_namespaces();
        let candidates: &[String] = match parent_type {
            "Mutation" => &namespaces.mutations,
            _ => &namespaces.queries,
        };
        for prefix in candidates {
            let qualified = NamespacedDirective::qualify(prefix, base_name);
            if let Some(found) = schema.find_resolver(parent_type, &qualified) {
                return Some(found);
            }
        }
    }

    schema.find_resolver(parent_type, base_name)
}

async fn dispatch_field_events(
    schema: &ExecutableSchema,
    parent_type: &str,
    field: &Field,
    resolved: &ResolvedValue,
    args: &ArgumentMap,
) -> Result<()> {
    for dir in field.definition.directives.get_all("event") {
        let Some(event_dir) = EventDirective::from_directive(dir) else {
            return Err(MeridiasBeaconError::directive(format!(
                "@event on `{}.{}` requires a `dispatch` argument",
                parent_type, field.name
            )));
        };

        let Some(dispatcher) = schema.event_dispatchers().get(&event_dir.dispatch) else {
            return Err(MeridiasBeaconError::directive(format!(
                "Event dispatcher `{}` referenced by @event on `{}.{}` is not registered",
                event_dir.dispatch, parent_type, field.name
            )));
        };

        let args_json =
            JsonValue::Object(args.iter().map(|(k, v)| (k.clone(), v.clone())).collect());
        dispatcher(resolved.clone(), args_json).await?;
    }
    Ok(())
}
