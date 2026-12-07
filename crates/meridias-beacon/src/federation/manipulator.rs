//! Apollo Federation `ASTManipulator` injecting `_Any`, `_Service`, `_Entity`,
//! `Query._service`, and `Query._entities` idempotently.

use std::sync::Arc;

use apollo_compiler::ast::{
    self, FieldDefinition, InputValueDefinition, OperationType, Type as AstType,
};
use apollo_compiler::schema::{
    Component, ComponentName, DirectiveList as SchemaDirectiveList, ExtendedType, ExtensionId,
    ObjectType, ScalarType, UnionType,
};
use apollo_compiler::{Name, Node, Schema};

use crate::ast::{DocumentAST, TypeExtensionManipulator, TypeManipulator};
use crate::error::{MeridiasBeaconError, Result};

use super::directives::is_federation_directive;
use super::helper::FederationHelper;

/// AST manipulator implementing Apollo Federation subgraph schema expansion.
///
/// When applied to a [`DocumentAST`], it:
/// 1. Detects all resolvable `@key` entity `ObjectType`s (including `@extends` types).
/// 2. Idempotently injects `scalar _Any` and `type _Service { sdl: String! }`.
/// 3. When at least one resolvable entity exists, idempotently injects `union _Entity = <Entities>`.
/// 4. Ensures a root `Query` object type exists (even if initially absent or empty) and
///    idempotently injects `_service: _Service!` and (when entities exist)
///    `_entities(representations: [_Any!]!): [_Entity]!`.
#[derive(Debug, Clone, Copy, Default)]
pub struct ASTManipulator;

impl ASTManipulator {
    /// Creates a new [`ASTManipulator`].
    #[must_use]
    pub const fn new() -> Self {
        Self
    }

    /// Returns `true` if `schema` uses any Federation directive (`@key`, `@link`, `@extends`,
    /// `@external`, `@requires`, `@provides`, `@shareable`, `@inaccessible`, `@override`, `@tag`,
    /// `@composeDirective`, `@interfaceObject`) or already defines `_Service` / `_Entity` / `_Any`.
    #[must_use]
    pub fn is_federated(schema: &Schema) -> bool {
        if schema
            .schema_definition
            .directives
            .0
            .iter()
            .any(|d| is_federation_directive(d.name.as_str()))
        {
            return true;
        }

        if schema.types.contains_key("_Service")
            || schema.types.contains_key("_Entity")
            || schema.types.contains_key("_Any")
        {
            return true;
        }

        for ty in schema.types.values() {
            if ty.is_built_in() {
                continue;
            }
            if ty
                .directives()
                .iter()
                .any(|d| is_federation_directive(d.name.as_str()))
            {
                return true;
            }
            match ty {
                ExtendedType::Object(obj) => {
                    for f in obj.fields.values() {
                        if f.directives
                            .iter()
                            .any(|d| is_federation_directive(d.name.as_str()))
                            || f.arguments.iter().any(|a| {
                                a.directives
                                    .iter()
                                    .any(|d| is_federation_directive(d.name.as_str()))
                            })
                        {
                            return true;
                        }
                    }
                }
                ExtendedType::Interface(iface) => {
                    for f in iface.fields.values() {
                        if f.directives
                            .iter()
                            .any(|d| is_federation_directive(d.name.as_str()))
                            || f.arguments.iter().any(|a| {
                                a.directives
                                    .iter()
                                    .any(|d| is_federation_directive(d.name.as_str()))
                            })
                        {
                            return true;
                        }
                    }
                }
                ExtendedType::InputObject(input) => {
                    if input.fields.values().any(|f| {
                        f.directives
                            .iter()
                            .any(|d| is_federation_directive(d.name.as_str()))
                    }) {
                        return true;
                    }
                }
                ExtendedType::Enum(e) => {
                    if e.values.values().any(|v| {
                        v.directives
                            .iter()
                            .any(|d| is_federation_directive(d.name.as_str()))
                    }) {
                        return true;
                    }
                }
                ExtendedType::Scalar(_) | ExtendedType::Union(_) => {}
            }
        }

        false
    }

    /// Returns all object type names carrying `@key` in `schema`.
    #[must_use]
    pub fn entity_types(schema: &Schema) -> Vec<String> {
        FederationHelper::entity_types(schema)
    }

    /// Runs Federation AST expansion only if [`Self::is_federated`] is `true`.
    ///
    /// Returns `Ok(true)` if Federation types/fields were injected, or `Ok(false)` if the
    /// schema is non-federated.
    pub fn manipulate_if_federated(&self, document: &mut DocumentAST) -> Result<bool> {
        if !Self::is_federated(document.schema()) {
            return Ok(false);
        }
        self.manipulate(document)?;
        Ok(true)
    }

    /// Idempotently injects Apollo Federation types (`_Any`, `_Service`, `_Entity`) and
    /// root `Query` fields (`_service`, `_entities`) into `document`.
    pub fn manipulate(&self, document: &mut DocumentAST) -> Result<()> {
        let entities = FederationHelper::resolvable_entity_types(document.schema());

        ensure_any_scalar(document);
        ensure_service_type(document)?;

        if !entities.is_empty() {
            ensure_entity_union(document, &entities)?;
        }

        let query_name = ensure_query_root(document)?;
        ensure_service_field(document, &query_name)?;

        if !entities.is_empty() {
            ensure_entities_field(document, &query_name)?;
        }

        Ok(())
    }
}

impl TypeManipulator for ASTManipulator {
    fn manipulate_type(&self, document: &mut DocumentAST, _type_name: &str) -> Result<()> {
        self.manipulate(document)
    }
}

impl TypeExtensionManipulator for ASTManipulator {
    fn manipulate_type_extension(
        &self,
        document: &mut DocumentAST,
        _type_name: &str,
        _extension_id: &ExtensionId,
    ) -> Result<()> {
        self.manipulate(document)
    }
}

/// Registers [`ASTManipulator`] on an [`crate::ast::ASTBuilder`] for `@key` and `@extends`.
pub fn register_on_builder(manipulator: ASTManipulator, builder: &mut crate::ast::ASTBuilder) {
    let shared_type: Arc<dyn TypeManipulator> = Arc::new(manipulator);
    let shared_ext: Arc<dyn TypeExtensionManipulator> = Arc::new(manipulator);
    for dir in ["key", "extends", "interfaceObject", "shareable"] {
        builder.register_type_manipulator(dir, Arc::clone(&shared_type));
        builder.register_type_extension_manipulator(dir, Arc::clone(&shared_ext));
    }
}

fn ensure_any_scalar(document: &mut DocumentAST) {
    if document.schema().types.contains_key("_Any") {
        return;
    }
    let name = Name::new("_Any").expect("valid _Any scalar name");
    let scalar = ScalarType {
        description: None,
        name,
        directives: SchemaDirectiveList::new(),
    };
    document.set_type_definition(scalar.into());
}

fn ensure_service_type(document: &mut DocumentAST) -> Result<()> {
    match document.schema().types.get("_Service") {
        Some(ExtendedType::Object(obj)) if obj.fields.contains_key("sdl") => return Ok(()),
        Some(ExtendedType::Object(_)) => {
            return document.add_field_to_object("_Service", build_sdl_field());
        }
        Some(_) => {
            return Err(MeridiasBeaconError::definition(
                "Existing `_Service` type must be a GraphQL object type",
            ));
        }
        None => {}
    }

    let name = Name::new("_Service").expect("valid _Service type name");
    let sdl_field = build_sdl_field();
    let mut fields = apollo_compiler::collections::IndexMap::default();
    fields.insert(sdl_field.name.clone(), Component::new(sdl_field));

    let obj = ObjectType {
        description: None,
        name,
        implements_interfaces: Default::default(),
        directives: SchemaDirectiveList::new(),
        fields,
    };
    document.set_type_definition(obj.into());
    Ok(())
}

fn build_sdl_field() -> FieldDefinition {
    FieldDefinition {
        description: None,
        name: Name::new("sdl").expect("valid sdl field name"),
        arguments: Vec::new(),
        ty: AstType::NonNullNamed(Name::new("String").expect("valid String type name")),
        directives: ast::DirectiveList::new(),
    }
}

fn ensure_entity_union(document: &mut DocumentAST, entities: &[String]) -> Result<()> {
    if let Some(existing) = document.schema_mut().types.get_mut("_Entity") {
        let ExtendedType::Union(union_node) = existing else {
            return Err(MeridiasBeaconError::definition(
                "Existing `_Entity` type must be a GraphQL union type",
            ));
        };
        let union_mut = union_node.make_mut();
        for entity in entities {
            let member = Name::new(entity).map_err(|e| {
                MeridiasBeaconError::definition(format!("Invalid entity type name `{entity}`: {e}"))
            })?;
            if !union_mut.members.iter().any(|m| m.name == member) {
                union_mut.members.insert(ComponentName::from(member));
            }
        }
        return Ok(());
    }

    let mut members = apollo_compiler::collections::IndexSet::default();
    for entity in entities {
        let member = Name::new(entity).map_err(|e| {
            MeridiasBeaconError::definition(format!("Invalid entity type name `{entity}`: {e}"))
        })?;
        members.insert(ComponentName::from(member));
    }

    let union_ty = UnionType {
        description: None,
        name: Name::new("_Entity").expect("valid _Entity union name"),
        directives: SchemaDirectiveList::new(),
        members,
    };
    document.set_type_definition(union_ty.into());
    Ok(())
}

fn ensure_query_root(document: &mut DocumentAST) -> Result<String> {
    let query_name = document
        .schema()
        .root_operation(OperationType::Query)
        .map_or_else(|| "Query".to_owned(), |n| n.as_str().to_owned());

    match document.schema().types.get(query_name.as_str()) {
        Some(ExtendedType::Object(_)) => {}
        Some(_) => {
            return Err(MeridiasBeaconError::definition(format!(
                "Root query type `{query_name}` must be a GraphQL object type"
            )));
        }
        None => {
            let name = Name::new(&query_name).map_err(|e| {
                MeridiasBeaconError::definition(format!("Invalid query type name `{query_name}`: {e}"))
            })?;
            let obj = ObjectType {
                description: None,
                name,
                implements_interfaces: Default::default(),
                directives: SchemaDirectiveList::new(),
                fields: Default::default(),
            };
            document.set_type_definition(obj.into());
        }
    }

    if document
        .schema()
        .root_operation(OperationType::Query)
        .is_none()
    {
        let name = Name::new(&query_name).map_err(|e| {
            MeridiasBeaconError::definition(format!("Invalid query type name `{query_name}`: {e}"))
        })?;
        document.schema_mut().schema_definition.make_mut().query = Some(ComponentName::from(name));
    }

    Ok(query_name)
}

fn ensure_service_field(document: &mut DocumentAST, query_name: &str) -> Result<()> {
    let already_exists = matches!(
        document.schema().types.get(query_name),
        Some(ExtendedType::Object(obj)) if obj.fields.contains_key("_service")
    );
    if already_exists {
        return Ok(());
    }

    let field = FieldDefinition {
        description: None,
        name: Name::new("_service").expect("valid _service field name"),
        arguments: Vec::new(),
        ty: AstType::NonNullNamed(Name::new("_Service").expect("valid _Service type name")),
        directives: ast::DirectiveList::new(),
    };
    document.add_field_to_object(query_name, field)
}

fn ensure_entities_field(document: &mut DocumentAST, query_name: &str) -> Result<()> {
    let already_exists = matches!(
        document.schema().types.get(query_name),
        Some(ExtendedType::Object(obj)) if obj.fields.contains_key("_entities")
    );
    if already_exists {
        return Ok(());
    }

    let representations_arg = InputValueDefinition {
        description: None,
        name: Name::new("representations").expect("valid representations arg name"),
        ty: Node::new(AstType::NonNullList(Box::new(AstType::NonNullNamed(
            Name::new("_Any").expect("valid _Any type name"),
        )))),
        default_value: None,
        directives: ast::DirectiveList::new(),
    };

    let field = FieldDefinition {
        description: None,
        name: Name::new("_entities").expect("valid _entities field name"),
        arguments: vec![Node::new(representations_arg)],
        ty: AstType::NonNullList(Box::new(AstType::Named(
            Name::new("_Entity").expect("valid _Entity type name"),
        ))),
        directives: ast::DirectiveList::new(),
    };
    document.add_field_to_object(query_name, field)
}
