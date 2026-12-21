//! Mutable Copy-on-Write wrapper around `apollo_compiler::Schema`.

use std::collections::{BTreeMap, HashSet};

use apollo_compiler::ast::{self, DirectiveDefinition, FieldDefinition, InputValueDefinition};
use apollo_compiler::schema::{Component, ExtendedType};
use apollo_compiler::validation::{DiagnosticList, Valid};
use apollo_compiler::{Node, Schema};
use serde_json::Value as JsonValue;

use crate::ast::helper::ASTHelper;
use crate::error::{MeridiasBeaconError, Result};

/// Metadata key recording directive names explicitly defined in user SDL
/// (so cache round-trips and Federation printers preserve app-defined directives
/// that share a name with built-in Federation v2 directives).
pub(crate) const USER_DIRECTIVES_METADATA_KEY: &str = "federation.user_directives";

/// Mutable Copy-on-Write representation of a GraphQL schema AST.
///
/// Wraps `apollo_compiler::Schema`, leveraging `Node<T>::make_mut()` so
/// AST manipulators can add types, fields, arguments, input fields, and
/// extensions cleanly without cloning unchanged subtrees.
#[derive(Debug, Clone)]
pub struct DocumentAST {
    schema: Schema,
    /// Arbitrary Lighthouse metadata collected during AST manipulation and persisted by `ASTCache`.
    pub metadata: BTreeMap<String, JsonValue>,
}

impl DocumentAST {
    /// Parses `user_sdl` together with [`crate::DEFAULT_SCHEMA`] into a mutable [`DocumentAST`].
    ///
    /// Any type or directive explicitly redeclared by `user_sdl` (for example `scalar Upload` or
    /// `scalar DateTime @scalar(...)`) takes precedence over the built-in entry in
    /// [`crate::DEFAULT_SCHEMA`].
    pub fn from_sdl(user_sdl: &str) -> Result<Self> {
        let mut default_doc = ast::Document::parse(crate::DEFAULT_SCHEMA, "default-schema.graphql")
            .map_err(|with_errs| diagnostics_to_error(&with_errs.errors))?;
        let user_doc = ast::Document::parse(user_sdl, "schema.graphql")
            .map_err(|with_errs| diagnostics_to_error(&with_errs.errors))?;

        let mut user_types: HashSet<&str> = HashSet::new();
        let mut user_directives: HashSet<&str> = HashSet::new();
        for def in &user_doc.definitions {
            match def {
                ast::Definition::ScalarTypeDefinition(d) => {
                    user_types.insert(d.name.as_str());
                }
                ast::Definition::ObjectTypeDefinition(d) => {
                    user_types.insert(d.name.as_str());
                }
                ast::Definition::InterfaceTypeDefinition(d) => {
                    user_types.insert(d.name.as_str());
                }
                ast::Definition::UnionTypeDefinition(d) => {
                    user_types.insert(d.name.as_str());
                }
                ast::Definition::EnumTypeDefinition(d) => {
                    user_types.insert(d.name.as_str());
                }
                ast::Definition::InputObjectTypeDefinition(d) => {
                    user_types.insert(d.name.as_str());
                }
                ast::Definition::DirectiveDefinition(d) => {
                    user_directives.insert(d.name.as_str());
                }
                _ => {}
            }
        }

        default_doc.definitions.retain(|def| match def {
            ast::Definition::ScalarTypeDefinition(d) => !user_types.contains(d.name.as_str()),
            ast::Definition::ObjectTypeDefinition(d) => !user_types.contains(d.name.as_str()),
            ast::Definition::InterfaceTypeDefinition(d) => !user_types.contains(d.name.as_str()),
            ast::Definition::UnionTypeDefinition(d) => !user_types.contains(d.name.as_str()),
            ast::Definition::EnumTypeDefinition(d) => !user_types.contains(d.name.as_str()),
            ast::Definition::InputObjectTypeDefinition(d) => !user_types.contains(d.name.as_str()),
            ast::Definition::DirectiveDefinition(d) => !user_directives.contains(d.name.as_str()),
            _ => true,
        });

        let schema = Schema::builder()
            .add_ast(&default_doc)
            .add_ast(&user_doc)
            .build()
            .map_err(|with_errs| diagnostics_to_error(&with_errs.errors))?;

        let mut doc = Self::from_schema(schema);
        if !user_directives.is_empty() {
            let mut names: Vec<String> = user_directives.into_iter().map(str::to_owned).collect();
            names.sort_unstable();
            doc.metadata.insert(
                USER_DIRECTIVES_METADATA_KEY.to_owned(),
                JsonValue::Array(names.into_iter().map(JsonValue::String).collect()),
            );
        }
        Ok(doc)
    }

    /// Parses a standalone SDL string without prepending [`crate::DEFAULT_SCHEMA`].
    pub fn from_raw_sdl(sdl: &str) -> Result<Self> {
        let schema = Schema::parse(sdl, "schema.graphql")
            .map_err(|with_errs| diagnostics_to_error(&with_errs.errors))?;

        Ok(Self::from_schema(schema))
    }

    /// Wraps an existing `apollo_compiler::Schema` in a [`DocumentAST`].
    #[must_use]
    pub fn from_schema(schema: Schema) -> Self {
        Self {
            schema,
            metadata: BTreeMap::new(),
        }
    }

    /// Returns a shared reference to the underlying `apollo_compiler::Schema`.
    #[must_use]
    pub fn schema(&self) -> &Schema {
        &self.schema
    }

    /// Returns a mutable reference to the underlying `apollo_compiler::Schema`.
    pub fn schema_mut(&mut self) -> &mut Schema {
        &mut self.schema
    }

    /// Consumes this [`DocumentAST`] and returns the inner `apollo_compiler::Schema`.
    #[must_use]
    pub fn into_schema(self) -> Schema {
        self.schema
    }

    /// Validates the current schema according to the GraphQL specification.
    pub fn validate(&self) -> Result<Valid<Schema>> {
        self.schema
            .clone()
            .validate()
            .map_err(|with_errs| diagnostics_to_error(&with_errs.errors))
    }

    /// Serializes the current schema back to SDL.
    #[must_use]
    pub fn to_sdl(&self) -> String {
        self.schema.serialize().to_string()
    }

    /// Inserts or replaces a named type definition (`Object`, `Interface`, `Union`,
    /// `Enum`, `InputObject`, or `Scalar`) in the schema.
    pub fn set_type_definition(&mut self, def: ExtendedType) {
        let name = def.name().clone();
        self.schema.types.insert(name, def);
    }

    /// Inserts or replaces a directive definition in the schema.
    pub fn set_directive_definition(&mut self, def: Node<DirectiveDefinition>) {
        let name = def.name.clone();
        self.schema.directive_definitions.insert(name, def);
    }

    /// Adds (or replaces) a field on an existing object type using `Node::make_mut()`.
    pub fn add_field_to_object(
        &mut self,
        object_name: &str,
        field: FieldDefinition,
    ) -> Result<()> {
        let Some(ty) = self.schema.types.get_mut(object_name) else {
            return Err(MeridiasBeaconError::definition(format!(
                "Cannot add field `{}`: object type `{object_name}` does not exist",
                field.name
            )));
        };

        let ExtendedType::Object(obj_node) = ty else {
            return Err(MeridiasBeaconError::definition(format!(
                "Cannot add field `{}`: type `{object_name}` is not an object type",
                field.name
            )));
        };

        let field_name = field.name.clone();
        obj_node
            .make_mut()
            .fields
            .insert(field_name, Component::new(field));
        Ok(())
    }

    /// Replaces the return type of a field on an object or interface type using `Node::make_mut()`.
    pub fn set_field_return_type(
        &mut self,
        type_name: &str,
        field_name: &str,
        new_ty: ast::Type,
    ) -> Result<()> {
        let Some(ty) = self.schema.types.get_mut(type_name) else {
            return Err(MeridiasBeaconError::definition(format!(
                "Cannot change return type: type `{type_name}` does not exist"
            )));
        };

        let fields = match ty {
            ExtendedType::Object(obj_node) => &mut obj_node.make_mut().fields,
            ExtendedType::Interface(iface_node) => &mut iface_node.make_mut().fields,
            _ => {
                return Err(MeridiasBeaconError::definition(format!(
                    "Cannot change return type: type `{type_name}` has no fields"
                )));
            }
        };

        let Some(field_comp) = fields.get_mut(field_name) else {
            return Err(MeridiasBeaconError::definition(format!(
                "Cannot change return type: field `{type_name}.{field_name}` does not exist"
            )));
        };

        field_comp.node.make_mut().ty = new_ty;
        Ok(())
    }

    /// Adds (or replaces) an argument on a field of an object or interface type using `Node::make_mut()`.
    pub fn add_argument_to_field(
        &mut self,
        type_name: &str,
        field_name: &str,
        arg: InputValueDefinition,
    ) -> Result<()> {
        let Some(ty) = self.schema.types.get_mut(type_name) else {
            return Err(MeridiasBeaconError::definition(format!(
                "Cannot add argument `{}`: type `{type_name}` does not exist",
                arg.name
            )));
        };

        let fields = match ty {
            ExtendedType::Object(obj_node) => &mut obj_node.make_mut().fields,
            ExtendedType::Interface(iface_node) => &mut iface_node.make_mut().fields,
            _ => {
                return Err(MeridiasBeaconError::definition(format!(
                    "Cannot add argument `{}`: type `{type_name}` has no fields",
                    arg.name
                )));
            }
        };

        let Some(field_comp) = fields.get_mut(field_name) else {
            return Err(MeridiasBeaconError::definition(format!(
                "Cannot add argument `{}`: field `{type_name}.{field_name}` does not exist",
                arg.name
            )));
        };

        let args = &mut field_comp.node.make_mut().arguments;
        if let Some(existing) = args.iter_mut().find(|existing| existing.name == arg.name) {
            *existing = Node::new(arg);
        } else {
            args.push(Node::new(arg));
        }

        Ok(())
    }

    /// Adds (or replaces) an input field on an existing `input` object type using `Node::make_mut()`.
    pub fn add_input_field(
        &mut self,
        input_name: &str,
        field: InputValueDefinition,
    ) -> Result<()> {
        let Some(ty) = self.schema.types.get_mut(input_name) else {
            return Err(MeridiasBeaconError::definition(format!(
                "Cannot add input field `{}`: input type `{input_name}` does not exist",
                field.name
            )));
        };

        let ExtendedType::InputObject(input_node) = ty else {
            return Err(MeridiasBeaconError::definition(format!(
                "Cannot add input field `{}`: type `{input_name}` is not an input object",
                field.name
            )));
        };

        let field_name = field.name.clone();
        input_node
            .make_mut()
            .fields
            .insert(field_name, Component::new(field));
        Ok(())
    }

    /// Parses and merges type system definitions and `extend ...` extensions from `extension_sdl`.
    pub fn apply_extension_sdl(&mut self, extension_sdl: &str) -> Result<()> {
        ASTHelper::merge_extensions(&mut self.schema, extension_sdl)
    }
}

pub(crate) fn diagnostics_to_error(errors: &DiagnosticList) -> MeridiasBeaconError {
    if let Some(first) = errors.iter().next() {
        let gql_err = first.to_json();
        let (line, column) = gql_err
            .locations
            .first()
            .map_or((None, None), |loc| (Some(loc.line), Some(loc.column)));
        return MeridiasBeaconError::schema_syntax(gql_err.message, line, column);
    }
    MeridiasBeaconError::definition("Unknown schema AST error")
}
