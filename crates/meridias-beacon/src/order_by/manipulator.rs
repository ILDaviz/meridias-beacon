//! `OrderByManipulator`: AST manipulator for `@orderBy`.
//!
//! Generates:
//! - Generic `OrderByClause` (when unrestricted).
//! - `<ParentType><FieldName><ArgName>OrderByClause` (when `columns`, `columnsEnum`, or
//!   `relations` are specified).
//! - `<Prefix>OrderByColumn` (when `columns: [...]` is specified).
//! - `<Prefix><Relation>OrderByRelation` (and optional `<Prefix><Relation>OrderByColumn`)
//!   for each entry in `relations: [...]`, making top-level `column` optional on the clause
//!   type when relations are present.
//!
//! Rewrites placeholder (`_`) or explicit argument types to `[<ClauseType>!]` and persists
//! [`OrderByMetadata`] into `DocumentAST::metadata`.

use std::collections::{BTreeMap, HashSet};
use std::sync::Arc;

use apollo_compiler::ast::{self, Directive};
use apollo_compiler::schema::ExtendedType;
use apollo_compiler::{Name, Node};

use crate::ast::{ASTBuilder, ASTHelper, ArgManipulator, DocumentAST, InputFieldManipulator};
use crate::error::{MeridiasBeaconError, Result};

use super::types::{
    OrderByDirectiveConfig, OrderByMetadata, OrderByRelationConfig, OrderByRelationMetadata,
};

const SORT_ORDER_SDL: &str = r#"
"Directions for ordering a list of records."
enum SortOrder {
    "Sort records in ascending order."
    ASC
    "Sort records in descending order."
    DESC
}
"#;

const AGGREGATE_FUNCTION_SDL: &str = r#"
"Supported SQL aggregate functions for `@aggregate` and `@orderBy`."
enum AggregateFunction {
    "Count matching rows."
    COUNT
    "Sum numeric values in the target column."
    SUM
    "Average numeric values in the target column."
    AVG
    "Minimum value in the target column."
    MIN
    "Maximum value in the target column."
    MAX
}
"#;

const GENERIC_ORDER_BY_CLAUSE_SDL: &str = r#"
"Order by clause for query results."
input OrderByClause {
    "The column that is used for ordering."
    column: String!
    "The direction that is used for ordering."
    order: SortOrder!
}
"#;

/// AST manipulator implementing `@orderBy` type generation and argument rewriting.
#[derive(Debug, Clone, Copy, Default)]
pub struct OrderByManipulator;

impl OrderByManipulator {
    /// Creates a new [`OrderByManipulator`].
    #[must_use]
    pub const fn new() -> Self {
        Self
    }

    /// Registers this manipulator on an [`ASTBuilder`] for `@orderBy` on both
    /// field arguments and input object fields.
    pub fn register_on_builder(self, builder: &mut ASTBuilder) {
        let shared = Arc::new(self);
        builder.register_arg_manipulator("orderBy", Arc::clone(&shared) as Arc<dyn ArgManipulator>);
        builder.register_input_field_manipulator(
            "orderBy",
            shared as Arc<dyn InputFieldManipulator>,
        );
    }

    /// Parses [`OrderByDirectiveConfig`] from an `@orderBy(...)` AST directive.
    pub fn parse_directive_config(dir: &Directive) -> Result<OrderByDirectiveConfig> {
        let columns = extract_optional_string_list(dir, "columns", "@orderBy")?;
        let columns_enum = extract_optional_string(dir, "columnsEnum", "@orderBy")?;

        if columns.is_some() && columns_enum.is_some() {
            return Err(MeridiasBeaconError::directive(
                "@orderBy cannot specify both `columns` and `columnsEnum`.",
            ));
        }
        if let Some(cols) = &columns
            && cols.is_empty()
        {
            return Err(MeridiasBeaconError::directive(
                "@orderBy `columns` list cannot be empty when specified.",
            ));
        }

        let relations = extract_relations(dir)?;

        Ok(OrderByDirectiveConfig {
            columns,
            columns_enum,
            relations,
        })
    }

    /// Transforms a single field argument annotated with `@orderBy`.
    pub fn transform_argument(
        &self,
        document: &mut DocumentAST,
        parent_type: &str,
        field_name: &str,
        arg_name: &str,
    ) -> Result<()> {
        let (dir_opt, is_outer_non_null) = {
            let arg = lookup_field_argument(document, parent_type, field_name, arg_name)?;
            let dir = ASTHelper::find_directive(&arg.directives, "orderBy").cloned();
            let non_null = ASTHelper::is_non_null(&arg.ty);
            (dir, non_null)
        };

        let Some(dir) = dir_opt else {
            return Ok(());
        };

        let prefix = format!(
            "{}{}{}",
            to_pascal_case(parent_type),
            to_pascal_case(field_name),
            to_pascal_case(arg_name)
        );
        let coord = format!("{parent_type}.{field_name}({arg_name}:)");
        let meta_key = format!("order_by.{parent_type}.{field_name}.{arg_name}");

        let clause_type_name =
            self.apply_order_by_transform(document, &dir, &prefix, &coord, &meta_key)?;

        rewrite_argument_type(
            document,
            parent_type,
            field_name,
            arg_name,
            &clause_type_name,
            is_outer_non_null,
        )?;

        Ok(())
    }

    /// Transforms a single input object field annotated with `@orderBy`.
    pub fn transform_input_field(
        &self,
        document: &mut DocumentAST,
        input_type: &str,
        field_name: &str,
    ) -> Result<()> {
        let (dir_opt, is_outer_non_null) = {
            let field = lookup_input_field(document, input_type, field_name)?;
            let dir = ASTHelper::find_directive(&field.directives, "orderBy").cloned();
            let non_null = ASTHelper::is_non_null(&field.ty);
            (dir, non_null)
        };

        let Some(dir) = dir_opt else {
            return Ok(());
        };

        let prefix = format!("{}{}", to_pascal_case(input_type), to_pascal_case(field_name));
        let coord = format!("{input_type}.{field_name}");
        let meta_key = format!("order_by.{input_type}.{field_name}");

        let clause_type_name =
            self.apply_order_by_transform(document, &dir, &prefix, &coord, &meta_key)?;

        rewrite_input_field_type(
            document,
            input_type,
            field_name,
            &clause_type_name,
            is_outer_non_null,
        )?;

        Ok(())
    }

    fn apply_order_by_transform(
        &self,
        document: &mut DocumentAST,
        dir: &Directive,
        prefix: &str,
        coord: &str,
        meta_key: &str,
    ) -> Result<String> {
        let config = Self::parse_directive_config(dir)?;
        ensure_type_sdl(document, "SortOrder", SORT_ORDER_SDL)?;

        if config.is_unrestricted() {
            ensure_type_sdl(document, "OrderByClause", GENERIC_ORDER_BY_CLAUSE_SDL)?;
            let metadata = OrderByMetadata {
                clause_type: "OrderByClause".to_owned(),
                ..OrderByMetadata::default()
            };
            let meta_json = serde_json::to_value(&metadata)?;
            document.metadata.insert(meta_key.to_owned(), meta_json);
            return Ok("OrderByClause".to_owned());
        }

        let clause_type_name = format!("{prefix}OrderByClause");
        let (col_type_name, column_enum, allowed_columns, enum_value_map, uses_custom_enum) =
            resolve_or_generate_column_type(
                document,
                &format!("{prefix}OrderByColumn"),
                config.columns.as_deref(),
                config.columns_enum.as_deref(),
                coord,
            )?;

        let mut relations_meta = BTreeMap::new();
        let mut relation_fields_sdl = String::new();

        if !config.relations.is_empty() {
            ensure_type_sdl(document, "AggregateFunction", AGGREGATE_FUNCTION_SDL)?;

            for rel in &config.relations {
                let rel_pascal = to_pascal_case(&rel.relation);
                let rel_input_name = format!("{prefix}{rel_pascal}OrderByRelation");
                let rel_enum_name = format!("{prefix}{rel_pascal}OrderByColumn");
                let rel_coord = format!("{coord} relation `{}`", rel.relation);

                let (
                    rel_col_type,
                    rel_col_enum,
                    rel_allowed_cols,
                    rel_enum_map,
                    rel_uses_custom_enum,
                ) = resolve_or_generate_column_type(
                    document,
                    &rel_enum_name,
                    rel.columns.as_deref(),
                    rel.columns_enum.as_deref(),
                    &rel_coord,
                )?;

                let rel_input_sdl = format!(
                    "\"Order by relation `{}`.\"\ninput {rel_input_name} {{\n    \"Optional aggregate function (`COUNT`, `SUM`, `AVG`, `MIN`, `MAX`) over the relation.\"\n    aggregate: AggregateFunction\n    \"Column on `{}` to sort or aggregate by.\"\n    column: {rel_col_type}\n}}",
                    rel.relation, rel.relation
                );
                ensure_type_sdl(document, &rel_input_name, &rel_input_sdl)?;

                relation_fields_sdl.push_str(&format!(
                    "\n    \"Order by `{}`.\"\n    {}: {rel_input_name}",
                    rel.relation, rel.relation
                ));

                relations_meta.insert(
                    rel.relation.clone(),
                    OrderByRelationMetadata {
                        relation: rel.relation.clone(),
                        input_type: rel_input_name,
                        column_enum: rel_col_enum,
                        allowed_columns: rel_allowed_cols,
                        enum_value_map: rel_enum_map,
                        uses_custom_enum: rel_uses_custom_enum,
                    },
                );
            }
        }

        // Top-level `column` is required when there are no relations, and optional when relations are present
        // so clients can order by either a column OR a relation column / aggregate.
        let column_field_type = if config.relations.is_empty() {
            format!("{col_type_name}!")
        } else {
            col_type_name
        };

        let clause_sdl = format!(
            "\"Order by clause for `{coord}`.\"\ninput {clause_type_name} {{\n    \"The column that is used for ordering.\"\n    column: {column_field_type}\n    \"The direction that is used for ordering.\"\n    order: SortOrder!{relation_fields_sdl}\n}}"
        );
        ensure_type_sdl(document, &clause_type_name, &clause_sdl)?;

        let metadata = OrderByMetadata {
            clause_type: clause_type_name.clone(),
            column_enum,
            allowed_columns,
            enum_value_map,
            uses_custom_enum,
            relations: relations_meta,
        };
        let meta_json = serde_json::to_value(&metadata)?;
        document.metadata.insert(meta_key.to_owned(), meta_json.clone());
        document
            .metadata
            .insert(format!("order_by.type.{clause_type_name}"), meta_json);

        Ok(clause_type_name)
    }
}

impl ArgManipulator for OrderByManipulator {
    fn manipulate_argument(
        &self,
        document: &mut DocumentAST,
        parent_type: &str,
        field_name: &str,
        arg_name: &str,
    ) -> Result<()> {
        self.transform_argument(document, parent_type, field_name, arg_name)
    }
}

impl InputFieldManipulator for OrderByManipulator {
    fn manipulate_input_field(
        &self,
        document: &mut DocumentAST,
        input_type: &str,
        field_name: &str,
    ) -> Result<()> {
        self.transform_input_field(document, input_type, field_name)
    }
}

type ResolvedColumnType = (
    String,
    Option<String>,
    Option<Vec<String>>,
    BTreeMap<String, String>,
    bool,
);

fn resolve_or_generate_column_type(
    document: &mut DocumentAST,
    generated_enum_name: &str,
    columns: Option<&[String]>,
    columns_enum: Option<&str>,
    coord: &str,
) -> Result<ResolvedColumnType> {
    if let Some(cols) = columns {
        let mut enum_members_sdl = String::new();
        let mut enum_value_map = BTreeMap::new();
        let mut seen_members = HashSet::new();
        let mut allowed = Vec::with_capacity(cols.len());

        for col in cols {
            let member = column_to_enum_member(col);
            validate_graphql_name(&member, coord)?;
            if !seen_members.insert(member.clone()) {
                return Err(MeridiasBeaconError::directive(format!(
                    "@orderBy on `{coord}` generated duplicate enum member `{member}` for column `{col}`."
                )));
            }
            let escaped = escape_graphql_string(col);
            enum_members_sdl.push_str(&format!("\n    {member} @enum(value: \"{escaped}\")"));
            enum_value_map.insert(member, col.clone());
            allowed.push(col.clone());
        }

        let enum_sdl = format!(
            "\"Allowed orderBy columns for `{coord}`.\"\nenum {generated_enum_name} {{{enum_members_sdl}\n}}"
        );
        ensure_type_sdl(document, generated_enum_name, &enum_sdl)?;

        return Ok((
            generated_enum_name.to_owned(),
            Some(generated_enum_name.to_owned()),
            Some(allowed),
            enum_value_map,
            false,
        ));
    }

    if let Some(enum_name) = columns_enum {
        let ty = document.schema().types.get(enum_name).ok_or_else(|| {
            MeridiasBeaconError::definition(format!(
                "@orderBy on `{coord}` references unknown columnsEnum `{enum_name}`."
            ))
        })?;
        let ExtendedType::Enum(enum_def) = ty else {
            return Err(MeridiasBeaconError::definition(format!(
                "@orderBy on `{coord}` expects `columnsEnum: \"{enum_name}\"` to reference a GraphQL enum type."
            )));
        };

        let mut enum_value_map = BTreeMap::new();
        let mut allowed = Vec::with_capacity(enum_def.values.len());
        for (member_name, member_def) in &enum_def.values {
            let internal = ASTHelper::find_directive(&member_def.directives, "enum")
                .and_then(|d| ASTHelper::directive_arg_string(d, "value"))
                .unwrap_or_else(|| member_name.as_str().to_owned());
            enum_value_map.insert(member_name.as_str().to_owned(), internal.clone());
            allowed.push(internal);
        }

        return Ok((
            enum_name.to_owned(),
            Some(enum_name.to_owned()),
            Some(allowed),
            enum_value_map,
            true,
        ));
    }

    Ok(("String".to_owned(), None, None, BTreeMap::new(), false))
}

fn extract_relations(dir: &Directive) -> Result<Vec<OrderByRelationConfig>> {
    let Some(val) = dir.specified_argument_by_name("relations") else {
        return Ok(Vec::new());
    };

    let items: Vec<&Node<ast::Value>> = match val.as_ref() {
        ast::Value::Null => return Ok(Vec::new()),
        ast::Value::List(list) => list.iter().collect(),
        ast::Value::Object(_) => vec![val],
        other => {
            return Err(MeridiasBeaconError::directive(format!(
                "@orderBy `relations` expects a list of OrderByRelation objects, got {other:?}."
            )));
        }
    };

    let mut out = Vec::with_capacity(items.len());
    let mut seen = HashSet::new();

    for item in items {
        let ast::Value::Object(entries) = item.as_ref() else {
            return Err(MeridiasBeaconError::directive(
                "@orderBy `relations` elements must be OrderByRelation input objects.",
            ));
        };

        let mut relation_name: Option<String> = None;
        let mut columns: Option<Vec<String>> = None;
        let mut columns_enum: Option<String> = None;

        for (key, value) in entries {
            match key.as_str() {
                "relation" => {
                    let s = value.as_str().ok_or_else(|| {
                        MeridiasBeaconError::directive(
                            "@orderBy `OrderByRelation.relation` must be a non-empty String.",
                        )
                    })?;
                    if s.trim().is_empty() {
                        return Err(MeridiasBeaconError::directive(
                            "@orderBy `OrderByRelation.relation` cannot be empty.",
                        ));
                    }
                    relation_name = Some(s.to_owned());
                }
                "columns" => match value.as_ref() {
                    ast::Value::Null => {}
                    ast::Value::List(list) => {
                        let mut cols = Vec::with_capacity(list.len());
                        for el in list {
                            let s = el.as_str().ok_or_else(|| {
                                MeridiasBeaconError::directive(
                                    "@orderBy `OrderByRelation.columns` items must be strings.",
                                )
                            })?;
                            if s.trim().is_empty() {
                                return Err(MeridiasBeaconError::directive(
                                    "@orderBy `OrderByRelation.columns` cannot contain empty strings.",
                                ));
                            }
                            cols.push(s.to_owned());
                        }
                        columns = Some(cols);
                    }
                    ast::Value::String(s) => {
                        if s.trim().is_empty() {
                            return Err(MeridiasBeaconError::directive(
                                "@orderBy `OrderByRelation.columns` cannot contain empty strings.",
                            ));
                        }
                        columns = Some(vec![s.clone()]);
                    }
                    other => {
                        return Err(MeridiasBeaconError::directive(format!(
                            "@orderBy `OrderByRelation.columns` expects `[String!]`, got {other:?}."
                        )));
                    }
                },
                "columnsEnum" => match value.as_ref() {
                    ast::Value::Null => {}
                    ast::Value::String(s) => {
                        if s.trim().is_empty() {
                            return Err(MeridiasBeaconError::directive(
                                "@orderBy `OrderByRelation.columnsEnum` cannot be empty.",
                            ));
                        }
                        columns_enum = Some(s.clone());
                    }
                    other => {
                        return Err(MeridiasBeaconError::directive(format!(
                            "@orderBy `OrderByRelation.columnsEnum` expects a String, got {other:?}."
                        )));
                    }
                },
                other => {
                    return Err(MeridiasBeaconError::directive(format!(
                        "Unknown field `{other}` in `@orderBy` OrderByRelation input."
                    )));
                }
            }
        }

        let relation = relation_name.ok_or_else(|| {
            MeridiasBeaconError::directive(
                "@orderBy `OrderByRelation` requires a non-empty `relation` field.",
            )
        })?;
        validate_graphql_name(&relation, "@orderBy relation")?;

        if !seen.insert(relation.clone()) {
            return Err(MeridiasBeaconError::directive(format!(
                "@orderBy specifies duplicate relation `{relation}`."
            )));
        }

        if columns.is_some() && columns_enum.is_some() {
            return Err(MeridiasBeaconError::directive(format!(
                "@orderBy relation `{relation}` cannot specify both `columns` and `columnsEnum`."
            )));
        }
        if let Some(cols) = &columns
            && cols.is_empty()
        {
            return Err(MeridiasBeaconError::directive(format!(
                "@orderBy relation `{relation}` `columns` list cannot be empty when specified."
            )));
        }

        out.push(OrderByRelationConfig {
            relation,
            columns,
            columns_enum,
        });
    }

    Ok(out)
}

fn extract_optional_string(
    dir: &Directive,
    arg_name: &str,
    directive_label: &str,
) -> Result<Option<String>> {
    let Some(val) = dir.specified_argument_by_name(arg_name) else {
        return Ok(None);
    };
    match val.as_ref() {
        ast::Value::Null => Ok(None),
        ast::Value::String(s) => {
            if s.trim().is_empty() {
                return Err(MeridiasBeaconError::directive(format!(
                    "{directive_label} `{arg_name}` cannot be empty."
                )));
            }
            Ok(Some(s.clone()))
        }
        other => Err(MeridiasBeaconError::directive(format!(
            "{directive_label} `{arg_name}` expects a String, got {other:?}."
        ))),
    }
}

fn extract_optional_string_list(
    dir: &Directive,
    arg_name: &str,
    directive_label: &str,
) -> Result<Option<Vec<String>>> {
    let Some(val) = dir.specified_argument_by_name(arg_name) else {
        return Ok(None);
    };
    match val.as_ref() {
        ast::Value::Null => Ok(None),
        ast::Value::List(items) => {
            let mut out = Vec::with_capacity(items.len());
            for item in items {
                let s = item.as_str().ok_or_else(|| {
                    MeridiasBeaconError::directive(format!(
                        "{directive_label} `{arg_name}` items must be strings."
                    ))
                })?;
                if s.trim().is_empty() {
                    return Err(MeridiasBeaconError::directive(format!(
                        "{directive_label} `{arg_name}` cannot contain empty strings."
                    )));
                }
                out.push(s.to_owned());
            }
            Ok(Some(out))
        }
        ast::Value::String(s) => {
            if s.trim().is_empty() {
                return Err(MeridiasBeaconError::directive(format!(
                    "{directive_label} `{arg_name}` cannot contain empty strings."
                )));
            }
            Ok(Some(vec![s.clone()]))
        }
        other => Err(MeridiasBeaconError::directive(format!(
            "{directive_label} `{arg_name}` expects `[String!]`, got {other:?}."
        ))),
    }
}

fn lookup_field_argument<'a>(
    document: &'a DocumentAST,
    parent_type: &str,
    field_name: &str,
    arg_name: &str,
) -> Result<&'a Node<ast::InputValueDefinition>> {
    let ty = document.schema().types.get(parent_type).ok_or_else(|| {
        MeridiasBeaconError::definition(format!("OrderByManipulator: type `{parent_type}` not found."))
    })?;
    let field = match ty {
        ExtendedType::Object(obj) => obj.fields.get(field_name).map(|f| &f.node),
        ExtendedType::Interface(iface) => iface.fields.get(field_name).map(|f| &f.node),
        _ => None,
    }
    .ok_or_else(|| {
        MeridiasBeaconError::definition(format!(
            "OrderByManipulator: field `{parent_type}.{field_name}` not found."
        ))
    })?;

    field
        .arguments
        .iter()
        .find(|arg| arg.name == arg_name)
        .ok_or_else(|| {
            MeridiasBeaconError::definition(format!(
                "OrderByManipulator: argument `{parent_type}.{field_name}({arg_name}:)` not found."
            ))
        })
}

fn lookup_input_field<'a>(
    document: &'a DocumentAST,
    input_type: &str,
    field_name: &str,
) -> Result<&'a Node<ast::InputValueDefinition>> {
    let ty = document.schema().types.get(input_type).ok_or_else(|| {
        MeridiasBeaconError::definition(format!(
            "OrderByManipulator: input type `{input_type}` not found."
        ))
    })?;
    let ExtendedType::InputObject(input) = ty else {
        return Err(MeridiasBeaconError::definition(format!(
            "OrderByManipulator: type `{input_type}` is not an InputObject."
        )));
    };
    input
        .fields
        .get(field_name)
        .map(|f| &f.node)
        .ok_or_else(|| {
            MeridiasBeaconError::definition(format!(
                "OrderByManipulator: input field `{input_type}.{field_name}` not found."
            ))
        })
}

fn rewrite_argument_type(
    document: &mut DocumentAST,
    parent_type: &str,
    field_name: &str,
    arg_name: &str,
    clause_type_name: &str,
    is_outer_non_null: bool,
) -> Result<()> {
    let new_ty = build_clause_list_type(clause_type_name, is_outer_non_null)?;

    let ty = document
        .schema_mut()
        .types
        .get_mut(parent_type)
        .ok_or_else(|| {
            MeridiasBeaconError::definition(format!("OrderByManipulator: type `{parent_type}` not found."))
        })?;

    let fields = match ty {
        ExtendedType::Object(obj) => &mut obj.make_mut().fields,
        ExtendedType::Interface(iface) => &mut iface.make_mut().fields,
        _ => {
            return Err(MeridiasBeaconError::definition(format!(
                "OrderByManipulator: type `{parent_type}` has no fields."
            )));
        }
    };

    let field_comp = fields.get_mut(field_name).ok_or_else(|| {
        MeridiasBeaconError::definition(format!(
            "OrderByManipulator: field `{parent_type}.{field_name}` not found."
        ))
    })?;

    let args = &mut field_comp.node.make_mut().arguments;
    let arg_node = args
        .iter_mut()
        .find(|a| a.name == arg_name)
        .ok_or_else(|| {
            MeridiasBeaconError::definition(format!(
                "OrderByManipulator: argument `{parent_type}.{field_name}({arg_name}:)` not found."
            ))
        })?;
    arg_node.make_mut().ty = Node::new(new_ty);
    Ok(())
}

fn rewrite_input_field_type(
    document: &mut DocumentAST,
    input_type: &str,
    field_name: &str,
    clause_type_name: &str,
    is_outer_non_null: bool,
) -> Result<()> {
    let new_ty = build_clause_list_type(clause_type_name, is_outer_non_null)?;

    let ty = document
        .schema_mut()
        .types
        .get_mut(input_type)
        .ok_or_else(|| {
            MeridiasBeaconError::definition(format!(
                "OrderByManipulator: input type `{input_type}` not found."
            ))
        })?;
    let ExtendedType::InputObject(input) = ty else {
        return Err(MeridiasBeaconError::definition(format!(
            "OrderByManipulator: type `{input_type}` is not an InputObject."
        )));
    };
    let field_comp = input.make_mut().fields.get_mut(field_name).ok_or_else(|| {
        MeridiasBeaconError::definition(format!(
            "OrderByManipulator: input field `{input_type}.{field_name}` not found."
        ))
    })?;
    field_comp.node.make_mut().ty = Node::new(new_ty);
    Ok(())
}

fn build_clause_list_type(clause_type_name: &str, is_outer_non_null: bool) -> Result<ast::Type> {
    let name = Name::new(clause_type_name).map_err(|err| {
        MeridiasBeaconError::definition(format!(
            "Invalid GraphQL type name `{clause_type_name}`: {err}"
        ))
    })?;
    let inner = ast::Type::NonNullNamed(name);
    if is_outer_non_null {
        Ok(ast::Type::NonNullList(Box::new(inner)))
    } else {
        Ok(ast::Type::List(Box::new(inner)))
    }
}

fn ensure_type_sdl(document: &mut DocumentAST, type_name: &str, sdl: &str) -> Result<()> {
    if document.schema().types.contains_key(type_name) {
        return Ok(());
    }
    document.apply_extension_sdl(sdl)
}

fn validate_graphql_name(name: &str, coord: &str) -> Result<()> {
    Name::new(name).map_err(|err| {
        MeridiasBeaconError::directive(format!(
            "Invalid GraphQL identifier `{name}` in @orderBy on `{coord}`: {err}"
        ))
    })?;
    Ok(())
}

fn escape_graphql_string(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for ch in raw.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            other => out.push(other),
        }
    }
    out
}

/// Converts a GraphQL identifier or `snake_case` / `camelCase` name into `PascalCase`.
pub(crate) fn to_pascal_case(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for segment in input.split(['_', '-']) {
        if segment.is_empty() {
            continue;
        }
        let mut chars = segment.chars();
        if let Some(first) = chars.next() {
            for uc in first.to_uppercase() {
                out.push(uc);
            }
            out.push_str(chars.as_str());
        }
    }
    out
}

/// Converts a column name into a `SCREAMING_SNAKE_CASE` GraphQL enum member name.
pub(crate) fn column_to_enum_member(col: &str) -> String {
    let has_lower = col.chars().any(char::is_lowercase);
    let has_upper = col.chars().any(char::is_uppercase);
    if has_lower && has_upper {
        let mut out = String::with_capacity(col.len() + 4);
        let mut prev_lower_or_digit = false;
        for ch in col.chars() {
            if ch.is_uppercase() && prev_lower_or_digit && !out.ends_with('_') {
                out.push('_');
            }
            for uc in ch.to_uppercase() {
                out.push(uc);
            }
            prev_lower_or_digit = ch.is_lowercase() || ch.is_ascii_digit();
        }
        out
    } else {
        col.to_ascii_uppercase()
    }
}
