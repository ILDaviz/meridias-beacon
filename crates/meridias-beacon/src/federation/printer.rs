//! Apollo Federation subgraph SDL printer for `_service { sdl }`.

use std::collections::HashSet;
use std::sync::OnceLock;

use apollo_compiler::Schema;
use apollo_compiler::ast::OperationType;
use apollo_compiler::schema::{Component, ExtendedType};

use super::directives::is_federation_directive;

/// Options controlling what [`FederationPrinter`] emits in the subgraph SDL.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct FederationPrintOptions {
    /// Include `_Service`, `_Entity`, `_Any`, and `Query._service`/`Query._entities` boilerplate.
    /// Defaults to `false`, as expected by Apollo Federation `_service { sdl }`.
    pub include_service_types: bool,
    /// Include GraphQL spec built-ins (`Int`, `String`, `@skip`, `@include`, etc.).
    pub include_builtins: bool,
}

/// Formats an `apollo_compiler::Schema` into clean Apollo Federation subgraph SDL
/// for `_service { sdl }`.
///
/// Preserves `@link` / `extend schema @link(...)`, `@composeDirective`, and all 12 Federation
/// directive applications while stripping Lighthouse-internal directives (`@model`, `@hasMany`,
/// `@all`, `@where`, `@guard`, `@paginate`, etc.) and `_Service`/`_Entity`/`_Any`/`_service`/`_entities`
/// boilerplate.
#[derive(Debug, Default, Clone, Copy)]
pub struct FederationPrinter;

impl FederationPrinter {
    /// Prints clean Apollo Federation subgraph SDL for `_service { sdl }`.
    #[must_use]
    pub fn print(schema: &Schema) -> String {
        Self::print_with_options(schema, FederationPrintOptions::default())
    }

    /// Prints subgraph SDL according to [`FederationPrintOptions`].
    #[must_use]
    pub fn print_with_options(schema: &Schema, options: FederationPrintOptions) -> String {
        let mut cloned = schema.clone();

        if !options.include_builtins {
            cloned.types.retain(|name, _| {
                !name.as_str().starts_with("__") && !is_spec_builtin_scalar(name.as_str())
            });
            cloned
                .directive_definitions
                .retain(|name, _| !is_spec_builtin_directive(name.as_str()));
        }

        if !options.include_service_types {
            cloned
                .types
                .retain(|name, _| !matches!(name.as_str(), "_Any" | "_Service" | "_Entity"));

            let query_name = cloned
                .root_operation(OperationType::Query)
                .map_or_else(|| "Query".to_owned(), |n| n.as_str().to_owned());
            if let Some(ExtendedType::Object(query_obj)) = cloned.types.get_mut(query_name.as_str())
            {
                let query_mut = query_obj.make_mut();
                query_mut.fields.shift_remove("_service");
                query_mut.fields.shift_remove("_entities");
            }
        }

        let defaults = default_schema_symbols();

        // Strip Lighthouse's built-in directive definitions (and Federation directive definitions
        // declared in `default-schema.graphql`), preserving any custom user-defined directives
        // (e.g. directives referenced by `@composeDirective`).
        cloned
            .directive_definitions
            .retain(|name, _| !defaults.directives.contains(name.as_str()));

        // Strip Lighthouse-internal default types (e.g. `SQLOperator`, `SortOrder`, `link__Import`,
        // `link__Purpose`) unless actually referenced by surviving user types/fields.
        let mut exclude_from_defaults = defaults.types.clone();
        exclude_from_defaults.insert("link__Import".to_owned());
        exclude_from_defaults.insert("link__Purpose".to_owned());
        let referenced = collect_referenced_type_names(&cloned, &exclude_from_defaults);
        cloned.types.retain(|name, _| {
            let n = name.as_str();
            if matches!(n, "link__Import" | "link__Purpose") {
                return false;
            }
            !defaults.types.contains(n) || referenced.contains(n)
        });

        strip_internal_directive_applications(&mut cloned, &defaults.internal_directives);

        cloned.serialize().to_string()
    }
}

struct DefaultSymbols {
    directives: HashSet<String>,
    internal_directives: HashSet<String>,
    types: HashSet<String>,
}

/// Fallback list of known Lighthouse-internal directives in case a schema was constructed
/// without `DEFAULT_SCHEMA` or a directive is added across feature boundaries.
const FALLBACK_INTERNAL_DIRECTIVES: &[&str] = &[
    "model",
    "all",
    "find",
    "first",
    "count",
    "aggregate",
    "paginate",
    "rename",
    "field",
    "method",
    "event",
    "namespace",
    "namespaced",
    "hide",
    "show",
    "mock",
    "upload",
    "scalar",
    "enum",
    "interface",
    "union",
    "eq",
    "neq",
    "in",
    "notIn",
    "like",
    "where",
    "whereKey",
    "whereBetween",
    "whereNotBetween",
    "whereNull",
    "whereNotNull",
    "whereJsonContains",
    "whereConditions",
    "whereHasConditions",
    "whereDoesntHaveConditions",
    "orderBy",
    "limit",
    "scope",
    "builder",
    "withoutGlobalScopes",
    "bind",
    "belongsTo",
    "hasOne",
    "hasMany",
    "belongsToMany",
    "hasOneThrough",
    "hasManyThrough",
    "morphTo",
    "morphOne",
    "morphMany",
    "morphToMany",
    "morphedByMany",
    "with",
    "withCount",
    "withRelation",
    "lazyLoad",
    "create",
    "update",
    "upsert",
    "delete",
    "restore",
    "forceDelete",
    "createMany",
    "updateMany",
    "upsertMany",
    "softDeletes",
    "trashed",
    "void",
    "trim",
    "sanitize",
    "hash",
    "convertEmptyStringsToNull",
    "renameArgs",
    "drop",
    "dropArgs",
    "spread",
    "nest",
    "inject",
    "complexity",
    "throttle",
    "rules",
    "rulesForArray",
    "validator",
    "guard",
    "auth",
    "whereAuth",
    "can",
    "canFind",
    "canModel",
    "canQuery",
    "canResolved",
    "canRoot",
    "cache",
    "cacheKey",
    "clearCache",
    "cacheControl",
    "subscription",
    "broadcast",
    "async",
    "defer",
    "globalId",
    "node",
    "search",
    "scoutBuilder",
    "feature",
    "tracing",
    "select",
];

fn default_schema_symbols() -> &'static DefaultSymbols {
    static SYMBOLS: OnceLock<DefaultSymbols> = OnceLock::new();
    SYMBOLS.get_or_init(|| {
        let parsed = Schema::parse(crate::DEFAULT_SCHEMA, "default-schema.graphql")
            .unwrap_or_else(|with_errs| with_errs.partial);

        let directives: HashSet<String> = parsed
            .directive_definitions
            .keys()
            .filter(|name| !is_spec_builtin_directive(name.as_str()))
            .map(|name| name.as_str().to_owned())
            .collect();

        let mut internal_directives: HashSet<String> = directives
            .iter()
            .filter(|name| !is_federation_directive(name.as_str()))
            .cloned()
            .collect();
        for name in FALLBACK_INTERNAL_DIRECTIVES {
            internal_directives.insert((*name).to_owned());
        }

        let types = parsed
            .types
            .keys()
            .filter(|name| !name.as_str().starts_with("__") && !is_spec_builtin_scalar(name.as_str()))
            .map(|name| name.as_str().to_owned())
            .collect();

        DefaultSymbols {
            directives,
            internal_directives,
            types,
        }
    })
}

fn is_spec_builtin_scalar(name: &str) -> bool {
    matches!(name, "Int" | "Float" | "String" | "Boolean" | "ID")
}

fn is_spec_builtin_directive(name: &str) -> bool {
    matches!(
        name,
        "skip" | "include" | "deprecated" | "specifiedBy" | "oneOf"
    )
}

fn should_keep_directive(name: &str, internal_directives: &HashSet<String>) -> bool {
    if is_federation_directive(name) || is_spec_builtin_directive(name) {
        return true;
    }
    !internal_directives.contains(name)
}

fn retain_directives(
    directives: &mut apollo_compiler::schema::DirectiveList,
    internal_directives: &HashSet<String>,
) {
    directives
        .0
        .retain(|d| should_keep_directive(d.name.as_str(), internal_directives));
}

fn retain_ast_directives(
    directives: &mut apollo_compiler::ast::DirectiveList,
    internal_directives: &HashSet<String>,
) {
    directives
        .0
        .retain(|d| should_keep_directive(d.name.as_str(), internal_directives));
}

fn strip_internal_directive_applications(
    schema: &mut Schema,
    internal_directives: &HashSet<String>,
) {
    retain_directives(
        &mut schema.schema_definition.make_mut().directives,
        internal_directives,
    );

    for ty in schema.types.values_mut() {
        match ty {
            ExtendedType::Scalar(node) => {
                retain_directives(&mut node.make_mut().directives, internal_directives);
            }
            ExtendedType::Object(node) => {
                let obj = node.make_mut();
                retain_directives(&mut obj.directives, internal_directives);
                for field in obj.fields.values_mut() {
                    let f = field.make_mut();
                    retain_ast_directives(&mut f.directives, internal_directives);
                    for arg in &mut f.arguments {
                        retain_ast_directives(&mut arg.make_mut().directives, internal_directives);
                    }
                }
            }
            ExtendedType::Interface(node) => {
                let iface = node.make_mut();
                retain_directives(&mut iface.directives, internal_directives);
                for field in iface.fields.values_mut() {
                    let f = field.make_mut();
                    retain_ast_directives(&mut f.directives, internal_directives);
                    for arg in &mut f.arguments {
                        retain_ast_directives(&mut arg.make_mut().directives, internal_directives);
                    }
                }
            }
            ExtendedType::Union(node) => {
                retain_directives(&mut node.make_mut().directives, internal_directives);
            }
            ExtendedType::Enum(node) => {
                let enum_ty = node.make_mut();
                retain_directives(&mut enum_ty.directives, internal_directives);
                for val in enum_ty.values.values_mut() {
                    retain_ast_directives(&mut val.make_mut().directives, internal_directives);
                }
            }
            ExtendedType::InputObject(node) => {
                let input = node.make_mut();
                retain_directives(&mut input.directives, internal_directives);
                for field in input.fields.values_mut() {
                    retain_ast_directives(&mut field.make_mut().directives, internal_directives);
                }
            }
        }
    }
}

fn collect_referenced_type_names(
    schema: &Schema,
    exclude_roots: &HashSet<String>,
) -> HashSet<String> {
    let mut referenced = HashSet::new();
    for (name, ty) in &schema.types {
        if exclude_roots.contains(name.as_str()) {
            continue;
        }
        match ty {
            ExtendedType::Object(obj) => {
                for field in obj.fields.values() {
                    referenced.insert(field.ty.inner_named_type().as_str().to_owned());
                    for arg in &field.arguments {
                        referenced.insert(arg.ty.inner_named_type().as_str().to_owned());
                    }
                }
            }
            ExtendedType::Interface(iface) => {
                for field in iface.fields.values() {
                    referenced.insert(field.ty.inner_named_type().as_str().to_owned());
                    for arg in &field.arguments {
                        referenced.insert(arg.ty.inner_named_type().as_str().to_owned());
                    }
                }
            }
            ExtendedType::InputObject(input) => {
                for field in input.fields.values() {
                    referenced.insert(field.ty.inner_named_type().as_str().to_owned());
                }
            }
            ExtendedType::Union(u) => {
                for member in &u.members {
                    referenced.insert(member.name.as_str().to_owned());
                }
            }
            ExtendedType::Scalar(_) | ExtendedType::Enum(_) => {}
        }
    }
    let _ = Component::<apollo_compiler::ast::Directive>::new;
    referenced
}
