//! Stub ORM directive resolvers used when the `database` feature is disabled.

use apollo_compiler::ast::Directive;
use apollo_compiler::executable::Field;
use apollo_compiler::validation::Valid;
use apollo_compiler::ExecutableDocument;
use serde_json::{Map as JsonMap, Value as JsonValue};

use crate::error::{MeridiasBeaconError, Result};

use super::OrmResolveParams;
use crate::execution::arguments::ArgumentSet;
use crate::execution::context::GraphQLContext;
use crate::execution::schema::{ArgumentMap, ExecutableSchema, QueryAuthContext};
use crate::execution::value::ResolvedValue;

#[allow(clippy::too_many_arguments)]
pub(super) async fn resolve_all_directive(
    _schema: &ExecutableSchema,
    _doc: Option<&Valid<ExecutableDocument>>,
    _parent_type: &str,
    field: &Field,
    _all_dir: &Directive,
    _argument_set: &ArgumentSet,
    _variables: &JsonMap<String, JsonValue>,
    _query_auth: &QueryAuthContext,
    _context: &dyn GraphQLContext,
) -> Result<ResolvedValue> {
    Err(MeridiasBeaconError::directive(format!(
        "@all on field `{}` requires the `database` feature on `meridias-beacon`",
        field.name
    )))
}

#[allow(clippy::too_many_arguments)]
pub(super) async fn resolve_find_directive(
    _schema: &ExecutableSchema,
    _doc: Option<&Valid<ExecutableDocument>>,
    _parent_type: &str,
    field: &Field,
    _find_dir: &Directive,
    _argument_set: &ArgumentSet,
    _variables: &JsonMap<String, JsonValue>,
    _query_auth: &QueryAuthContext,
) -> Result<ResolvedValue> {
    Err(MeridiasBeaconError::directive(format!(
        "@find on field `{}` requires the `database` feature on `meridias-beacon`",
        field.name
    )))
}

#[allow(clippy::too_many_arguments)]
pub(super) async fn resolve_first_directive(
    _schema: &ExecutableSchema,
    _doc: Option<&Valid<ExecutableDocument>>,
    _parent_type: &str,
    field: &Field,
    _first_dir: &Directive,
    _argument_set: &ArgumentSet,
    _variables: &JsonMap<String, JsonValue>,
    _query_auth: &QueryAuthContext,
) -> Result<ResolvedValue> {
    Err(MeridiasBeaconError::directive(format!(
        "@first on field `{}` requires the `database` feature on `meridias-beacon`",
        field.name
    )))
}

pub(super) async fn resolve_count_directive(
    _count_dir: &Directive,
    params: OrmResolveParams<'_>,
) -> Result<ResolvedValue> {
    let _ = (
        params.schema,
        params.doc,
        params.parent_type,
        params.parent,
        params.argument_set,
        params.args,
        params.variables,
        params.query_auth,
    );
    Err(MeridiasBeaconError::directive(format!(
        "@count on field `{}` requires the `database` feature on `meridias-beacon`",
        params.field.name
    )))
}

pub(super) async fn resolve_aggregate_directive(
    _agg_dir: &Directive,
    params: OrmResolveParams<'_>,
) -> Result<ResolvedValue> {
    Err(MeridiasBeaconError::directive(format!(
        "@aggregate on field `{}` requires the `database` feature on `meridias-beacon`",
        params.field.name
    )))
}

#[allow(clippy::too_many_arguments)]
pub(super) async fn resolve_paginate_directive(
    _schema: &ExecutableSchema,
    _doc: Option<&Valid<ExecutableDocument>>,
    field: &Field,
    _paginate_dir: &Directive,
    _argument_set: &ArgumentSet,
    _args: &ArgumentMap,
    _variables: &JsonMap<String, JsonValue>,
    _query_auth: Option<&QueryAuthContext>,
    _context: &dyn GraphQLContext,
) -> Result<ResolvedValue> {
    Err(MeridiasBeaconError::directive(format!(
        "@paginate on field `{}` requires the `database` feature on `meridias-beacon`",
        field.name
    )))
}

pub(super) async fn try_resolve_mutation_directive(
    _schema: &ExecutableSchema,
    field: &Field,
    _argument_set: &ArgumentSet,
    _args: &ArgumentMap,
) -> Result<Option<ResolvedValue>> {
    if let Some(mut_dir) = field.definition.directives.iter().find(|d| {
        matches!(
            d.name.as_str(),
            "create"
                | "createMany"
                | "update"
                | "updateMany"
                | "upsert"
                | "upsertMany"
                | "delete"
                | "restore"
                | "forceDelete"
        )
    }) {
        return Err(MeridiasBeaconError::directive(format!(
            "@{} on field `{}` requires the `database` feature on `meridias-beacon`",
            mut_dir.name, field.name
        )));
    }
    Ok(None)
}

pub(super) async fn try_resolve_relation_directive(
    params: OrmResolveParams<'_>,
) -> Result<Option<ResolvedValue>> {
    if let Some(rel_dir) = params.field.definition.directives.iter().find(|d| {
        matches!(
            d.name.as_str(),
            "belongsTo"
                | "hasOne"
                | "hasMany"
                | "belongsToMany"
                | "hasOneThrough"
                | "hasManyThrough"
                | "morphTo"
                | "morphOne"
                | "morphMany"
                | "morphToMany"
                | "morphedByMany"
        )
    }) {
        return Err(MeridiasBeaconError::directive(format!(
            "@{} on field `{}` requires the `database` feature on `meridias-beacon`",
            rel_dir.name, params.field.name
        )));
    }
    Ok(None)
}
