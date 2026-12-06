//! Stub ORM directive resolvers used when the `database` feature is disabled.

use apollo_compiler::ast::Directive;
use apollo_compiler::executable::Field;

use crate::error::{LighthouseError, Result};

use crate::execution::arguments::ArgumentSet;
use crate::execution::context::GraphQLContext;
use crate::execution::schema::{ArgumentMap, ExecutableSchema, QueryAuthContext};
use crate::execution::value::ResolvedValue;

pub(super) async fn resolve_all_directive(
    _schema: &ExecutableSchema,
    _parent_type: &str,
    field: &Field,
    _all_dir: &Directive,
    _argument_set: &ArgumentSet,
    _query_auth: &QueryAuthContext,
    _context: &dyn GraphQLContext,
) -> Result<ResolvedValue> {
    Err(LighthouseError::directive(format!(
        "@all on field `{}` requires the `database` feature on `lighthouse`",
        field.name
    )))
}

pub(super) async fn resolve_find_directive(
    _schema: &ExecutableSchema,
    _parent_type: &str,
    field: &Field,
    _find_dir: &Directive,
    _argument_set: &ArgumentSet,
    _query_auth: &QueryAuthContext,
) -> Result<ResolvedValue> {
    Err(LighthouseError::directive(format!(
        "@find on field `{}` requires the `database` feature on `lighthouse`",
        field.name
    )))
}

pub(super) async fn resolve_first_directive(
    _schema: &ExecutableSchema,
    _parent_type: &str,
    field: &Field,
    _first_dir: &Directive,
    _argument_set: &ArgumentSet,
    _query_auth: &QueryAuthContext,
) -> Result<ResolvedValue> {
    Err(LighthouseError::directive(format!(
        "@first on field `{}` requires the `database` feature on `lighthouse`",
        field.name
    )))
}

#[allow(clippy::too_many_arguments)]
pub(super) async fn resolve_count_directive(
    _schema: &ExecutableSchema,
    _parent_type: &str,
    field: &Field,
    _count_dir: &Directive,
    _parent: &ResolvedValue,
    _argument_set: &ArgumentSet,
    _args: &ArgumentMap,
    _query_auth: &QueryAuthContext,
) -> Result<ResolvedValue> {
    Err(LighthouseError::directive(format!(
        "@count on field `{}` requires the `database` feature on `lighthouse`",
        field.name
    )))
}

#[allow(clippy::too_many_arguments)]
pub(super) async fn resolve_aggregate_directive(
    _schema: &ExecutableSchema,
    _parent_type: &str,
    field: &Field,
    _agg_dir: &Directive,
    _parent: &ResolvedValue,
    _argument_set: &ArgumentSet,
    _args: &ArgumentMap,
    _query_auth: &QueryAuthContext,
) -> Result<ResolvedValue> {
    Err(LighthouseError::directive(format!(
        "@aggregate on field `{}` requires the `database` feature on `lighthouse`",
        field.name
    )))
}

pub(super) async fn resolve_paginate_directive(
    _schema: &ExecutableSchema,
    field: &Field,
    _paginate_dir: &Directive,
    _argument_set: &ArgumentSet,
    _args: &ArgumentMap,
    _query_auth: &QueryAuthContext,
    _context: &dyn GraphQLContext,
) -> Result<ResolvedValue> {
    Err(LighthouseError::directive(format!(
        "@paginate on field `{}` requires the `database` feature on `lighthouse`",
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
        return Err(LighthouseError::directive(format!(
            "@{} on field `{}` requires the `database` feature on `lighthouse`",
            mut_dir.name, field.name
        )));
    }
    Ok(None)
}

#[allow(clippy::too_many_arguments)]
pub(super) async fn try_resolve_relation_directive(
    _schema: &ExecutableSchema,
    _parent_type: &str,
    field: &Field,
    _parent: &ResolvedValue,
    _argument_set: &ArgumentSet,
    _args: &ArgumentMap,
    _query_auth: &QueryAuthContext,
) -> Result<Option<ResolvedValue>> {
    if let Some(rel_dir) = field.definition.directives.iter().find(|d| {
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
        return Err(LighthouseError::directive(format!(
            "@{} on field `{}` requires the `database` feature on `lighthouse`",
            rel_dir.name, field.name
        )));
    }
    Ok(None)
}
