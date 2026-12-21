//! AST manipulators for `@whereConditions`, `@whereHasConditions`, and
//! `@whereDoesntHaveConditions`.
//!
//! Generates typed `WhereConditions` / `WhereHasConditions` /
//! `WhereDoesntHaveConditions` input types, `WhereConditionsRelation` input types,
//! and restricted `<Prefix>Column` enums when `columns: [...]` is provided, and
//! rewrites placeholder argument types (such as `where: _ @whereConditions(...)`).

use std::sync::Arc;

use apollo_compiler::ast;
use apollo_compiler::schema::ExtendedType;
use apollo_compiler::{Name, Node};
use serde_json::json;

use crate::ast::{ASTBuilder, ArgManipulator, DocumentAST, InputFieldManipulator};
use crate::error::{MeridiasBeaconError, Result};

use super::operator::{Operator, SQLOperator};
use super::types::{
    WhereConditionsDirectiveConfig, column_to_enum_member, infer_doesnt_have_relation,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum WhereInputVariant {
    Conditions,
    Has,
    DoesntHave,
}

impl WhereInputVariant {
    const fn directive_name(self) -> &'static str {
        match self {
            Self::Conditions => "whereConditions",
            Self::Has => "whereHasConditions",
            Self::DoesntHave => "whereDoesntHaveConditions",
        }
    }

    const fn input_suffix(self) -> &'static str {
        match self {
            Self::Conditions => "WhereConditions",
            Self::Has => "WhereHasConditions",
            Self::DoesntHave => "WhereDoesntHaveConditions",
        }
    }

    fn resolve_relation(self, config: &WhereConditionsDirectiveConfig, fallback: &str) -> Option<String> {
        match self {
            Self::Conditions => None,
            Self::Has => Some(config.relation.as_deref().unwrap_or(fallback).to_owned()),
            Self::DoesntHave => Some(
                config
                    .relation
                    .as_deref()
                    .map_or_else(|| infer_doesnt_have_relation(fallback), str::to_owned),
            ),
        }
    }
}

/// AST manipulator implementing `nuwave/lighthouse`'s `@whereConditions`.
#[derive(Debug, Clone)]
pub struct WhereConditionsManipulator {
    operator: Arc<dyn Operator>,
}

impl Default for WhereConditionsManipulator {
    fn default() -> Self {
        Self::new()
    }
}

impl WhereConditionsManipulator {
    /// Creates a [`WhereConditionsManipulator`] using the default [`SQLOperator`].
    #[must_use]
    pub fn new() -> Self {
        Self {
            operator: Arc::new(SQLOperator),
        }
    }

    /// Creates a [`WhereConditionsManipulator`] backed by a custom [`Operator`].
    #[must_use]
    pub fn with_operator(operator: Arc<dyn Operator>) -> Self {
        Self { operator }
    }

    /// Registers this manipulator on `builder` for `@whereConditions` (both field
    /// arguments and input object fields).
    pub fn register_on_builder(self, builder: &mut ASTBuilder) {
        let arg_m: Arc<dyn ArgManipulator> = Arc::new(self.clone());
        let input_m: Arc<dyn InputFieldManipulator> = Arc::new(self);
        builder.register_arg_manipulator("whereConditions", arg_m);
        builder.register_input_field_manipulator("whereConditions", input_m);
    }

    /// Transforms an argument on `parent_type.field_name` annotated with `@whereConditions`.
    pub fn transform_arg(
        &self,
        document: &mut DocumentAST,
        parent_type: &str,
        field_name: &str,
        arg_name: &str,
    ) -> Result<()> {
        let Some((directive, orig_ty)) =
            lookup_field_arg_directive(document, parent_type, field_name, arg_name, "whereConditions")
        else {
            return Ok(());
        };

        let config = WhereConditionsDirectiveConfig::from_directive(&directive, Some(document.schema()))?;
        let prefix = format!(
            "{}{}{}",
            pascal_case(parent_type),
            pascal_case(field_name),
            pascal_case(arg_name)
        );
        let (input_type_name, column_enum_name) = ensure_where_conditions_types(
            document,
            self.operator.as_ref(),
            &config,
            &prefix,
            WhereInputVariant::Conditions,
        )?;

        let new_ty = rewrite_placeholder_type(&orig_ty, &input_type_name);
        set_field_arg_type(document, parent_type, field_name, arg_name, new_ty)?;

        record_metadata(
            document,
            &format!("whereConditions:{parent_type}.{field_name}.{arg_name}"),
            &input_type_name,
            column_enum_name.as_deref(),
            &config,
            None,
        );

        Ok(())
    }

    /// Transforms an input field on `input_type.field_name` annotated with `@whereConditions`.
    pub fn transform_input_field(
        &self,
        document: &mut DocumentAST,
        input_type: &str,
        field_name: &str,
    ) -> Result<()> {
        let Some((directive, orig_ty)) =
            lookup_input_field_directive(document, input_type, field_name, "whereConditions")
        else {
            return Ok(());
        };

        let config = WhereConditionsDirectiveConfig::from_directive(&directive, Some(document.schema()))?;
        let prefix = format!("{}{}", pascal_case(input_type), pascal_case(field_name));
        let (input_type_name, column_enum_name) = ensure_where_conditions_types(
            document,
            self.operator.as_ref(),
            &config,
            &prefix,
            WhereInputVariant::Conditions,
        )?;

        let new_ty = rewrite_placeholder_type(&orig_ty, &input_type_name);
        set_input_field_type(document, input_type, field_name, new_ty)?;

        record_metadata(
            document,
            &format!("whereConditions:{input_type}.{field_name}"),
            &input_type_name,
            column_enum_name.as_deref(),
            &config,
            None,
        );

        Ok(())
    }
}

impl ArgManipulator for WhereConditionsManipulator {
    fn manipulate_argument(
        &self,
        document: &mut DocumentAST,
        parent_type: &str,
        field_name: &str,
        arg_name: &str,
    ) -> Result<()> {
        self.transform_arg(document, parent_type, field_name, arg_name)
    }
}

impl InputFieldManipulator for WhereConditionsManipulator {
    fn manipulate_input_field(
        &self,
        document: &mut DocumentAST,
        input_type: &str,
        field_name: &str,
    ) -> Result<()> {
        self.transform_input_field(document, input_type, field_name)
    }
}

/// AST manipulator implementing `nuwave/lighthouse`'s `@whereHasConditions`.
#[derive(Debug, Clone)]
pub struct WhereHasConditionsManipulator {
    operator: Arc<dyn Operator>,
}

impl Default for WhereHasConditionsManipulator {
    fn default() -> Self {
        Self::new()
    }
}

impl WhereHasConditionsManipulator {
    /// Creates a [`WhereHasConditionsManipulator`] using the default [`SQLOperator`].
    #[must_use]
    pub fn new() -> Self {
        Self {
            operator: Arc::new(SQLOperator),
        }
    }

    /// Creates a [`WhereHasConditionsManipulator`] backed by a custom [`Operator`].
    #[must_use]
    pub fn with_operator(operator: Arc<dyn Operator>) -> Self {
        Self { operator }
    }

    /// Registers this manipulator on `builder` for `@whereHasConditions`.
    pub fn register_on_builder(self, builder: &mut ASTBuilder) {
        let arg_m: Arc<dyn ArgManipulator> = Arc::new(self.clone());
        let input_m: Arc<dyn InputFieldManipulator> = Arc::new(self);
        builder.register_arg_manipulator("whereHasConditions", arg_m);
        builder.register_input_field_manipulator("whereHasConditions", input_m);
    }

    /// Transforms an argument on `parent_type.field_name` annotated with `@whereHasConditions`.
    pub fn transform_arg(
        &self,
        document: &mut DocumentAST,
        parent_type: &str,
        field_name: &str,
        arg_name: &str,
    ) -> Result<()> {
        transform_has_arg(
            self.operator.as_ref(),
            document,
            parent_type,
            field_name,
            arg_name,
            WhereInputVariant::Has,
        )
    }

    /// Transforms an input field on `input_type.field_name` annotated with `@whereHasConditions`.
    pub fn transform_input_field(
        &self,
        document: &mut DocumentAST,
        input_type: &str,
        field_name: &str,
    ) -> Result<()> {
        transform_has_input_field(
            self.operator.as_ref(),
            document,
            input_type,
            field_name,
            WhereInputVariant::Has,
        )
    }
}

impl ArgManipulator for WhereHasConditionsManipulator {
    fn manipulate_argument(
        &self,
        document: &mut DocumentAST,
        parent_type: &str,
        field_name: &str,
        arg_name: &str,
    ) -> Result<()> {
        self.transform_arg(document, parent_type, field_name, arg_name)
    }
}

impl InputFieldManipulator for WhereHasConditionsManipulator {
    fn manipulate_input_field(
        &self,
        document: &mut DocumentAST,
        input_type: &str,
        field_name: &str,
    ) -> Result<()> {
        self.transform_input_field(document, input_type, field_name)
    }
}

/// AST manipulator implementing `nuwave/lighthouse`'s `@whereDoesntHaveConditions`.
#[derive(Debug, Clone)]
pub struct WhereDoesntHaveConditionsManipulator {
    operator: Arc<dyn Operator>,
}

impl Default for WhereDoesntHaveConditionsManipulator {
    fn default() -> Self {
        Self::new()
    }
}

impl WhereDoesntHaveConditionsManipulator {
    /// Creates a [`WhereDoesntHaveConditionsManipulator`] using the default [`SQLOperator`].
    #[must_use]
    pub fn new() -> Self {
        Self {
            operator: Arc::new(SQLOperator),
        }
    }

    /// Creates a [`WhereDoesntHaveConditionsManipulator`] backed by a custom [`Operator`].
    #[must_use]
    pub fn with_operator(operator: Arc<dyn Operator>) -> Self {
        Self { operator }
    }

    /// Registers this manipulator on `builder` for `@whereDoesntHaveConditions`.
    pub fn register_on_builder(self, builder: &mut ASTBuilder) {
        let arg_m: Arc<dyn ArgManipulator> = Arc::new(self.clone());
        let input_m: Arc<dyn InputFieldManipulator> = Arc::new(self);
        builder.register_arg_manipulator("whereDoesntHaveConditions", arg_m);
        builder.register_input_field_manipulator("whereDoesntHaveConditions", input_m);
    }

    /// Transforms an argument on `parent_type.field_name` annotated with
    /// `@whereDoesntHaveConditions`.
    pub fn transform_arg(
        &self,
        document: &mut DocumentAST,
        parent_type: &str,
        field_name: &str,
        arg_name: &str,
    ) -> Result<()> {
        transform_has_arg(
            self.operator.as_ref(),
            document,
            parent_type,
            field_name,
            arg_name,
            WhereInputVariant::DoesntHave,
        )
    }

    /// Transforms an input field on `input_type.field_name` annotated with
    /// `@whereDoesntHaveConditions`.
    pub fn transform_input_field(
        &self,
        document: &mut DocumentAST,
        input_type: &str,
        field_name: &str,
    ) -> Result<()> {
        transform_has_input_field(
            self.operator.as_ref(),
            document,
            input_type,
            field_name,
            WhereInputVariant::DoesntHave,
        )
    }
}

impl ArgManipulator for WhereDoesntHaveConditionsManipulator {
    fn manipulate_argument(
        &self,
        document: &mut DocumentAST,
        parent_type: &str,
        field_name: &str,
        arg_name: &str,
    ) -> Result<()> {
        self.transform_arg(document, parent_type, field_name, arg_name)
    }
}

impl InputFieldManipulator for WhereDoesntHaveConditionsManipulator {
    fn manipulate_input_field(
        &self,
        document: &mut DocumentAST,
        input_type: &str,
        field_name: &str,
    ) -> Result<()> {
        self.transform_input_field(document, input_type, field_name)
    }
}

fn transform_has_arg(
    operator: &dyn Operator,
    document: &mut DocumentAST,
    parent_type: &str,
    field_name: &str,
    arg_name: &str,
    variant: WhereInputVariant,
) -> Result<()> {
    let dir_name = variant.directive_name();
    let Some((directive, orig_ty)) =
        lookup_field_arg_directive(document, parent_type, field_name, arg_name, dir_name)
    else {
        return Ok(());
    };

    let config = WhereConditionsDirectiveConfig::from_directive(&directive, Some(document.schema()))?;
    let prefix = format!(
        "{}{}{}",
        pascal_case(parent_type),
        pascal_case(field_name),
        pascal_case(arg_name)
    );
    let (input_type_name, column_enum_name) =
        ensure_where_conditions_types(document, operator, &config, &prefix, variant)?;

    let new_ty = rewrite_placeholder_type(&orig_ty, &input_type_name);
    set_field_arg_type(document, parent_type, field_name, arg_name, new_ty)?;

    let relation = variant.resolve_relation(&config, arg_name);
    record_metadata(
        document,
        &format!("{dir_name}:{parent_type}.{field_name}.{arg_name}"),
        &input_type_name,
        column_enum_name.as_deref(),
        &config,
        relation.as_deref(),
    );

    Ok(())
}

fn transform_has_input_field(
    operator: &dyn Operator,
    document: &mut DocumentAST,
    input_type: &str,
    field_name: &str,
    variant: WhereInputVariant,
) -> Result<()> {
    let dir_name = variant.directive_name();
    let Some((directive, orig_ty)) =
        lookup_input_field_directive(document, input_type, field_name, dir_name)
    else {
        return Ok(());
    };

    let config = WhereConditionsDirectiveConfig::from_directive(&directive, Some(document.schema()))?;
    let prefix = format!("{}{}", pascal_case(input_type), pascal_case(field_name));
    let (input_type_name, column_enum_name) =
        ensure_where_conditions_types(document, operator, &config, &prefix, variant)?;

    let new_ty = rewrite_placeholder_type(&orig_ty, &input_type_name);
    set_input_field_type(document, input_type, field_name, new_ty)?;

    let relation = variant.resolve_relation(&config, field_name);
    record_metadata(
        document,
        &format!("{dir_name}:{input_type}.{field_name}"),
        &input_type_name,
        column_enum_name.as_deref(),
        &config,
        relation.as_deref(),
    );

    Ok(())
}

fn ensure_where_conditions_types(
    document: &mut DocumentAST,
    operator: &dyn Operator,
    config: &WhereConditionsDirectiveConfig,
    prefix: &str,
    variant: WhereInputVariant,
) -> Result<(String, Option<String>)> {
    let op_enum = operator.enum_name();
    let default_op = operator.default_operator();

    // Ensure operator enum exists in schema (e.g. custom Operator enum).
    if !document.schema().types.contains_key(op_enum) {
        document.apply_extension_sdl(operator.enum_definition())?;
    }

    // Always ensure the unrestricted `WhereConditions` & `WhereConditionsRelation` exist
    // because nested `HAS.condition` references `WhereConditions`.
    ensure_generic_where_conditions(document, op_enum, default_op)?;

    let (column_type, generated_enum) = if let Some(columns) = &config.columns {
        let enum_name = format!("{prefix}Column");
        if !document.schema().types.contains_key(enum_name.as_str()) {
            let mut sdl = format!("enum {enum_name} {{\n");
            for col_name in columns {
                let member = column_to_enum_member(col_name);
                let escaped = col_name.replace('\\', "\\\\").replace('"', "\\\"");
                sdl.push_str(&format!("    {member} @enum(value: \"{escaped}\")\n"));
            }
            sdl.push('}');
            document.apply_extension_sdl(&sdl)?;
        }
        (enum_name.clone(), Some(enum_name))
    } else if let Some(enum_name) = &config.columns_enum {
        if !matches!(
            document.schema().types.get(enum_name.as_str()),
            Some(ExtendedType::Enum(_))
        ) {
            return Err(MeridiasBeaconError::definition(format!(
                "`columnsEnum` `{enum_name}` does not exist or is not an enum in the schema."
            )));
        }
        (enum_name.clone(), Some(enum_name.clone()))
    } else {
        ("String".to_owned(), None)
    };

    let (input_name, relation_input_name) = if config.is_restricted() {
        let input_name = format!("{prefix}{}", variant.input_suffix());
        let relation_input_name = format!("{input_name}Relation");
        (input_name, relation_input_name)
    } else {
        (
            variant.input_suffix().to_owned(),
            "WhereConditionsRelation".to_owned(),
        )
    };

    if !document
        .schema()
        .types
        .contains_key(relation_input_name.as_str())
    {
        let rel_sdl = format!(
            r#"
"Dynamic HAS conditions for WHERE queries."
input {relation_input_name} {{
    "The relation that is checked."
    relation: String!
    "The comparison operator to test against the amount."
    operator: SQLOperator = GTE
    "The amount to test."
    amount: Int = 1
    "Additional condition logic."
    condition: WhereConditions
}}
"#
        );
        document.apply_extension_sdl(&rel_sdl)?;
    }

    if !document.schema().types.contains_key(input_name.as_str()) {
        let extra_has_fields = if variant == WhereInputVariant::Has {
            format!(
                "    \"The amount of related records to test (used with `@whereHasConditions`).\"\n    amount: Int\n    \"Nested condition tree applied to the related model.\"\n    condition: {input_name}\n"
            )
        } else {
            String::new()
        };

        let input_sdl = format!(
            r#"
"Dynamic WHERE conditions for queries."
input {input_name} {{
    "The column that is used for the condition."
    column: {column_type}
    "The operator that is used for the condition."
    operator: {op_enum} = {default_op}
    "The value that is used for the condition."
    value: Mixed
    "A set of conditions that requires all conditions to match."
    AND: [{input_name}!]
    "A set of conditions that requires at least one condition to match."
    OR: [{input_name}!]
    "Check whether a relation exists. Extra conditions or a minimum amount can be applied."
    HAS: {relation_input_name}
{extra_has_fields}}}
"#
        );
        document.apply_extension_sdl(&input_sdl)?;
    }

    Ok((input_name, generated_enum))
}

fn ensure_generic_where_conditions(
    document: &mut DocumentAST,
    op_enum: &str,
    default_op: &str,
) -> Result<()> {
    if !document
        .schema()
        .types
        .contains_key("WhereConditionsRelation")
    {
        let rel_sdl = r#"
"Dynamic HAS conditions for WHERE queries."
input WhereConditionsRelation {
    "The relation that is checked."
    relation: String!
    "The comparison operator to test against the amount."
    operator: SQLOperator = GTE
    "The amount to test."
    amount: Int = 1
    "Additional condition logic."
    condition: WhereConditions
}
"#;
        document.apply_extension_sdl(rel_sdl)?;
    }

    if !document.schema().types.contains_key("WhereConditions") {
        let input_sdl = format!(
            r#"
"Dynamic WHERE conditions for queries."
input WhereConditions {{
    "The column that is used for the condition."
    column: String
    "The operator that is used for the condition."
    operator: {op_enum} = {default_op}
    "The value that is used for the condition."
    value: Mixed
    "A set of conditions that requires all conditions to match."
    AND: [WhereConditions!]
    "A set of conditions that requires at least one condition to match."
    OR: [WhereConditions!]
    "Check whether a relation exists. Extra conditions or a minimum amount can be applied."
    HAS: WhereConditionsRelation
}}
"#
        );
        document.apply_extension_sdl(&input_sdl)?;
    }

    Ok(())
}

fn record_metadata(
    document: &mut DocumentAST,
    key: &str,
    input_type: &str,
    column_enum: Option<&str>,
    config: &WhereConditionsDirectiveConfig,
    relation: Option<&str>,
) {
    document.metadata.insert(
        key.to_owned(),
        json!({
            "inputType": input_type,
            "columnEnum": column_enum,
            "columns": config.columns,
            "columnsEnum": config.columns_enum,
            "handler": config.handler,
            "relation": relation,
            "enumValueMap": config.enum_value_map,
        }),
    );
}

fn lookup_field_arg_directive(
    document: &DocumentAST,
    parent_type: &str,
    field_name: &str,
    arg_name: &str,
    directive_name: &str,
) -> Option<(ast::Directive, ast::Type)> {
    let ty = document.schema().types.get(parent_type)?;
    let field = match ty {
        ExtendedType::Object(obj) => obj.fields.get(field_name).map(|f| &f.node)?,
        ExtendedType::Interface(iface) => iface.fields.get(field_name).map(|f| &f.node)?,
        _ => return None,
    };
    let arg = field.arguments.iter().find(|a| a.name == arg_name)?;
    let dir = arg.directives.get(directive_name)?;
    Some(((**dir).clone(), (*arg.ty).clone()))
}

fn lookup_input_field_directive(
    document: &DocumentAST,
    input_type: &str,
    field_name: &str,
    directive_name: &str,
) -> Option<(ast::Directive, ast::Type)> {
    let ExtendedType::InputObject(input_obj) = document.schema().types.get(input_type)? else {
        return None;
    };
    let field = input_obj.fields.get(field_name)?;
    let dir = field.directives.get(directive_name)?;
    Some(((**dir).clone(), (*field.ty).clone()))
}

fn rewrite_placeholder_type(orig: &ast::Type, generated_name: &str) -> ast::Type {
    let name = Name::new(generated_name).expect("valid generated WhereConditions type name");
    if orig.is_non_null() {
        ast::Type::NonNullNamed(name)
    } else {
        ast::Type::Named(name)
    }
}

fn set_field_arg_type(
    document: &mut DocumentAST,
    parent_type: &str,
    field_name: &str,
    arg_name: &str,
    new_ty: ast::Type,
) -> Result<()> {
    let Some(ty) = document.schema_mut().types.get_mut(parent_type) else {
        return Err(MeridiasBeaconError::definition(format!(
            "WhereConditionsManipulator: type `{parent_type}` not found."
        )));
    };
    let fields = match ty {
        ExtendedType::Object(obj) => &mut obj.make_mut().fields,
        ExtendedType::Interface(iface) => &mut iface.make_mut().fields,
        _ => {
            return Err(MeridiasBeaconError::definition(format!(
                "WhereConditionsManipulator: type `{parent_type}` has no fields."
            )));
        }
    };
    let field_comp = fields.get_mut(field_name).ok_or_else(|| {
        MeridiasBeaconError::definition(format!(
            "WhereConditionsManipulator: field `{parent_type}.{field_name}` not found."
        ))
    })?;
    let args = &mut field_comp.node.make_mut().arguments;
    let arg = args
        .iter_mut()
        .find(|a| a.name == arg_name)
        .ok_or_else(|| {
            MeridiasBeaconError::definition(format!(
                "WhereConditionsManipulator: argument `{parent_type}.{field_name}({arg_name})` not found."
            ))
        })?;
    arg.make_mut().ty = Node::new(new_ty);
    Ok(())
}

fn set_input_field_type(
    document: &mut DocumentAST,
    input_type: &str,
    field_name: &str,
    new_ty: ast::Type,
) -> Result<()> {
    let Some(ExtendedType::InputObject(input_obj)) =
        document.schema_mut().types.get_mut(input_type)
    else {
        return Err(MeridiasBeaconError::definition(format!(
            "WhereConditionsManipulator: input type `{input_type}` not found."
        )));
    };
    let field_comp = input_obj
        .make_mut()
        .fields
        .get_mut(field_name)
        .ok_or_else(|| {
            MeridiasBeaconError::definition(format!(
                "WhereConditionsManipulator: input field `{input_type}.{field_name}` not found."
            ))
        })?;
    field_comp.node.make_mut().ty = Node::new(new_ty);
    Ok(())
}

fn pascal_case(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut capitalize = true;
    for ch in input.chars() {
        if ch == '_' || ch == '-' || ch == '.' {
            capitalize = true;
        } else if capitalize {
            for up in ch.to_uppercase() {
                out.push(up);
            }
            capitalize = false;
        } else {
            out.push(ch);
        }
    }
    out
}
