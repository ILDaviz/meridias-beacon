//! Fase 9 execution integration for `@guard`, `@auth`, `@whereAuth`, `@can*`,
//! `@cache` / `@cacheKey` / `@clearCache`, and `@cacheControl`.

use std::any::Any;
use std::collections::{BTreeMap, BTreeSet, HashSet};

use apollo_compiler::ExecutableDocument;
use apollo_compiler::executable::{Field, Selection, SelectionSet};
use apollo_compiler::schema::ExtendedType;
use apollo_compiler::validation::Valid;
use serde_json::{Map as JsonMap, Value as JsonValue};

use crate::auth::{
    AuthDirective, AuthenticatedUser, CanDirective, CanFindDirective, CanModelDirective,
    CanQueryDirective, CanResolvedDirective, CanRootDirective, GuardDirective, PolicyContext,
    RequestAuthCache, WhereAuthDirective, build_policy_args,
};
use crate::cache::{
    CacheDirective, CacheKeyAndTagsGenerator, CacheKeyParams, ClearCacheDirective,
    extract_parent_cache_key,
};
use crate::cache_control::{CacheControl, CacheControlDirective};
use crate::error::{MeridiasBeaconError, Result};

use super::arguments::ast_value_to_json;
use super::context::GraphQLContext;
use super::executor::{collect_fields, should_include};
use super::schema::{ArgumentMap, ExecutableSchema, QueryAuthContext, directive_string_arg};
use super::value::ResolvedValue;

#[cfg(feature = "database")]
use crate::orm::{ModelFilter, QuerySpec, normalize_auth_user_id};

/// State resolved by pre-field `@guard` / `@whereAuth` / `@can*` checks.
#[derive(Debug, Clone, Default)]
pub(crate) struct PreResolutionAuth {
    pub(crate) auth_user: Option<AuthenticatedUser>,
    pub(crate) query_auth: QueryAuthContext,
}

/// Applies `@cacheControl` directives from an abstract type (interface/union) and its
/// concrete resolved `runtime_type` to the per-request `cache_control` collector.
pub(crate) fn apply_type_cache_control(
    schema: &ExecutableSchema,
    abstract_type: &str,
    runtime_type: &str,
    cache_control: Option<&CacheControl>,
    parent_max_age: Option<u64>,
) -> Option<u64> {
    let mut effective = parent_max_age;
    let Some(cc) = cache_control else {
        return effective;
    };
    if !schema.fast_flags().has_cache_control_directives {
        return effective;
    }

    if abstract_type != runtime_type
        && let Some(abs_ty) = schema.schema().types.get(abstract_type)
        && let Ok(Some(dir)) = CacheControlDirective::from_extended_type(abs_ty)
    {
        effective = cc.apply_directive(&dir, effective);
    }

    if let Some(rt_ty) = schema.schema().types.get(runtime_type)
        && let Ok(Some(dir)) = CacheControlDirective::from_extended_type(rt_ty)
    {
        effective = cc.apply_directive(&dir, effective);
    }

    effective
}

/// Applies `@cacheControl` from `field.definition` and narrows `CacheControl` scope to
/// `PRIVATE` whenever `@guard`, `@auth`, `@whereAuth`, or `@cache(private: true)` is active.
pub(crate) fn apply_field_cache_control(
    schema: &ExecutableSchema,
    runtime_type: &str,
    field: &Field,
    cache_control: Option<&CacheControl>,
    parent_max_age: Option<u64>,
) -> Result<Option<u64>> {
    let Some(cc) = cache_control else {
        return Ok(parent_max_age);
    };

    let flags = schema.fast_flags();
    let field_max_age = if flags.has_cache_control_directives {
        match CacheControlDirective::from_field(&field.definition)? {
            Some(dir) => cc.apply_directive(&dir, parent_max_age),
            None => parent_max_age,
        }
    } else {
        parent_max_age
    };

    let object_has_guard = flags.has_object_guard_directives
        && match schema.schema().types.get(runtime_type) {
            Some(ExtendedType::Object(obj)) => obj.directives.has("guard"),
            _ => false,
        };
    let field_has_auth_or_guard = !field.definition.directives.is_empty()
        && (field.definition.directives.has("guard")
            || field.definition.directives.has("auth")
            || field.definition.directives.has("whereAuth"));
    let cache_is_private = !field.definition.directives.is_empty()
        && CacheDirective::from_field(&field.definition)?.is_some_and(|dir| dir.private);

    if object_has_guard || field_has_auth_or_guard || cache_is_private {
        cc.set_private();
    }

    Ok(field_max_age)
}

/// Recursively applies `@cacheControl` directives across a `@cache`-hit JSON tree so the
/// HTTP `Cache-Control` header matches cache-miss execution.
pub(crate) fn apply_cache_control_for_cached_selection(
    schema: &ExecutableSchema,
    doc: &Valid<ExecutableDocument>,
    selection_set: &SelectionSet,
    cached_json: &JsonValue,
    variables: &JsonMap<String, JsonValue>,
    cache_control: Option<&CacheControl>,
    parent_max_age: Option<u64>,
) {
    let Some(cc) = cache_control else {
        return;
    };

    match cached_json {
        JsonValue::Null => {}
        JsonValue::Array(items) => {
            for item in items {
                apply_cache_control_for_cached_selection(
                    schema,
                    doc,
                    selection_set,
                    item,
                    variables,
                    cache_control,
                    parent_max_age,
                );
            }
        }
        JsonValue::Object(map) => {
            let runtime_type = map
                .get("__typename")
                .and_then(JsonValue::as_str)
                .map_or_else(|| selection_set.ty.as_str().to_owned(), str::to_owned);
            let type_max_age = apply_type_cache_control(
                schema,
                selection_set.ty.as_str(),
                &runtime_type,
                Some(cc),
                parent_max_age,
            );
            let mut fields = Vec::new();
            collect_fields(
                schema.schema(),
                doc,
                selection_set,
                &runtime_type,
                variables,
                &mut fields,
            );
            for child in fields {
                if child.name == "__typename" {
                    continue;
                }
                let child_max_age = apply_field_cache_control(
                    schema,
                    &runtime_type,
                    child,
                    Some(cc),
                    type_max_age,
                )
                .unwrap_or(type_max_age);
                if !child.selection_set.selections.is_empty()
                    && let Some(child_val) = map.get(child.response_key().as_str())
                {
                    apply_cache_control_for_cached_selection(
                        schema,
                        doc,
                        &child.selection_set,
                        child_val,
                        variables,
                        cache_control,
                        child_max_age,
                    );
                }
            }
        }
        _ => {}
    }
}

/// Runs `@guard`, `@whereAuth`, and pre-resolution `@can*` checks (`@canModel`, `@canRoot`,
/// `@canFind`, `@canQuery`, `@can`) before resolving a field or checking `@cache`.
pub(crate) async fn enforce_pre_resolution_auth(
    schema: &ExecutableSchema,
    parent_type: &str,
    field: &Field,
    parent: &ResolvedValue,
    args: &ArgumentMap,
    context: &dyn GraphQLContext,
    auth_cache: Option<&RequestAuthCache>,
) -> Result<PreResolutionAuth> {
    let mut state = PreResolutionAuth::default();
    let has_field_dirs = !field.definition.directives.is_empty();
    let check_obj_guard = schema.fast_flags().has_object_guard_directives;
    if !has_field_dirs && !check_obj_guard {
        return Ok(state);
    }

    // 1. `@guard`: field-level overrides object-level `@guard` on `parent_type`.
    let effective_guard = if let Some(field_guard) = field.definition.directives.get("guard") {
        Some(GuardDirective::from_directive(field_guard)?)
    } else if check_obj_guard
        && let Some(ExtendedType::Object(obj)) = schema.schema().types.get(parent_type)
        && let Some(obj_guard) = obj.directives.get("guard")
    {
        Some(GuardDirective::from_directive(&obj_guard.node)?)
    } else {
        None
    };

    if let Some(guard_dir) = effective_guard {
        let requested = (!guard_dir.with.is_empty()).then_some(guard_dir.with.as_slice());
        let user = schema
            .authenticate_for_guards_cached(context, requested, auth_cache)
            .await?
            .ok_or_else(|| MeridiasBeaconError::authentication("Unauthenticated."))?;
        state.auth_user = Some(user);
    }

    if !has_field_dirs {
        return Ok(state);
    }

    // 2. Lazily resolve authenticated user for `@auth`, `@whereAuth`, `@can*`, or `@cache(private: true)`.
    let auth_guard_override = field
        .definition
        .directives
        .get("auth")
        .map(|d| AuthDirective::from_directive(d))
        .transpose()?
        .and_then(|d| d.guard);
    let needs_optional_user = state.auth_user.is_none()
        && (field.definition.directives.has("auth")
            || field.definition.directives.has("whereAuth")
            || field.definition.directives.has("can")
            || field.definition.directives.has("canModel")
            || field.definition.directives.has("canRoot")
            || field.definition.directives.has("canFind")
            || field.definition.directives.has("canQuery")
            || field.definition.directives.has("canResolved")
            || CacheDirective::from_field(&field.definition)?.is_some_and(|d| d.private));

    if needs_optional_user {
        let requested = auth_guard_override.as_ref().map(std::slice::from_ref);
        state.auth_user = schema
            .authenticate_for_guards_cached(context, requested, auth_cache)
            .await?;
    }

    // 3. `@whereAuth`: requires an authenticated user and records `QueryAuthContext`.
    if let Some(where_auth_node) = field.definition.directives.get("whereAuth") {
        #[cfg(not(feature = "database"))]
        if !field.definition.directives.has("mock") {
            return Err(MeridiasBeaconError::directive(format!(
                "@whereAuth on field `{}` requires the `database` feature on `meridias-beacon`",
                field.name
            )));
        }

        let parsed = WhereAuthDirective::from_directive(where_auth_node)?;
        let authed = if let Some(explicit_guard) = &parsed.guard {
            schema
                .authenticate_for_guards_cached(
                    context,
                    Some(std::slice::from_ref(explicit_guard)),
                    auth_cache,
                )
                .await?
        } else {
            state.auth_user.clone()
        };
        let user = authed.ok_or_else(|| MeridiasBeaconError::authentication("Unauthenticated."))?;
        state.query_auth.where_auth_user_id = Some(user.id.clone());
        state.query_auth.where_auth_directive = Some(parsed);
        if state.auth_user.is_none() {
            state.auth_user = Some(user);
        }
    }

    // 4. Pre-resolution `@can*` directives in declaration order.
    for dir in &field.definition.directives {
        match dir.name.as_str() {
            "canModel" => {
                let parsed = CanModelDirective::from_directive(dir)?;
                let target_model =
                    infer_policy_model_name(schema, parent_type, field, parsed.model.as_deref());
                let policy_args =
                    build_policy_args(parsed.inject_args, parsed.args.as_ref(), args);
                let pctx = PolicyContext::new(state.auth_user.as_ref(), &policy_args)
                    .with_graphql_ctx(context);
                schema
                    .policies()
                    .authorize_model(target_model.as_deref(), &parsed.ability, &pctx)
                    .await?;
            }
            "canRoot" => {
                let parsed = CanRootDirective::from_directive(dir)?;
                let target_model =
                    infer_parent_policy_model(schema, parent_type, parent, parsed.model.as_deref());
                let policy_args =
                    build_policy_args(parsed.inject_args, parsed.args.as_ref(), args);
                let pctx = PolicyContext::new(state.auth_user.as_ref(), &policy_args)
                    .with_graphql_ctx(context);
                let instance = resolved_to_any(parent);
                schema
                    .policies()
                    .authorize_instance(target_model.as_deref(), &parsed.ability, instance, &pctx)
                    .await?;
            }
            "canFind" => {
                let parsed = CanFindDirective::from_directive(dir)?;
                authorize_find(AuthorizeFindParams {
                    schema,
                    parent_type,
                    field,
                    ability: &parsed.ability,
                    explicit_model: parsed.model.as_deref(),
                    find_arg: parsed.find.as_deref(),
                    inject_args: parsed.inject_args,
                    static_args: parsed.args.as_ref(),
                    args,
                    auth_user: state.auth_user.as_ref(),
                    context,
                })
                .await?;
            }
            "canQuery" => {
                let parsed = CanQueryDirective::from_directive(dir)?;
                let target_model =
                    infer_policy_model_name(schema, parent_type, field, parsed.model.as_deref());
                let policy_args =
                    build_policy_args(parsed.inject_args, parsed.args.as_ref(), args);
                let pctx = PolicyContext::new(state.auth_user.as_ref(), &policy_args)
                    .with_graphql_ctx(context);
                if let Some(cond) = schema
                    .policies()
                    .authorize_query(target_model.as_deref(), &parsed.ability, &pctx)
                    .await?
                {
                    state.query_auth.can_query_conditions.push(cond);
                }
            }
            "can" => {
                let parsed = CanDirective::from_directive(dir)?;
                let policy_args =
                    build_policy_args(parsed.inject_args, parsed.args.as_ref(), args);
                let pctx = PolicyContext::new(state.auth_user.as_ref(), &policy_args)
                    .with_graphql_ctx(context);

                if parsed.query {
                    let target_model =
                        infer_policy_model_name(schema, parent_type, field, parsed.model.as_deref());
                    if let Some(cond) = schema
                        .policies()
                        .authorize_query(target_model.as_deref(), &parsed.ability, &pctx)
                        .await?
                    {
                        state.query_auth.can_query_conditions.push(cond);
                    }
                } else if parsed.find.is_some() {
                    authorize_find(AuthorizeFindParams {
                        schema,
                        parent_type,
                        field,
                        ability: &parsed.ability,
                        explicit_model: parsed.model.as_deref(),
                        find_arg: parsed.find.as_deref(),
                        inject_args: parsed.inject_args,
                        static_args: parsed.args.as_ref(),
                        args,
                        auth_user: state.auth_user.as_ref(),
                        context,
                    })
                    .await?;
                } else if let ResolvedValue::Object(obj) = parent
                    && !matches!(parent_type, "Query" | "Mutation" | "Subscription")
                    && should_authorize_parent_instance(
                        schema,
                        parent_type,
                        obj.as_ref(),
                        parsed.model.as_deref(),
                    )
                {
                    let target_model = infer_parent_policy_model(
                        schema,
                        parent_type,
                        parent,
                        parsed.model.as_deref(),
                    );
                    schema
                        .policies()
                        .authorize_instance(
                            target_model.as_deref(),
                            &parsed.ability,
                            obj.as_ref() as &(dyn Any + Send + Sync),
                            &pctx,
                        )
                        .await?;
                } else {
                    let target_model =
                        infer_policy_model_name(schema, parent_type, field, parsed.model.as_deref());
                    schema
                        .policies()
                        .authorize_model(target_model.as_deref(), &parsed.ability, &pctx)
                        .await?;
                }
            }
            _ => {}
        }
    }

    Ok(state)
}

/// Resolves `@auth(guard: "...")` to `ResolvedValue` (`Null` when unauthenticated).
pub(crate) async fn resolve_auth_directive(
    schema: &ExecutableSchema,
    auth_dir: &apollo_compiler::ast::Directive,
    context: &dyn GraphQLContext,
    auth_cache: Option<&RequestAuthCache>,
) -> Result<ResolvedValue> {
    let parsed = AuthDirective::from_directive(auth_dir)?;
    let requested = parsed.guard.as_ref().map(std::slice::from_ref);
    let user_opt = schema
        .authenticate_for_guards_cached(context, requested, auth_cache)
        .await?;
    Ok(user_opt.map_or(ResolvedValue::Null, |u| u.to_resolved_value()))
}

/// Runs post-resolution `@canResolved` directives against resolved `ResolvedValue` items.
pub(crate) async fn enforce_can_resolved(
    schema: &ExecutableSchema,
    parent_type: &str,
    field: &Field,
    resolved: &ResolvedValue,
    args: &ArgumentMap,
    auth_user: Option<&AuthenticatedUser>,
    context: &dyn GraphQLContext,
) -> Result<()> {
    for dir in &field.definition.directives {
        if dir.name != "canResolved" {
            continue;
        }
        let parsed = CanResolvedDirective::from_directive(dir)?;
        let policy_args = build_policy_args(parsed.inject_args, parsed.args.as_ref(), args);
        let pctx = PolicyContext::new(auth_user, &policy_args).with_graphql_ctx(context);
        authorize_resolved_value(
            schema,
            parent_type,
            field,
            &parsed.ability,
            parsed.model.as_deref(),
            resolved,
            &pctx,
        )
        .await?;
    }
    Ok(())
}

fn authorize_resolved_value<'a>(
    schema: &'a ExecutableSchema,
    parent_type: &'a str,
    field: &'a Field,
    ability: &'a str,
    explicit_model: Option<&'a str>,
    value: &'a ResolvedValue,
    pctx: &'a PolicyContext<'a>,
) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<()>> + Send + 'a>> {
    Box::pin(async move {
        match value {
            ResolvedValue::Null => Ok(()),
            ResolvedValue::List(items) => {
                for item in items {
                    authorize_resolved_value(
                        schema,
                        parent_type,
                        field,
                        ability,
                        explicit_model,
                        item,
                        pctx,
                    )
                    .await?;
                }
                Ok(())
            }
            ResolvedValue::Object(obj) => {
                let target_model = explicit_model
                    .map(str::to_owned)
                    .or_else(|| {
                        if schema.policies().resolve_policy(obj.type_name()).is_some() {
                            Some(obj.type_name().to_owned())
                        } else {
                            infer_policy_model_name(schema, parent_type, field, None)
                        }
                    });
                schema
                    .policies()
                    .authorize_instance(
                        target_model.as_deref(),
                        ability,
                        obj.as_ref() as &(dyn Any + Send + Sync),
                        pctx,
                    )
                    .await
            }
            other => {
                let target_model =
                    infer_policy_model_name(schema, parent_type, field, explicit_model);
                schema
                    .policies()
                    .authorize_instance(
                        target_model.as_deref(),
                        ability,
                        other as &(dyn Any + Send + Sync),
                        pctx,
                    )
                    .await
            }
        }
    })
}

/// Invalidates any repeatable `@clearCache` directives after successful field resolution.
pub(crate) async fn invalidate_clear_cache(
    schema: &ExecutableSchema,
    field: &Field,
    args: &ArgumentMap,
    resolved: &ResolvedValue,
    strict_context: bool,
) -> Result<()> {
    let directives = ClearCacheDirective::from_field(&field.definition)?;
    for dir in directives {
        let _ = dir
            .invalidate_with_strict(
                schema.query_cache(),
                schema.cache_key_generator().as_ref(),
                args,
                resolved,
                strict_context,
            )
            .await?;
    }
    Ok(())
}

/// Precomputed `@cache` descriptor and deterministic key for a field execution.
pub(crate) struct PreparedFieldCache {
    pub(crate) directive: CacheDirective,
    pub(crate) key: String,
    pub(crate) parent_cache_key: Option<String>,
}

/// Parameters for [`prepare_field_cache`].
pub(crate) struct PrepareFieldCacheParams<'a> {
    pub(crate) schema: &'a ExecutableSchema,
    pub(crate) doc: &'a Valid<ExecutableDocument>,
    pub(crate) runtime_type: &'a str,
    pub(crate) field: &'a Field,
    pub(crate) parent: &'a ResolvedValue,
    pub(crate) args: &'a ArgumentMap,
    pub(crate) variables: &'a JsonMap<String, JsonValue>,
    pub(crate) auth_user: Option<&'a AuthenticatedUser>,
    pub(crate) context: &'a dyn GraphQLContext,
}

/// Parses `@cache` on `field` (if present) and computes the cache lookup key.
pub(crate) fn prepare_field_cache(
    params: PrepareFieldCacheParams<'_>,
) -> Result<Option<PreparedFieldCache>> {
    let PrepareFieldCacheParams {
        schema,
        doc,
        runtime_type,
        field,
        parent,
        args,
        variables,
        auth_user,
        context,
    } = params;
    let Some(directive) = CacheDirective::from_field(&field.definition)? else {
        return Ok(None);
    };

    let parent_cache_key = extract_parent_cache_key(schema.schema(), runtime_type, parent);
    let sel_paths = collect_selection_paths(doc, &field.selection_set, variables);
    let sel_fp = (!sel_paths.is_empty())
        .then(|| CacheKeyAndTagsGenerator::selection_fingerprint(&sel_paths));
    let user_id = auth_user
        .as_ref()
        .map(|u| u.id.as_str())
        .or_else(|| context.user_id());

    let key = schema.cache_key_generator().key(&CacheKeyParams {
        user_id,
        is_private: directive.private,
        parent_type: runtime_type,
        parent_id: parent_cache_key.as_deref(),
        field_name: field.name.as_str(),
        args,
        selection_fingerprint: sel_fp.as_deref(),
    });

    Ok(Some(PreparedFieldCache {
        directive,
        key,
        parent_cache_key,
    }))
}

/// Persists a successfully resolved & completed JSON field value in `QueryCache` with all tags.
pub(crate) async fn store_cached_field(
    schema: &ExecutableSchema,
    runtime_type: &str,
    field: &Field,
    prepared: &PreparedFieldCache,
    resolved: &ResolvedValue,
    completed_json: &JsonValue,
    strict_context: bool,
) -> Result<()> {
    let key_gen = schema.cache_key_generator();
    let mut tags = key_gen.tags(
        runtime_type,
        prepared.parent_cache_key.as_deref(),
        field.name.as_str(),
    );
    tags.extend(prepared.directive.tags.iter().cloned());

    let return_ty_name = unwrap_field_return_type_name(schema, field);
    if return_ty_name != runtime_type
        && matches!(
            schema.schema().types.get(return_ty_name),
            Some(ExtendedType::Object(_) | ExtendedType::Interface(_))
        )
    {
        tags.push(key_gen.parent_tag(return_ty_name, None));
        if !field.ty().is_list()
            && let Some(resolved_id) =
                extract_parent_cache_key(schema.schema(), return_ty_name, resolved)
        {
            tags.push(key_gen.parent_tag(return_ty_name, Some(&resolved_id)));
        }
    }

    schema
        .query_cache()
        .put_with_strict(
            &prepared.key,
            completed_json,
            &tags,
            prepared.directive.ttl(),
            strict_context,
        )
        .await
}

struct AuthorizeFindParams<'a> {
    schema: &'a ExecutableSchema,
    parent_type: &'a str,
    field: &'a Field,
    ability: &'a str,
    explicit_model: Option<&'a str>,
    find_arg: Option<&'a str>,
    inject_args: bool,
    static_args: Option<&'a JsonValue>,
    args: &'a ArgumentMap,
    auth_user: Option<&'a AuthenticatedUser>,
    context: &'a dyn GraphQLContext,
}

async fn authorize_find(params: AuthorizeFindParams<'_>) -> Result<()> {
    let AuthorizeFindParams {
        schema,
        parent_type,
        field,
        ability,
        explicit_model,
        find_arg,
        inject_args,
        static_args,
        args,
        auth_user,
        context,
    } = params;
    #[cfg(not(feature = "database"))]
    {
        let _ = (
            schema,
            parent_type,
            ability,
            explicit_model,
            find_arg,
            inject_args,
            static_args,
            args,
            auth_user,
            context,
        );
        if field.definition.directives.has("mock") {
            return Ok(());
        }
        Err(MeridiasBeaconError::directive(format!(
            "@canFind on field `{}` requires the `database` feature on `meridias-beacon`",
            field.name
        )))
    }

    #[cfg(feature = "database")]
    {
        let model_name = infer_policy_model_name(schema, parent_type, field, explicit_model)
            .ok_or_else(|| {
                MeridiasBeaconError::definition(format!(
                    "Unable to determine model name for @canFind on `{parent_type}.{}`",
                    field.name
                ))
            })?;

        let find_key = find_arg.unwrap_or("id");
        let raw_id = lookup_json_path(args, find_key)
            .filter(|v| !v.is_null())
            .ok_or_else(|| {
                MeridiasBeaconError::authorization(format!(
                    "Unable to authorize `{ability}`: argument `{find_key}` is missing."
                ))
            })?;

        let coerced_id = match raw_id {
            JsonValue::String(s) => normalize_auth_user_id(s),
            other => other.clone(),
        };

        let model = schema.models().get(&model_name).ok_or_else(|| {
            MeridiasBeaconError::definition(format!(
                "Model `{model_name}` referenced by @canFind on `{parent_type}.{}` is not registered",
                field.name
            ))
        })?;

        let spec = QuerySpec::new().with_filter(ModelFilter::WhereKey { value: coerced_id });
        let found = model
            .fetch_find(&spec, false)
            .await?
            .ok_or_else(|| {
                MeridiasBeaconError::authorization(format!(
                    "You are not authorized to perform `{ability}`."
                ))
            })?;

        let policy_args = build_policy_args(inject_args, static_args, args);
        let pctx = PolicyContext::new(auth_user, &policy_args).with_graphql_ctx(context);
        schema
            .policies()
            .authorize_instance(
                Some(&model_name),
                ability,
                found.as_ref() as &(dyn Any + Send + Sync),
                &pctx,
            )
            .await
    }
}

fn should_authorize_parent_instance(
    schema: &ExecutableSchema,
    parent_type: &str,
    obj: &dyn super::value::GraphQLObject,
    explicit_model: Option<&str>,
) -> bool {
    let Some(explicit) = explicit_model else {
        return true;
    };
    let parent_model = object_model_class(schema, parent_type).unwrap_or_else(|| obj.type_name().to_owned());
    explicit == parent_type
        || explicit == obj.type_name()
        || explicit == parent_model
        || explicit == format!("{parent_model}Policy")
        || explicit == format!("{parent_type}Policy")
}

fn infer_parent_policy_model(
    schema: &ExecutableSchema,
    parent_type: &str,
    parent: &ResolvedValue,
    explicit_model: Option<&str>,
) -> Option<String> {
    if let Some(m) = explicit_model {
        return Some(m.to_owned());
    }
    if let Some(cls) = object_model_class(schema, parent_type) {
        return Some(cls);
    }
    if let ResolvedValue::Object(obj) = parent {
        return Some(obj.type_name().to_owned());
    }
    Some(parent_type.to_owned())
}

fn infer_policy_model_name(
    schema: &ExecutableSchema,
    parent_type: &str,
    field: &Field,
    explicit_model: Option<&str>,
) -> Option<String> {
    if let Some(m) = explicit_model {
        return Some(m.to_owned());
    }

    for dir_name in [
        "all",
        "find",
        "first",
        "count",
        "aggregate",
        "paginate",
        "create",
        "createMany",
        "update",
        "updateMany",
        "upsert",
        "upsertMany",
        "delete",
        "restore",
        "forceDelete",
    ] {
        if let Some(dir) = field.definition.directives.get(dir_name)
            && let Some(model_arg) = directive_string_arg(dir, "model")
        {
            return Some(model_arg);
        }
    }

    let item_ty = unwrap_field_return_type_name(schema, field);
    if !matches!(
        item_ty,
        "Query" | "Mutation" | "Subscription" | "String" | "Int" | "Float" | "Boolean" | "ID"
    ) && matches!(
        schema.schema().types.get(item_ty),
        Some(ExtendedType::Object(_) | ExtendedType::Interface(_))
    ) {
        return Some(object_model_class(schema, item_ty).unwrap_or_else(|| item_ty.to_owned()));
    }

    if !matches!(parent_type, "Query" | "Mutation" | "Subscription") {
        return Some(
            object_model_class(schema, parent_type).unwrap_or_else(|| parent_type.to_owned()),
        );
    }

    None
}

fn object_model_class(schema: &ExecutableSchema, type_name: &str) -> Option<String> {
    match schema.schema().types.get(type_name) {
        Some(ExtendedType::Object(obj)) => obj
            .directives
            .get("model")
            .and_then(|d| directive_string_arg(&d.node, "class")),
        _ => None,
    }
}

fn unwrap_field_return_type_name<'a>(schema: &'a ExecutableSchema, field: &'a Field) -> &'a str {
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

fn resolved_to_any(value: &ResolvedValue) -> &(dyn Any + Send + Sync) {
    match value {
        ResolvedValue::Object(obj) => obj.as_ref() as &(dyn Any + Send + Sync),
        other => other as &(dyn Any + Send + Sync),
    }
}

#[cfg(feature = "database")]
fn lookup_json_path<'a>(args: &'a BTreeMap<String, JsonValue>, path: &str) -> Option<&'a JsonValue> {
    let mut segments = path.split('.');
    let first = segments.next()?;
    let mut current = args.get(first)?;
    for segment in segments {
        current = current.as_object()?.get(segment)?;
    }
    Some(current)
}

fn collect_selection_paths(
    doc: &Valid<ExecutableDocument>,
    selection_set: &SelectionSet,
    variables: &JsonMap<String, JsonValue>,
) -> Vec<String> {
    let mut out = BTreeSet::new();
    let mut visited = HashSet::new();
    collect_selection_paths_inner(doc, selection_set, "", variables, &mut visited, &mut out);
    out.into_iter().collect()
}

fn collect_selection_paths_inner<'a>(
    doc: &'a Valid<ExecutableDocument>,
    selection_set: &'a SelectionSet,
    prefix: &str,
    variables: &JsonMap<String, JsonValue>,
    visited: &mut HashSet<&'a str>,
    out: &mut BTreeSet<String>,
) {
    for selection in &selection_set.selections {
        match selection {
            Selection::Field(child) => {
                if !should_include(&child.directives, variables) {
                    continue;
                }
                let mut child_args = BTreeMap::new();
                for arg in &child.arguments {
                    if let Some(val) = ast_value_to_json(arg.value.as_ref(), variables) {
                        child_args.insert(arg.name.as_str().to_owned(), val);
                    }
                }
                let args_part = if child_args.is_empty() {
                    String::new()
                } else {
                    format!("({})", CacheKeyAndTagsGenerator::canonicalize_args(&child_args))
                };
                let label = if child.response_key() == &child.name {
                    format!("{}{args_part}", child.name)
                } else {
                    format!("{}:{}{args_part}", child.response_key(), child.name)
                };
                let path = if prefix.is_empty() {
                    label
                } else {
                    format!("{prefix}.{label}")
                };
                if child.selection_set.selections.is_empty() {
                    out.insert(path);
                } else {
                    out.insert(path.clone());
                    collect_selection_paths_inner(
                        doc,
                        &child.selection_set,
                        &path,
                        variables,
                        visited,
                        out,
                    );
                }
            }
            Selection::InlineFragment(inline) => {
                if !should_include(&inline.directives, variables) {
                    continue;
                }
                let next_prefix = match &inline.type_condition {
                    Some(cond) if prefix.is_empty() => format!("[on {cond}]"),
                    Some(cond) => format!("{prefix}.[on {cond}]"),
                    None => prefix.to_owned(),
                };
                collect_selection_paths_inner(
                    doc,
                    &inline.selection_set,
                    &next_prefix,
                    variables,
                    visited,
                    out,
                );
            }
            Selection::FragmentSpread(spread) => {
                if !should_include(&spread.directives, variables) {
                    continue;
                }
                let name = spread.fragment_name.as_str();
                if let Some(frag) = doc.fragments.get(name) {
                    if visited.insert(name) {
                        let cond = frag.type_condition().as_str();
                        let next_prefix = if prefix.is_empty() {
                            format!("[on {cond}]")
                        } else {
                            format!("{prefix}.[on {cond}]")
                        };
                        collect_selection_paths_inner(
                            doc,
                            &frag.selection_set,
                            &next_prefix,
                            variables,
                            visited,
                            out,
                        );
                        visited.remove(name);
                    }
                } else {
                    let marker = if prefix.is_empty() {
                        format!("...{name}")
                    } else {
                        format!("{prefix}...{name}")
                    };
                    out.insert(marker);
                }
            }
        }
    }
}
