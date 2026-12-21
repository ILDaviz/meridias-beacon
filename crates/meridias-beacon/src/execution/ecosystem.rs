//! Ecosystem GraphQL execution integration:
//! - Relay Global Object Identification (`@globalId` input decode / output encode, `Query.node`)
//! - Apollo Federation v1/v2 (`Query._service`, `Query._entities`)
//! - Full-text Search (`@search`, `@scoutBuilder` standalone and `@all`/`@paginate` composition)
//! - Feature Flags (`@feature` runtime gating & introspection filtering)
//! - Execution Tracing (`@tracing`, `ApolloTracing`, `FederatedTracing` `ftv1`, `::tracing`, OTel).

use std::sync::Arc;
#[cfg(feature = "tracing")]
use std::sync::atomic::{AtomicBool, Ordering};

use apollo_compiler::ast::OperationType;
use apollo_compiler::executable::Field;
#[cfg(feature = "feature-flags")]
use apollo_compiler::executable::Operation;
use apollo_compiler::schema::ExtendedType;
#[cfg(feature = "feature-flags")]
use apollo_compiler::validation::Valid;
#[cfg(feature = "feature-flags")]
use apollo_compiler::ExecutableDocument;
#[cfg(feature = "tracing")]
use http::HeaderMap;
#[cfg(feature = "tracing")]
use serde_json::Map as JsonMap;
use serde_json::Value as JsonValue;

use crate::error::{MeridiasBeaconError, Result};

#[cfg(feature = "global-id")]
use super::arguments::Argument;
use super::arguments::ArgumentSet;
use super::context::GraphQLContext;
#[cfg(feature = "feature-flags")]
use super::introspection::IntrospectionFilter;
use super::schema::{ArgumentMap, ExecutableSchema};
use super::value::ResolvedValue;

#[cfg(feature = "global-id")]
use crate::global_id::{GlobalId, GlobalIdDirective};
#[cfg(feature = "search")]
use crate::pagination::PaginationArgs;
#[cfg(feature = "search")]
use crate::search::{ScoutBuilderDirective, SearchDirective, SearchQuery};
#[cfg(feature = "tracing")]
use crate::tracing::{
    FEDERATED_TRACING_HEADER, FEDERATED_TRACING_HEADER_VALUE, FederatedTracing, ResolverSpanGuard,
    TraceCollector, TracingDriver, build_span_attributes, tracing_driver_from_config,
};

#[cfg(feature = "feature-flags")]
use crate::feature_flags::FeatureDirective;

/// Recursively decodes any `@globalId` arguments or input object fields in `set`.
pub(crate) fn decode_global_id_arguments(
    schema: &ExecutableSchema,
    field: &Field,
    set: &mut ArgumentSet,
) -> Result<()> {
    #[cfg(feature = "global-id")]
    {
        let _ = field;
        let codec = schema.global_id().as_ref();
        decode_arg_set(codec, set)
    }

    #[cfg(not(feature = "global-id"))]
    {
        let _ = schema;
        if !field.definition.directives.has("mock") && arg_set_has_directive(set, "globalId") {
            return Err(MeridiasBeaconError::directive(format!(
                "@globalId on arguments of `{}` requires the `global-id` feature on `meridias-beacon`",
                field.name
            )));
        }
        Ok(())
    }
}

#[cfg(feature = "global-id")]
fn decode_arg_set(codec: &dyn GlobalId, set: &mut ArgumentSet) -> Result<()> {
    for arg in set.arguments.values_mut() {
        decode_arg_node(codec, arg)?;
    }
    Ok(())
}

#[cfg(feature = "global-id")]
fn decode_arg_node(codec: &dyn GlobalId, arg: &mut Argument) -> Result<()> {
    if let Some(nested) = &mut arg.nested {
        decode_arg_set(codec, nested)?;
        arg.value = JsonValue::Object(nested.to_json_map());
    }
    if !arg.nested_list.is_empty() {
        for item_set in &mut arg.nested_list {
            decode_arg_set(codec, item_set)?;
        }
        arg.value = JsonValue::Array(
            arg.nested_list
                .iter()
                .map(|s| JsonValue::Object(s.to_json_map()))
                .collect(),
        );
    }
    if let Some(dir) = arg.directive("globalId") {
        let parsed = GlobalIdDirective::from_directive(dir)?;
        arg.value = parsed.decode_arg_value(codec, &arg.value)?;
    }
    Ok(())
}

#[cfg(any(not(feature = "global-id"), not(feature = "search")))]
fn arg_set_has_directive(set: &ArgumentSet, directive_name: &str) -> bool {
    set.arguments.values().any(|arg| {
        arg.has_directive(directive_name)
            || arg
                .nested
                .as_deref()
                .is_some_and(|n| arg_set_has_directive(n, directive_name))
            || arg
                .nested_list
                .iter()
                .any(|n| arg_set_has_directive(n, directive_name))
    })
}

/// Encodes an output leaf field annotated with `@globalId` using `parent_type` and the
/// configured [`GlobalId`] codec.
pub(crate) fn encode_global_id_field_value(
    schema: &ExecutableSchema,
    parent_type: &str,
    field: &Field,
    json: JsonValue,
) -> Result<JsonValue> {
    if !schema.fast_flags().has_global_id_directives {
        return Ok(json);
    }
    let dir = field.definition.directives.get("globalId").or_else(|| {
        let ExtendedType::Object(obj) = schema.schema().types.get(parent_type)? else {
            return None;
        };
        obj.fields
            .get(field.name.as_str())
            .and_then(|f| f.directives.get("globalId"))
    });
    let Some(dir) = dir else {
        return Ok(json);
    };

    #[cfg(feature = "global-id")]
    {
        let parsed = GlobalIdDirective::from_directive(dir)?;
        parsed.encode_field_value(schema.global_id().as_ref(), parent_type, &json)
    }

    #[cfg(not(feature = "global-id"))]
    {
        let _ = (schema, parent_type, dir);
        if !field.definition.directives.has("mock") {
            return Err(MeridiasBeaconError::directive(format!(
                "@globalId on `{parent_type}.{}` requires the `global-id` feature on `meridias-beacon`",
                field.name
            )));
        }
        Ok(json)
    }
}

/// Resolves Relay's auto-generated `Query.node(id: ID!): Node` field when present in the schema.
pub(crate) async fn try_resolve_node_field(
    schema: &ExecutableSchema,
    parent_type: &str,
    field: &Field,
    args: &ArgumentMap,
    context: &Arc<dyn GraphQLContext>,
) -> Result<Option<ResolvedValue>> {
    let query_root = schema
        .schema()
        .root_operation(OperationType::Query)
        .map_or("Query", apollo_compiler::Name::as_str);
    if parent_type != query_root || field.name.as_str() != "node" {
        return Ok(None);
    }
    if !matches!(schema.schema().types.get("Node"), Some(ExtendedType::Interface(_))) {
        return Ok(None);
    }

    #[cfg(feature = "global-id")]
    {
        let Some(raw_id) = args.get("id").and_then(JsonValue::as_str) else {
            return Ok(Some(ResolvedValue::Null));
        };

        #[cfg(feature = "database")]
        let resolved = schema
            .node_registry()
            .resolve_global_id_with_models(
                schema.global_id().as_ref(),
                raw_id,
                Arc::clone(context),
                Some(schema.schema()),
                Some(schema.models()),
            )
            .await?;

        #[cfg(not(feature = "database"))]
        let resolved = schema
            .node_registry()
            .resolve_global_id(
                schema.global_id().as_ref(),
                raw_id,
                Arc::clone(context),
                Some(schema.schema()),
            )
            .await?;

        Ok(Some(resolved.unwrap_or(ResolvedValue::Null)))
    }

    #[cfg(not(feature = "global-id"))]
    {
        let _ = (args, context);
        Err(MeridiasBeaconError::directive(
            "Relay `Query.node` resolution requires the `global-id` feature on `meridias-beacon`",
        ))
    }
}

/// Resolves Apollo Federation `Query._service` and `Query._entities` fields.
pub(crate) async fn try_resolve_federation_field(
    schema: &ExecutableSchema,
    parent_type: &str,
    field: &Field,
    args: &ArgumentMap,
    context: &Arc<dyn GraphQLContext>,
) -> Result<Option<ResolvedValue>> {
    let query_root = schema
        .schema()
        .root_operation(OperationType::Query)
        .map_or("Query", apollo_compiler::Name::as_str);
    if parent_type != query_root {
        return Ok(None);
    }

    match field.name.as_str() {
        "_service" => {
            #[cfg(feature = "federation")]
            {
                let sdl = crate::federation::FederationPrinter::print_with_metadata(
                    schema.schema(),
                    crate::federation::FederationPrintOptions::default(),
                    Some(schema.metadata()),
                );
                let mut map = std::collections::BTreeMap::new();
                map.insert("sdl".to_owned(), ResolvedValue::from(sdl));
                Ok(Some(ResolvedValue::Map(map)))
            }
            #[cfg(not(feature = "federation"))]
            {
                let _ = (args, context);
                Err(MeridiasBeaconError::directive(
                    "Apollo Federation `_service` requires the `federation` feature on `meridias-beacon`",
                ))
            }
        }
        "_entities" => {
            #[cfg(feature = "federation")]
            {
                let reps = args
                    .get("representations")
                    .and_then(JsonValue::as_array)
                    .map(Vec::as_slice)
                    .unwrap_or(&[]);

                #[cfg(feature = "database")]
                let items = schema
                    .entity_resolvers()
                    .resolve_entities_with_models(
                        Some(schema.schema()),
                        reps,
                        context,
                        Some(schema.models()),
                    )
                    .await?;

                #[cfg(not(feature = "database"))]
                let items = schema
                    .entity_resolvers()
                    .resolve_entities(Some(schema.schema()), reps, context)
                    .await?;

                Ok(Some(ResolvedValue::List(items)))
            }
            #[cfg(not(feature = "federation"))]
            {
                let _ = (args, context);
                Err(MeridiasBeaconError::directive(
                    "Apollo Federation `_entities` requires the `federation` feature on `meridias-beacon`",
                ))
            }
        }
        _ => Ok(None),
    }
}

/// Checks `@search` / `@scoutBuilder` when `search` feature is disabled.
#[cfg(not(feature = "search"))]
pub(crate) fn check_search_disabled(field: &Field, set: &ArgumentSet) -> Result<()> {
    if !field.definition.directives.has("mock")
        && (field.definition.directives.has("scoutBuilder")
            || arg_set_has_directive(set, "search")
            || arg_set_has_directive(set, "scoutBuilder"))
    {
        return Err(MeridiasBeaconError::directive(format!(
            "@search / @scoutBuilder on `{}` requires the `search` feature on `meridias-beacon`",
            field.name
        )));
    }
    Ok(())
}

#[cfg(feature = "search")]
#[derive(Debug, Default)]
struct CollectedSearchInputs {
    search_spec: Option<(SearchDirective, String)>,
    builders: Vec<(String, Option<JsonValue>)>,
}

#[cfg(feature = "search")]
fn collect_search_inputs_from_set(set: &ArgumentSet, out: &mut CollectedSearchInputs) -> Result<()> {
    for arg in set.arguments.values() {
        if let Some(dir) = arg.directive("search")
            && let Some(term) = arg.value.as_str()
            && out.search_spec.is_none()
        {
            out.search_spec = Some((SearchDirective::from_directive(dir), term.to_owned()));
        }
        for dir in &arg.directives {
            if dir.name == "scoutBuilder" && !arg.value.is_null() {
                let parsed = ScoutBuilderDirective::from_directive(dir)?;
                out.builders.push((parsed.method, Some(arg.value.clone())));
            }
        }
        if let Some(nested) = &arg.nested {
            collect_search_inputs_from_set(nested, out)?;
        }
        for item_set in &arg.nested_list {
            collect_search_inputs_from_set(item_set, out)?;
        }
    }
    Ok(())
}

#[cfg(feature = "search")]
fn build_search_query(
    schema: &ExecutableSchema,
    model_name: &str,
    field: &Field,
    argument_set: &ArgumentSet,
    context: &dyn GraphQLContext,
) -> Result<Option<SearchQuery>> {
    let mut collected = CollectedSearchInputs::default();
    collect_search_inputs_from_set(argument_set, &mut collected)?;

    for dir in field.definition.directives.get_all("scoutBuilder") {
        let parsed = ScoutBuilderDirective::from_directive(dir)?;
        collected.builders.push((parsed.method, None));
    }

    let Some((search_dir, term)) = collected.search_spec else {
        return Ok(None);
    };

    let mut query = SearchQuery::new(model_name, term);
    if let Some(within) = search_dir.within {
        query = query.within(within);
    }

    for (method, arg_val) in &collected.builders {
        schema.search_registry().apply_scout_builder(
            method,
            &mut query,
            arg_val.as_ref(),
            context,
        )?;
    }

    Ok(Some(query))
}

/// Resolves `@search` + `@scoutBuilder` composed with `@paginate` when an active search term is supplied.
#[cfg(feature = "search")]
pub(crate) async fn try_resolve_search_paginated(
    schema: &ExecutableSchema,
    model_name: &str,
    field: &Field,
    argument_set: &ArgumentSet,
    pag_args: &PaginationArgs,
    context: &dyn GraphQLContext,
) -> Result<Option<ResolvedValue>> {
    let Some(query) = build_search_query(schema, model_name, field, argument_set, context)? else {
        return Ok(None);
    };
    let paged = schema
        .search_registry()
        .search_paginated(&query, pag_args, Some(schema.models()))
        .await?;
    Ok(Some(paged))
}

/// Resolves `@search` + `@scoutBuilder` returning a plain `List` of matching items (for `@all` or standalone `@search`).
#[cfg(feature = "search")]
pub(crate) async fn try_resolve_search_list(
    schema: &ExecutableSchema,
    model_name: &str,
    field: &Field,
    argument_set: &ArgumentSet,
    context: &dyn GraphQLContext,
) -> Result<Option<ResolvedValue>> {
    let Some(query) = build_search_query(schema, model_name, field, argument_set, context)? else {
        return Ok(None);
    };
    let hits = schema
        .search_registry()
        .search(&query, Some(schema.models()))
        .await?;
    Ok(Some(ResolvedValue::List(
        hits.items.into_iter().map(ResolvedValue::from_json).collect(),
    )))
}

/// Resolves the effective model/type name for a search-returning list field.
#[cfg(feature = "search")]
#[must_use]
pub(crate) fn infer_search_model_name(schema: &ExecutableSchema, field: &Field) -> String {
    let item_ty = field.ty().inner_named_type().as_str();
    if let Some(ExtendedType::Object(obj)) = schema.schema().types.get(item_ty)
        && let Some(model_dir) = obj.directives.get("model")
        && let Some(class_name) = super::schema::directive_string_arg(&model_dir.node, "class")
    {
        return class_name;
    }
    item_ty.to_owned()
}

/// Enforces `@feature` flags on the parent type, field, return type, and specified arguments.
pub(crate) async fn enforce_field_feature_flags(
    schema: &ExecutableSchema,
    parent_type: &str,
    field: &Field,
    context: &Arc<dyn GraphQLContext>,
) -> Result<()> {
    if !schema.fast_flags().has_feature_directives {
        return Ok(());
    }
    #[cfg(feature = "feature-flags")]
    {
        if let Some(ty) = schema.schema().types.get(parent_type) {
            let dirs = FeatureDirective::from_schema_directives(ty.directives())?;
            if let Some(disabled) = find_first_disabled_flag(schema, &dirs, context).await? {
                return Err(MeridiasBeaconError::authorization(format!(
                    "Type `{parent_type}` is disabled by feature flag `{}`.",
                    disabled.name
                )));
            }
        }

        let field_dirs = FeatureDirective::from_directives(&field.definition.directives)?;
        if let Some(disabled) = find_first_disabled_flag(schema, &field_dirs, context).await? {
            return Err(MeridiasBeaconError::authorization(format!(
                "Field `{parent_type}.{}` is disabled by feature flag `{}`.",
                field.name, disabled.name
            )));
        }

        let inner_ty = field.ty().inner_named_type().as_str();
        if let Some(ty) = schema.schema().types.get(inner_ty) {
            let ret_dirs = FeatureDirective::from_schema_directives(ty.directives())?;
            if let Some(disabled) = find_first_disabled_flag(schema, &ret_dirs, context).await? {
                return Err(MeridiasBeaconError::authorization(format!(
                    "Type `{inner_ty}` returned by `{parent_type}.{}` is disabled by feature flag `{}`.",
                    field.name, disabled.name
                )));
            }
        }

        for specified in &field.arguments {
            if let Some(arg_def) = field.definition.argument_by_name(specified.name.as_str()) {
                let arg_dirs = FeatureDirective::from_directives(&arg_def.directives)?;
                if let Some(disabled) = find_first_disabled_flag(schema, &arg_dirs, context).await? {
                    return Err(MeridiasBeaconError::authorization(format!(
                        "Argument `{}` on `{parent_type}.{}` is disabled by feature flag `{}`.",
                        specified.name, field.name, disabled.name
                    )));
                }
            }
        }

        Ok(())
    }

    #[cfg(not(feature = "feature-flags"))]
    {
        if field.definition.directives.has("mock") {
            return Ok(());
        }
        let parent_has = schema
            .schema()
            .types
            .get(parent_type)
            .is_some_and(|t| t.directives().has("feature"));
        let ret_ty = field.ty().inner_named_type().as_str();
        let ret_has = schema
            .schema()
            .types
            .get(ret_ty)
            .is_some_and(|t| t.directives().has("feature"));
        let arg_has = field.arguments.iter().any(|specified| {
            field
                .definition
                .argument_by_name(specified.name.as_str())
                .is_some_and(|def| def.directives.has("feature"))
        });
        if parent_has || field.definition.directives.has("feature") || ret_has || arg_has {
            return Err(MeridiasBeaconError::directive(format!(
                "@feature on `{parent_type}.{}` requires the `feature-flags` feature on `meridias-beacon`",
                field.name
            )));
        }
        let _ = context;
        Ok(())
    }
}

#[cfg(feature = "feature-flags")]
async fn find_first_disabled_flag(
    schema: &ExecutableSchema,
    dirs: &[FeatureDirective],
    context: &Arc<dyn GraphQLContext>,
) -> Result<Option<FeatureDirective>> {
    for dir in dirs {
        if !schema
            .feature_flags()
            .is_allowed(dir, Arc::clone(context))
            .await?
        {
            return Ok(Some(dir.clone()));
        }
    }
    Ok(None)
}

/// Computes an [`IntrospectionFilter`] incorporating active `@feature` exclusions for `operation`.
#[cfg(feature = "feature-flags")]
pub(crate) async fn effective_introspection_filter<'a>(
    schema: &'a ExecutableSchema,
    doc: &Valid<ExecutableDocument>,
    operation: &Operation,
    context: &Arc<dyn GraphQLContext>,
) -> Result<std::borrow::Cow<'a, IntrospectionFilter>> {
    let has_introspection = operation
        .root_fields(doc)
        .any(|f| matches!(f.name.as_str(), "__schema" | "__type"));
    if !has_introspection || !schema.fast_flags().has_feature_directives {
        return Ok(std::borrow::Cow::Borrowed(schema.introspection_filter()));
    }
    let mut filter = schema.introspection_filter().clone();
    let vis = schema
        .feature_flags()
        .compute_visibility(schema.schema(), Arc::clone(context))
        .await?;
    filter.apply_feature_visibility(&vis);
    Ok(std::borrow::Cow::Owned(filter))
}

/// Coordinates per-operation tracing (`ApolloTracing`, `FederatedTracing`, `@tracing`, `::tracing`, OTel).
#[derive(Debug, Clone)]
pub(crate) struct OperationTraceHandle {
    #[cfg(feature = "tracing")]
    collector: Option<TraceCollector>,
    #[cfg(feature = "tracing")]
    trace_all: bool,
    #[cfg(feature = "tracing")]
    has_ftv1_header: bool,
    #[cfg(feature = "tracing")]
    explicit_driver: Option<Arc<dyn TracingDriver>>,
    #[cfg(feature = "tracing")]
    config: crate::config::TracingConfig,
    #[cfg(feature = "tracing")]
    saw_tracing_directive: Option<Arc<AtomicBool>>,
}

#[cfg(feature = "tracing")]
impl OperationTraceHandle {
    /// Creates an [`OperationTraceHandle`] initialized before parsing/validation/execution.
    pub(crate) fn start(schema: &ExecutableSchema, context: &dyn GraphQLContext) -> Self {
        let config = schema.tracing_config();
        let explicit_driver = schema.tracing_driver().cloned();
        let has_ftv1_header = (config.allow_ftv1_header || config.enabled)
            && context
                .request_headers()
                .and_then(|h| h.get(FEDERATED_TRACING_HEADER))
                .and_then(|v| v.to_str().ok())
                .is_some_and(|v| v.eq_ignore_ascii_case(FEDERATED_TRACING_HEADER_VALUE));
        let trace_all = config.enabled || explicit_driver.is_some() || has_ftv1_header;
        let may_trace = trace_all || schema.fast_flags().has_tracing_directives;

        Self {
            collector: may_trace.then(TraceCollector::start),
            trace_all,
            has_ftv1_header,
            explicit_driver,
            config: if may_trace {
                config.clone()
            } else {
                crate::config::TracingConfig::default()
            },
            saw_tracing_directive: may_trace.then(|| Arc::new(AtomicBool::new(false))),
        }
    }

    pub(crate) const fn is_active(&self) -> bool {
        self.collector.is_some()
    }

    pub(crate) fn elapsed_ns(&self) -> u64 {
        self.collector.as_ref().map_or(0, TraceCollector::elapsed_ns)
    }

    pub(crate) fn record_parsing(&self, start_offset_ns: u64, duration_ns: u64) {
        if let Some(collector) = &self.collector {
            collector.record_parsing(start_offset_ns, duration_ns);
        }
    }

    pub(crate) fn record_validation(&self, start_offset_ns: u64, duration_ns: u64) {
        if let Some(collector) = &self.collector {
            collector.record_validation(start_offset_ns, duration_ns);
        }
    }

    pub(crate) fn start_field_span(
        &self,
        schema: &ExecutableSchema,
        parent_type: &str,
        field: &Field,
        path: &[JsonValue],
    ) -> Option<ResolverSpanGuard> {
        let collector = self.collector.as_ref()?;
        let directive_present = if schema.fast_flags().has_tracing_directives {
            field.definition.directives.has("tracing")
                || schema
                    .schema()
                    .types
                    .get(parent_type)
                    .is_some_and(|ty| ty.directives().has("tracing"))
        } else {
            false
        };
        if directive_present && let Some(flag) = &self.saw_tracing_directive {
            flag.store(true, Ordering::Relaxed);
        }
        if !self.trace_all && !directive_present {
            return None;
        }
        Some(collector.start_resolver(
            path.to_vec(),
            parent_type,
            field.name.as_str(),
            field.ty().to_string(),
        ))
    }

    pub(crate) fn finish_into_extensions(
        self,
        headers: Option<&HeaderMap>,
        extensions: &mut JsonMap<String, JsonValue>,
        op_type: &str,
        op_name: Option<&str>,
    ) -> Result<()> {
        let Some(collector) = self.collector else {
            return Ok(());
        };
        let selective = self
            .saw_tracing_directive
            .as_ref()
            .is_some_and(|f| f.load(Ordering::Relaxed));
        if !self.trace_all && !selective {
            return Ok(());
        }

        let snapshot = collector.finish();
        let attrs = build_span_attributes(&snapshot, op_type, op_name);
        ::tracing::debug!(?attrs, "Completed GraphQL execution trace");

        if let Some(driver) = &self.explicit_driver {
            if driver.should_attach(headers) {
                extensions.insert(
                    driver.extension_key().to_owned(),
                    driver.format_extension(&snapshot)?,
                );
            }
        } else if self.config.enabled || selective {
            let driver = tracing_driver_from_config(&self.config)?;
            if driver.should_attach(headers) {
                extensions.insert(
                    driver.extension_key().to_owned(),
                    driver.format_extension(&snapshot)?,
                );
            }
        }

        if self.has_ftv1_header && !extensions.contains_key("ftv1") {
            let ftv1 = FederatedTracing::new();
            extensions.insert(
                ftv1.extension_key().to_owned(),
                ftv1.format_extension(&snapshot)?,
            );
        }

        Ok(())
    }
}

#[cfg(not(feature = "tracing"))]
impl OperationTraceHandle {
    pub(crate) fn start(_schema: &ExecutableSchema, _context: &dyn GraphQLContext) -> Self {
        Self {}
    }

    pub(crate) const fn is_active(&self) -> bool {
        false
    }

    pub(crate) const fn elapsed_ns(&self) -> u64 {
        0
    }

    pub(crate) fn record_parsing(&self, _start_offset_ns: u64, _duration_ns: u64) {}

    pub(crate) fn record_validation(&self, _start_offset_ns: u64, _duration_ns: u64) {}
}
