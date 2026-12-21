//! `@select` directive descriptor and selection-set column projection planner.

#[cfg(feature = "database")]
use std::collections::HashSet;

use apollo_compiler::Schema;
use apollo_compiler::ast::{self, Directive, DirectiveList};
#[cfg(feature = "database")]
use apollo_compiler::executable::{Field, Selection, SelectionSet};
use apollo_compiler::schema::ExtendedType;
#[cfg(feature = "database")]
use apollo_compiler::validation::Valid;
#[cfg(feature = "database")]
use apollo_compiler::ExecutableDocument;
#[cfg(feature = "database")]
use serde_json::{Map as JsonMap, Value as JsonValue};

use crate::ast::ASTHelper;
#[cfg(feature = "database")]
use crate::cache::find_cache_key_field;
use crate::directives::Directive as DirectiveContract;
use crate::error::{MeridiasBeaconError, Result};
use crate::schema::{DirectiveLocator, DirectiveOrigin};

#[cfg(feature = "database")]
use crate::orm::{ErasedModel, RelationKind};

/// SDL definition of `@select`.
pub const SELECT_DIRECTIVE_SDL: &str = "directive @select(columns: [String!]!) on FIELD_DEFINITION | OBJECT";

/// Built-in `@select(columns: [...])` directive opting a type or field into SQL column projection.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SelectDirective {
    /// Database column names declared by this `@select` application.
    pub columns: Vec<String>,
}

impl SelectDirective {
    /// Creates a [`SelectDirective`] with the given database column names.
    #[must_use]
    pub fn new(columns: Vec<String>) -> Self {
        Self { columns }
    }

    /// Parses a `@select(columns: [...])` directive application from the schema AST.
    pub fn from_ast(directive: &Directive, coord: &str) -> Result<Self> {
        let Some(val) = directive.specified_argument_by_name("columns") else {
            return Err(MeridiasBeaconError::directive(format!(
                "@select on `{coord}` requires a `columns` argument"
            )));
        };
        let Some(items) = val.as_list() else {
            return Err(MeridiasBeaconError::directive(format!(
                "@select argument `columns` on `{coord}` must be a list of strings"
            )));
        };

        let mut columns = Vec::with_capacity(items.len());
        for item in items {
            let Some(col) = item.as_str() else {
                return Err(MeridiasBeaconError::directive(format!(
                    "@select argument `columns` entries on `{coord}` must be strings"
                )));
            };
            if col.trim().is_empty() {
                return Err(MeridiasBeaconError::directive(format!(
                    "@select argument `columns` entries on `{coord}` cannot be empty"
                )));
            }
            if !is_safe_column_ident(col) {
                return Err(MeridiasBeaconError::directive(format!(
                    "@select argument `columns` on `{coord}` contains invalid SQL column identifier `{col}`"
                )));
            }
            columns.push(col.to_owned());
        }

        Ok(Self { columns })
    }
}

impl DirectiveContract for SelectDirective {
    fn name(&self) -> &str {
        "select"
    }

    fn definition(&self) -> &str {
        SELECT_DIRECTIVE_SDL
    }
}

/// Computes which SQL columns a query must select for an opted-in GraphQL object type.
#[derive(Debug, Default, Clone, Copy)]
pub struct SelectColumns;

impl SelectColumns {
    /// Returns `true` when `locator` overrides `@select` with a non-built-in custom directive.
    #[must_use]
    pub fn has_custom_select_override(locator: Option<&DirectiveLocator>) -> bool {
        locator.is_some_and(|loc| {
            loc.get_all("select")
                .iter()
                .any(|entry| entry.origin != DirectiveOrigin::BuiltIn)
        })
    }

    /// Returns `true` when the built-in `@select` directive is present in `directives`.
    #[must_use]
    pub fn has_select_directive(
        directives: &DirectiveList,
        locator: Option<&DirectiveLocator>,
    ) -> bool {
        if Self::has_custom_select_override(locator) {
            return false;
        }
        ASTHelper::has_directive(directives, "select")
    }

    /// Returns the column list declared by built-in `@select(columns: [...])` if present.
    #[must_use]
    pub fn select_directive_columns(
        directives: &DirectiveList,
        locator: Option<&DirectiveLocator>,
    ) -> Option<Vec<String>> {
        if Self::has_custom_select_override(locator) {
            return None;
        }
        let dir = ASTHelper::find_directive(directives, "select")?;
        extract_columns_arg(dir)
    }

    /// Returns `true` if `type_name` is a GraphQL object type that opts into `@select`
    /// (either on the object itself or on at least one of its fields).
    #[must_use]
    pub fn opts_in(
        schema: &Schema,
        type_name: &str,
        locator: Option<&DirectiveLocator>,
    ) -> bool {
        if Self::has_custom_select_override(locator) {
            return false;
        }
        let Some(ExtendedType::Object(obj)) = schema.types.get(type_name) else {
            return false;
        };
        if obj.directives.has("select") {
            return true;
        }
        obj.fields
            .values()
            .any(|field| ASTHelper::has_directive(&field.directives, "select"))
    }

    /// Returns `true` if ANY object type in `schema` opts into `@select`.
    #[must_use]
    pub fn schema_uses_select(schema: &Schema) -> bool {
        schema.types.iter().any(|(name, ty)| {
            if name.as_str().starts_with("__") {
                return false;
            }
            let ExtendedType::Object(obj) = ty else {
                return false;
            };
            obj.directives.has("select")
                || obj
                    .fields
                    .values()
                    .any(|f| ASTHelper::has_directive(&f.directives, "select"))
        })
    }

    /// Returns `true` if `field` declares its required columns via `@select` or is resolved
    /// by a relation/`@count`/`@aggregate` directive that does not receive the parent via `builder`.
    #[must_use]
    pub fn declares_columns(
        field: &ast::FieldDefinition,
        locator: Option<&DirectiveLocator>,
    ) -> bool {
        if Self::has_select_directive(&field.directives, locator) {
            return true;
        }
        for dir in &field.directives {
            let uses_builder = dir.specified_argument_by_name("builder").is_some();
            if is_resolves_relation_directive(dir.name.as_str()) && !uses_builder {
                return true;
            }
        }
        false
    }

    /// Returns `true` for the 11 ORM relation directives (`@belongsTo` .. `@morphedByMany`).
    #[must_use]
    pub fn is_relation_directive(name: &str) -> bool {
        matches!(
            name,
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
    }

    /// Returns `true` for directives that resolve a field via a relation/aggregate without
    /// reading parent model attributes directly (unless `builder` is specified).
    #[must_use]
    pub fn is_resolves_relation_directive(name: &str) -> bool {
        is_resolves_relation_directive(name)
    }

    /// Returns `true` if the field uses a directive that checks a policy on the root/parent model
    /// (`@canRoot` or `@can(root: true)`).
    #[must_use]
    pub fn checks_policy_on_root(field: &ast::FieldDefinition) -> bool {
        checks_policy_on(&field.directives, "canRoot", "root")
    }

    /// Returns `true` if the field uses a directive that checks a policy on the resolved model
    /// (`@canResolved` or `@can(resolved: true)`).
    #[must_use]
    pub fn checks_policy_on_resolved(field: &ast::FieldDefinition) -> bool {
        checks_policy_on(&field.directives, "canResolved", "resolved")
    }

    /// Resolves the SQL columns needed for a queried root field (`@all`, `@find`, `@first`,
    /// or `@paginate`), returning `None` when:
    /// - the target item type does not opt into `@select`,
    /// - `@select` is overridden by a custom user directive,
    /// - no executable document is available, or
    /// - required columns cannot be determined safely (so the caller keeps `SELECT *`).
    #[cfg(feature = "database")]
    #[must_use]
    pub fn resolve_columns_for_field(
        schema: &Schema,
        doc: Option<&Valid<ExecutableDocument>>,
        root_field: &Field,
        items_path: &[&str],
        model: &dyn ErasedModel,
        variables: &JsonMap<String, JsonValue>,
        custom_select_override: bool,
    ) -> Option<Vec<String>> {
        if custom_select_override {
            return None;
        }
        let doc = doc?;

        let item_type_name = opted_in_items_type(schema, root_field.ty().inner_named_type().as_str(), items_path)?;
        let ExtendedType::Object(item_obj) = schema.types.get(item_type_name)? else {
            return None;
        };

        let mut field_names: Vec<String> = Vec::new();
        let mut seen_fields: HashSet<String> = HashSet::new();
        collect_items_selection_fields(
            schema,
            doc,
            &root_field.selection_set,
            root_field.ty().inner_named_type().as_str(),
            items_path,
            variables,
            &mut field_names,
            &mut seen_fields,
        );

        let mut columns: Vec<String> = Vec::new();
        let mut seen_columns: HashSet<String> = HashSet::new();

        // Always include the model's primary key.
        push_unique_safe_column(&mut columns, &mut seen_columns, model.primary_key())?;

        // Always include type-level @select columns (for policies, events, custom code, etc.).
        if let Some(dir) = item_obj.directives.get("select")
            && let Some(type_cols) = extract_columns_arg(&dir.node)
        {
            for col in type_cols {
                push_unique_safe_column(&mut columns, &mut seen_columns, &col)?;
            }
        }

        // If any field on the type uses `@cache`, always include its `@cacheKey` field columns.
        let type_uses_cache = item_obj
            .fields
            .values()
            .any(|f| ASTHelper::has_directive(&f.directives, "cache"));
        if type_uses_cache
            && let Some((cache_key_gql_field, _)) = find_cache_key_field(schema, item_type_name)
            && seen_fields.insert(cache_key_gql_field.clone())
        {
            field_names.push(cache_key_gql_field);
        }

        for field_name in field_names {
            if field_name == "__typename" {
                continue;
            }
            let field_def = item_obj.fields.get(field_name.as_str())?;
            if !Self::declares_columns(field_def, None) {
                return None;
            }

            if let Some(field_cols) = Self::select_directive_columns(&field_def.directives, None) {
                for col in field_cols {
                    push_unique_safe_column(&mut columns, &mut seen_columns, &col)?;
                }
            }

            for dir in &field_def.directives {
                let dir_name = dir.name.as_str();
                if Self::is_relation_directive(dir_name) {
                    let rel_name = ASTHelper::directive_arg_string(dir, "relation")
                        .unwrap_or_else(|| field_name.clone());
                    for key_col in parent_key_columns(model, &rel_name)? {
                        push_unique_safe_column(&mut columns, &mut seen_columns, &key_col)?;
                    }
                } else if matches!(dir_name, "with" | "withCount" | "withRelation") {
                    let rel_name = ASTHelper::directive_arg_string(dir, "relation")?;
                    for key_col in parent_key_columns(model, &rel_name)? {
                        push_unique_safe_column(&mut columns, &mut seen_columns, &key_col)?;
                    }
                } else if dir_name == "lazyLoad" {
                    let rels = dir.specified_argument_by_name("relations")?.as_list()?;
                    for item in rels {
                        let rel_name = item.as_str()?;
                        for key_col in parent_key_columns(model, rel_name)? {
                            push_unique_safe_column(&mut columns, &mut seen_columns, &key_col)?;
                        }
                    }
                } else if matches!(dir_name, "count" | "aggregate") {
                    // Only relation-scoped @count/@aggregate needs parent key columns;
                    // model-scoped @count/@aggregate queries a whole table.
                    if let Some(rel_name) = ASTHelper::directive_arg_string(dir, "relation") {
                        for key_col in parent_key_columns(model, &rel_name)? {
                            push_unique_safe_column(&mut columns, &mut seen_columns, &key_col)?;
                        }
                    }
                }
            }
        }

        Some(columns)
    }
}

fn extract_columns_arg(dir: &Directive) -> Option<Vec<String>> {
    let val = dir.specified_argument_by_name("columns")?;
    let items = val.as_list()?;
    let mut columns = Vec::with_capacity(items.len());
    for item in items {
        let s = item.as_str()?;
        if !is_safe_column_ident(s) {
            return None;
        }
        columns.push(s.to_owned());
    }
    Some(columns)
}

fn is_resolves_relation_directive(name: &str) -> bool {
    SelectColumns::is_relation_directive(name) || matches!(name, "count" | "aggregate")
}

fn checks_policy_on(directives: &DirectiveList, dedicated_name: &str, can_arg: &str) -> bool {
    directives.iter().any(|dir| {
        if dir.name == dedicated_name {
            return true;
        }
        dir.name == "can"
            && dir
                .specified_argument_by_name(can_arg)
                .is_some_and(|v| matches!(v.as_ref(), ast::Value::Boolean(true)))
    })
}

/// Validates that `ident` is a safe unquoted SQL column identifier (`[A-Za-z_][A-Za-z0-9_]*`).
#[must_use]
pub fn is_safe_column_ident(ident: &str) -> bool {
    let mut chars = ident.bytes();
    let Some(first) = chars.next() else {
        return false;
    };
    (first.is_ascii_alphabetic() || first == b'_')
        && chars.all(|b| b.is_ascii_alphanumeric() || b == b'_')
}

#[cfg(feature = "database")]
fn push_unique_safe_column(
    out: &mut Vec<String>,
    seen: &mut HashSet<String>,
    col: &str,
) -> Option<()> {
    if !is_safe_column_ident(col) {
        return None;
    }
    if seen.insert(col.to_owned()) {
        out.push(col.to_owned());
    }
    Some(())
}

#[cfg(feature = "database")]
fn parent_key_columns(model: &dyn ErasedModel, relation_name: &str) -> Option<Vec<String>> {
    // Nested eager loads like "posts.comments" only load the first segment from the parent.
    let parent_rel = relation_name.split('.').next()?;
    let spec = model.relation_spec(parent_rel)?;
    match spec.kind {
        RelationKind::MorphTo => Some(vec![spec.effective_morph_id(), spec.effective_morph_type()]),
        RelationKind::BelongsTo => Some(vec![spec.effective_belongs_to_fk()]),
        RelationKind::HasOne
        | RelationKind::HasMany
        | RelationKind::MorphOne
        | RelationKind::MorphMany
        | RelationKind::BelongsToMany
        | RelationKind::MorphToMany
        | RelationKind::MorphedByMany
        | RelationKind::HasOneThrough
        | RelationKind::HasManyThrough => {
            Some(vec![spec.effective_local_key(model.primary_key()).to_owned()])
        }
    }
}

#[cfg(feature = "database")]
fn opted_in_items_type<'a>(
    schema: &'a Schema,
    root_named_type: &'a str,
    items_path: &[&str],
) -> Option<&'a str> {
    let mut current = root_named_type;
    for segment in items_path {
        let ExtendedType::Object(obj) = schema.types.get(current)? else {
            return None;
        };
        let field = obj.fields.get(*segment)?;
        current = field.ty.inner_named_type().as_str();
    }
    if SelectColumns::opts_in(schema, current, None) {
        Some(current)
    } else {
        None
    }
}

#[cfg(feature = "database")]
#[allow(clippy::too_many_arguments)]
fn collect_items_selection_fields<'doc>(
    schema: &Schema,
    doc: &'doc Valid<ExecutableDocument>,
    selection_set: &'doc SelectionSet,
    runtime_type: &str,
    items_path: &[&str],
    variables: &JsonMap<String, JsonValue>,
    out: &mut Vec<String>,
    seen: &mut HashSet<String>,
) {
    let mut visited_frags: HashSet<&'doc str> = HashSet::new();
    collect_items_selection_fields_inner(
        schema,
        doc,
        selection_set,
        runtime_type,
        items_path,
        variables,
        out,
        seen,
        &mut visited_frags,
    );
}

#[cfg(feature = "database")]
#[allow(clippy::too_many_arguments)]
fn collect_items_selection_fields_inner<'doc>(
    schema: &Schema,
    doc: &'doc Valid<ExecutableDocument>,
    selection_set: &'doc SelectionSet,
    runtime_type: &str,
    items_path: &[&str],
    variables: &JsonMap<String, JsonValue>,
    out: &mut Vec<String>,
    seen: &mut HashSet<String>,
    visited_frags: &mut HashSet<&'doc str>,
) {
    for selection in &selection_set.selections {
        match selection {
            Selection::Field(field) => {
                if !crate::execution::executor::should_include(&field.directives, variables) {
                    continue;
                }
                if let Some((head, tail)) = items_path.split_first() {
                    if field.name == *head {
                        let next_ty = field.ty().inner_named_type().as_str();
                        collect_items_selection_fields_inner(
                            schema,
                            doc,
                            &field.selection_set,
                            next_ty,
                            tail,
                            variables,
                            out,
                            seen,
                            visited_frags,
                        );
                    }
                } else {
                    let name = field.name.as_str();
                    if seen.insert(name.to_owned()) {
                        out.push(name.to_owned());
                    }
                }
            }
            Selection::InlineFragment(inline) => {
                if !crate::execution::executor::should_include(&inline.directives, variables) {
                    continue;
                }
                if inline.type_condition.as_ref().is_none_or(|cond| {
                    crate::execution::executor::type_matches_condition(
                        schema,
                        runtime_type,
                        cond.as_str(),
                    )
                }) {
                    collect_items_selection_fields_inner(
                        schema,
                        doc,
                        &inline.selection_set,
                        runtime_type,
                        items_path,
                        variables,
                        out,
                        seen,
                        visited_frags,
                    );
                }
            }
            Selection::FragmentSpread(spread) => {
                if !crate::execution::executor::should_include(&spread.directives, variables) {
                    continue;
                }
                let frag_name = spread.fragment_name.as_str();
                if let Some(frag) = doc.fragments.get(frag_name)
                    && crate::execution::executor::type_matches_condition(
                        schema,
                        runtime_type,
                        frag.selection_set.ty.as_str(),
                    )
                    && visited_frags.insert(frag_name)
                {
                    collect_items_selection_fields_inner(
                        schema,
                        doc,
                        &frag.selection_set,
                        runtime_type,
                        items_path,
                        variables,
                        out,
                        seen,
                        visited_frags,
                    );
                    visited_frags.remove(frag_name);
                }
            }
        }
    }
}
