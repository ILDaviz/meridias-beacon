//! `PaginationManipulator`: AST manipulator automatically generating `*Paginator`,
//! `*SimplePaginator`, `*Connection`, `*Edge`, `PaginatorInfo`, `SimplePaginatorInfo`,
//! and `PageInfo` types, pagination arguments, and rewritten field return types in [`DocumentAST`].

use std::sync::Arc;

use apollo_compiler::ast::{self, InputValueDefinition};
use apollo_compiler::schema::ExtendedType;
use apollo_compiler::{Name, Node};
use serde_json::json;

use crate::ast::{ASTBuilder, DocumentAST, FieldManipulator};
use crate::config::PaginationConfig;
use crate::error::{MeridiasBeaconError, Result};

use super::types::PaginationType;

/// Directives inspected by [`PaginationManipulator`].
pub const PAGINATION_DIRECTIVES: &[&str] = &[
    "paginate",
    "hasMany",
    "belongsToMany",
    "hasManyThrough",
    "morphMany",
    "morphToMany",
    "morphedByMany",
];

const PAGINATOR_INFO_SDL: &str = r#"
"Information about pagination using a fully featured paginator."
type PaginatorInfo {
    "Number of items in the current page."
    count: Int!
    "Index of the current page."
    currentPage: Int!
    "Index of the first item in the current page."
    firstItem: Int
    "Are there more pages after this one?"
    hasMorePages: Boolean!
    "Index of the last item in the current page."
    lastItem: Int
    "Index of the last available page."
    lastPage: Int!
    "Number of items per page."
    perPage: Int!
    "Number of total available items."
    total: Int!
}
"#;

const SIMPLE_PAGINATOR_INFO_SDL: &str = r#"
"Information about pagination using a simple paginator."
type SimplePaginatorInfo {
    "Number of items in the current page."
    count: Int!
    "Index of the current page."
    currentPage: Int!
    "Index of the first item in the current page."
    firstItem: Int
    "Index of the last item in the current page."
    lastItem: Int
    "Number of items per page."
    perPage: Int!
    "Are there more pages after this one?"
    hasMorePages: Boolean!
}
"#;

const PAGE_INFO_SDL: &str = r#"
"Information about pagination using a Relay style cursor connection."
type PageInfo {
    "When paginating forwards, are there more items?"
    hasNextPage: Boolean!
    "When paginating backwards, are there more items?"
    hasPreviousPage: Boolean!
    "When paginating backwards, the cursor to continue."
    startCursor: String
    "When paginating forwards, the cursor to continue."
    endCursor: String
    "Total number of nodes in the paginated connection."
    total: Int!
    "Number of nodes in the current page."
    count: Int!
    "Index of the current page."
    currentPage: Int!
    "Index of the last available page."
    lastPage: Int!
}
"#;

/// AST manipulator implementing `nuwave/lighthouse`'s `PaginationManipulator`.
///
/// Transforms fields annotated with `@paginate` (or paginated collection relation directives
/// carrying `type: PAGINATOR | SIMPLE | CONNECTION`) by:
/// 1. Generating `PaginatorInfo` / `SimplePaginatorInfo` / `PageInfo` if absent.
/// 2. Generating `<ItemType>Paginator` / `<ItemType>SimplePaginator` / `<ItemType>Edge` + `<ItemType>Connection`
///    (preserving a user-defined `edgeType` if already declared in the schema).
/// 3. Adding pagination arguments (`first`/`page` or `first`/`after`/`last`/`before`).
/// 4. Rewriting the field's return type to the generated wrapper type.
#[derive(Debug, Clone, Default)]
pub struct PaginationManipulator {
    /// Global default page size used when `@paginate(defaultCount: ...)` is omitted.
    pub default_count: Option<usize>,
    /// Global maximum page size used when `@paginate(maxCount: ...)` is omitted.
    pub max_count: Option<usize>,
    /// Global flag allowing clients to fetch all items via `first: null` when
    /// `allowUnlimited` is omitted on the directive.
    pub allow_unlimited: bool,
}

impl PaginationManipulator {
    /// Creates a [`PaginationManipulator`] with default settings.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Creates a [`PaginationManipulator`] configured from [`PaginationConfig`].
    #[must_use]
    pub fn from_config(config: &PaginationConfig) -> Self {
        Self {
            default_count: config.default_count.and_then(|v| usize::try_from(v).ok()),
            max_count: config.max_count.and_then(|v| usize::try_from(v).ok()),
            allow_unlimited: config.allow_unlimited,
        }
    }

    /// Registers this manipulator on an [`ASTBuilder`] for `@paginate` and all 6
    /// paginated collection relation directives.
    pub fn register_on_builder(self, builder: &mut ASTBuilder) {
        let shared: Arc<dyn FieldManipulator> = Arc::new(self);
        for dir_name in PAGINATION_DIRECTIVES {
            builder.register_field_manipulator(*dir_name, Arc::clone(&shared));
        }
    }

    /// Runs pagination AST transformation on a single `parent_type.field_name`.
    pub fn transform_field(
        &self,
        document: &mut DocumentAST,
        parent_type: &str,
        field_name: &str,
    ) -> Result<()> {
        let (directive_name, pagination_type, default_count, max_count, allow_unlimited, edge_type, item_type) = {
            let field = lookup_field(document, parent_type, field_name)?;

            // Locate `@paginate` or a paginated collection relation directive (`type:` specified).
            let mut found = None;
            for dir in field.directives.iter() {
                let dname = dir.name.as_str();
                if dname == "paginate" {
                    let ty = extract_enum_or_string_arg(dir, "type")
                        .map(|s| PaginationType::from_graphql_name(&s))
                        .transpose()?
                        .unwrap_or(PaginationType::Paginator);
                    let dc = match extract_optional_int_arg(dir, "defaultCount")? {
                        Some(explicit) => explicit,
                        None => self.default_count,
                    };
                    let mc = match extract_optional_int_arg(dir, "maxCount")? {
                        Some(explicit) => explicit,
                        None => self.max_count,
                    };
                    let au = extract_optional_bool_arg(dir, "allowUnlimited")?
                        .unwrap_or(self.allow_unlimited);
                    let et = extract_string_arg(dir, "edgeType");
                    found = Some((dname.to_owned(), ty, dc, mc, au, et));
                    break;
                } else if PAGINATION_DIRECTIVES.contains(&dname)
                    && let Some(raw_ty) = extract_enum_or_string_arg(dir, "type")
                {
                    let ty = PaginationType::from_graphql_name(&raw_ty)?;
                    let dc = match extract_optional_int_arg(dir, "defaultCount")? {
                        Some(explicit) => explicit,
                        None => self.default_count,
                    };
                    let mc = match extract_optional_int_arg(dir, "maxCount")? {
                        Some(explicit) => explicit,
                        None => self.max_count,
                    };
                    let au = extract_optional_bool_arg(dir, "allowUnlimited")?
                        .unwrap_or(self.allow_unlimited);
                    let et = extract_string_arg(dir, "edgeType");
                    found = Some((dname.to_owned(), ty, dc, mc, au, et));
                    break;
                }
            }

            let Some((dname, ty, dc, mc, au, et)) = found else {
                return Ok(());
            };

            let item_type = field.ty.inner_named_type().as_str().to_owned();
            // Avoid double-transforming if the field was already rewritten.
            if item_type.ends_with("Paginator")
                || item_type.ends_with("SimplePaginator")
                || item_type.ends_with("Connection")
            {
                return Ok(());
            }

            (dname, ty, dc, mc, au, et, item_type)
        };

        if allow_unlimited
            && let Some(max) = max_count
        {
            return Err(MeridiasBeaconError::definition(format!(
                "Can not allow unlimited results on `{parent_type}.{field_name}` when the maximum count is {max}. Set either `allowUnlimited: false` or `maxCount: null`."
            )));
        }

        let wrapper_type_name = match pagination_type {
            PaginationType::Paginator => {
                ensure_type_sdl(document, "PaginatorInfo", PAGINATOR_INFO_SDL)?;
                let paginator_name = format!("{item_type}Paginator");
                let paginator_sdl = format!(
                    "type {paginator_name} {{\n    paginatorInfo: PaginatorInfo!\n    data: [{item_type}!]!\n}}"
                );
                ensure_type_sdl(document, &paginator_name, &paginator_sdl)?;

                add_arg_if_missing(
                    document,
                    parent_type,
                    field_name,
                    first_arg_def(default_count, !allow_unlimited),
                )?;
                add_arg_if_missing(document, parent_type, field_name, nullable_int_arg("page"))?;
                paginator_name
            }
            PaginationType::Simple => {
                ensure_type_sdl(document, "SimplePaginatorInfo", SIMPLE_PAGINATOR_INFO_SDL)?;
                let paginator_name = format!("{item_type}SimplePaginator");
                let paginator_sdl = format!(
                    "type {paginator_name} {{\n    paginatorInfo: SimplePaginatorInfo!\n    data: [{item_type}!]!\n}}"
                );
                ensure_type_sdl(document, &paginator_name, &paginator_sdl)?;

                add_arg_if_missing(
                    document,
                    parent_type,
                    field_name,
                    first_arg_def(default_count, !allow_unlimited),
                )?;
                add_arg_if_missing(document, parent_type, field_name, nullable_int_arg("page"))?;
                paginator_name
            }
            PaginationType::Connection => {
                ensure_type_sdl(document, "PageInfo", PAGE_INFO_SDL)?;
                let edge_name = edge_type.unwrap_or_else(|| format!("{item_type}Edge"));
                let edge_sdl = format!(
                    "type {edge_name} {{\n    cursor: String!\n    node: {item_type}!\n}}"
                );
                // Preserves any custom user-declared edgeType (e.g. with extra pivot fields!).
                ensure_type_sdl(document, &edge_name, &edge_sdl)?;

                let conn_name = format!("{item_type}Connection");
                let conn_sdl = format!(
                    "type {conn_name} {{\n    pageInfo: PageInfo!\n    edges: [{edge_name}!]!\n}}"
                );
                ensure_type_sdl(document, &conn_name, &conn_sdl)?;

                add_arg_if_missing(document, parent_type, field_name, first_arg_def(default_count, false))?;
                add_arg_if_missing(document, parent_type, field_name, nullable_string_arg("after"))?;
                add_arg_if_missing(document, parent_type, field_name, nullable_int_arg("last"))?;
                add_arg_if_missing(document, parent_type, field_name, nullable_string_arg("before"))?;
                conn_name
            }
        };

        // Rewrite the field's return type to `<Wrapper>!` via CoW `Node::make_mut()`.
        rewrite_field_return_type(document, parent_type, field_name, &wrapper_type_name)?;

        // Persist metadata so the executor knows the original item type even after return-type rewrite.
        document.metadata.insert(
            format!("pagination.{parent_type}.{field_name}"),
            json!({
                "directive": directive_name,
                "type": pagination_type.as_graphql_name(),
                "itemType": item_type,
                "wrapperType": wrapper_type_name,
                "allowUnlimited": allow_unlimited,
            }),
        );

        Ok(())
    }
}

impl FieldManipulator for PaginationManipulator {
    fn manipulate_field(
        &self,
        document: &mut DocumentAST,
        parent_type: &str,
        field_name: &str,
    ) -> Result<()> {
        self.transform_field(document, parent_type, field_name)
    }
}

fn lookup_field<'a>(
    document: &'a DocumentAST,
    parent_type: &str,
    field_name: &str,
) -> Result<&'a Node<ast::FieldDefinition>> {
    let ty = document.schema().types.get(parent_type).ok_or_else(|| {
        MeridiasBeaconError::definition(format!(
            "PaginationManipulator: type `{parent_type}` not found."
        ))
    })?;
    match ty {
        ExtendedType::Object(obj) => obj.fields.get(field_name).map(|f| &f.node),
        ExtendedType::Interface(iface) => iface.fields.get(field_name).map(|f| &f.node),
        _ => None,
    }
    .ok_or_else(|| {
        MeridiasBeaconError::definition(format!(
            "PaginationManipulator: field `{parent_type}.{field_name}` not found."
        ))
    })
}

fn ensure_type_sdl(document: &mut DocumentAST, type_name: &str, sdl: &str) -> Result<()> {
    if document.schema().types.contains_key(type_name) {
        return Ok(());
    }
    document.apply_extension_sdl(sdl)
}

fn add_arg_if_missing(
    document: &mut DocumentAST,
    parent_type: &str,
    field_name: &str,
    arg: InputValueDefinition,
) -> Result<()> {
    let already_exists = {
        let field = lookup_field(document, parent_type, field_name)?;
        field.arguments.iter().any(|existing| existing.name == arg.name)
    };
    if already_exists {
        return Ok(());
    }
    document.add_argument_to_field(parent_type, field_name, arg)
}

fn rewrite_field_return_type(
    document: &mut DocumentAST,
    parent_type: &str,
    field_name: &str,
    wrapper_name: &str,
) -> Result<()> {
    let name = Name::new(wrapper_name).map_err(|err| {
        MeridiasBeaconError::definition(format!("Invalid GraphQL type name `{wrapper_name}`: {err}"))
    })?;
    let ty = document
        .schema_mut()
        .types
        .get_mut(parent_type)
        .ok_or_else(|| {
            MeridiasBeaconError::definition(format!(
                "PaginationManipulator: type `{parent_type}` not found."
            ))
        })?;
    let fields = match ty {
        ExtendedType::Object(obj) => &mut obj.make_mut().fields,
        ExtendedType::Interface(iface) => &mut iface.make_mut().fields,
        _ => {
            return Err(MeridiasBeaconError::definition(format!(
                "PaginationManipulator: type `{parent_type}` has no fields."
            )));
        }
    };
    let field_comp = fields.get_mut(field_name).ok_or_else(|| {
        MeridiasBeaconError::definition(format!(
            "PaginationManipulator: field `{parent_type}.{field_name}` not found."
        ))
    })?;
    field_comp.node.make_mut().ty = ast::Type::NonNullNamed(name);
    Ok(())
}

fn first_arg_def(default_count: Option<usize>, non_null_if_offset: bool) -> InputValueDefinition {
    let int_name = Name::new("Int").expect("valid Int name");
    let ty = if non_null_if_offset {
        ast::Type::NonNullNamed(int_name)
    } else {
        ast::Type::Named(int_name)
    };
    let default_value =
        default_count.map(|n| Node::new(ast::Value::Int(ast::IntValue::new_parsed(&n.to_string()))));
    InputValueDefinition {
        description: None,
        name: Name::new("first").expect("valid first name"),
        ty: Node::new(ty),
        default_value,
        directives: ast::DirectiveList::new(),
    }
}

fn nullable_int_arg(name: &str) -> InputValueDefinition {
    InputValueDefinition {
        description: None,
        name: Name::new(name).expect("valid arg name"),
        ty: Node::new(ast::Type::Named(Name::new("Int").expect("valid Int name"))),
        default_value: None,
        directives: ast::DirectiveList::new(),
    }
}

fn nullable_string_arg(name: &str) -> InputValueDefinition {
    InputValueDefinition {
        description: None,
        name: Name::new(name).expect("valid arg name"),
        ty: Node::new(ast::Type::Named(
            Name::new("String").expect("valid String name"),
        )),
        default_value: None,
        directives: ast::DirectiveList::new(),
    }
}

fn extract_string_arg(dir: &ast::Directive, arg_name: &str) -> Option<String> {
    dir.specified_argument_by_name(arg_name)
        .and_then(|v| v.as_str())
        .map(str::to_owned)
}

fn extract_enum_or_string_arg(dir: &ast::Directive, arg_name: &str) -> Option<String> {
    let val = dir.specified_argument_by_name(arg_name)?;
    match val.as_ref() {
        ast::Value::Enum(name) => Some(name.as_str().to_owned()),
        ast::Value::String(s) => Some(s.to_string()),
        _ => None,
    }
}

/// Distinguishes an omitted directive argument (`Ok(None)`), an explicit `null`
/// (`Ok(Some(None))`), and an explicit non-negative integer (`Ok(Some(Some(n)))`).
fn extract_optional_int_arg(dir: &ast::Directive, arg_name: &str) -> Result<Option<Option<usize>>> {
    let Some(val) = dir.specified_argument_by_name(arg_name) else {
        return Ok(None);
    };
    match val.as_ref() {
        ast::Value::Int(i) => {
            let parsed = i.as_str().parse::<isize>().map_err(|err| {
                MeridiasBeaconError::directive(format!(
                    "Invalid integer `{}` for `{arg_name}`: {err}",
                    i.as_str()
                ))
            })?;
            if parsed < 0 {
                return Err(MeridiasBeaconError::directive(format!(
                    "`{arg_name}` must be non-negative."
                )));
            }
            Ok(Some(Some(parsed as usize)))
        }
        ast::Value::Null => Ok(Some(None)),
        other => Err(MeridiasBeaconError::directive(format!(
            "`{arg_name}` expects an Int, got {other:?}"
        ))),
    }
}

fn extract_optional_bool_arg(dir: &ast::Directive, arg_name: &str) -> Result<Option<bool>> {
    let Some(val) = dir.specified_argument_by_name(arg_name) else {
        return Ok(None);
    };
    match val.as_ref() {
        ast::Value::Boolean(b) => Ok(Some(*b)),
        ast::Value::Null => Ok(None),
        other => Err(MeridiasBeaconError::directive(format!(
            "`{arg_name}` expects a Boolean, got {other:?}"
        ))),
    }
}
