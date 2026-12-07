//! Helper utilities for inspecting directives, types, and merging SDL extensions.

use apollo_compiler::ast::{self, OperationType};
use apollo_compiler::schema::{
    Component, ComponentName, ComponentOrigin, DirectiveList as SchemaDirectiveList, EnumType,
    ExtendedType, ExtensionId, InputObjectType, InterfaceType, ObjectType, ScalarType, Schema,
    UnionType,
};
use apollo_compiler::{Node, Schema as CompilerSchema};

use crate::ast::document::diagnostics_to_error;
use crate::error::{MeridiasBeaconError, Result};

/// Stateless utilities for inspecting AST directives, types, and merging extensions.
#[derive(Debug, Default, Clone, Copy)]
pub struct ASTHelper;

impl ASTHelper {
    /// Finds the first directive matching `name` (without `@`) in an AST directive slice.
    #[must_use]
    pub fn find_directive<'a>(
        directives: &'a [Node<ast::Directive>],
        name: &str,
    ) -> Option<&'a Node<ast::Directive>> {
        directives.iter().find(|dir| dir.name == name)
    }

    /// Finds all directives matching `name` (without `@`) in an AST directive slice.
    #[must_use]
    pub fn find_directives<'a>(
        directives: &'a [Node<ast::Directive>],
        name: &str,
    ) -> Vec<&'a Node<ast::Directive>> {
        directives.iter().filter(|dir| dir.name == name).collect()
    }

    /// Returns `true` if any directive in the AST directive slice matches `name`.
    #[must_use]
    pub fn has_directive(directives: &[Node<ast::Directive>], name: &str) -> bool {
        Self::find_directive(directives, name).is_some()
    }

    /// Finds the first directive matching `name` in a schema `DirectiveList`.
    #[must_use]
    pub fn find_schema_directive<'a>(
        directives: &'a SchemaDirectiveList,
        name: &str,
    ) -> Option<&'a Component<ast::Directive>> {
        directives.get(name)
    }

    /// Finds all directives matching `name` in a schema `DirectiveList`.
    #[must_use]
    pub fn find_schema_directives<'a>(
        directives: &'a SchemaDirectiveList,
        name: &str,
    ) -> Vec<&'a Component<ast::Directive>> {
        directives.get_all(name).collect()
    }

    /// Returns `true` if a schema `DirectiveList` contains a directive named `name`.
    #[must_use]
    pub fn has_schema_directive(directives: &SchemaDirectiveList, name: &str) -> bool {
        directives.has(name)
    }

    /// Extracts a string argument value from a directive application.
    #[must_use]
    pub fn directive_arg_string(directive: &ast::Directive, arg_name: &str) -> Option<String> {
        directive
            .specified_argument_by_name(arg_name)
            .and_then(|value| value.as_str())
            .map(str::to_owned)
    }

    /// Extracts a boolean argument value from a directive application.
    #[must_use]
    pub fn directive_arg_bool(directive: &ast::Directive, arg_name: &str) -> Option<bool> {
        directive
            .specified_argument_by_name(arg_name)
            .and_then(|value| value.to_bool())
    }

    /// Extracts an integer argument value (`i64`) from a directive application.
    #[must_use]
    pub fn directive_arg_int(directive: &ast::Directive, arg_name: &str) -> Option<i64> {
        directive
            .specified_argument_by_name(arg_name)
            .and_then(|value| match &**value {
                ast::Value::Int(int_val) => int_val.as_str().parse::<i64>().ok(),
                _ => None,
            })
    }

    /// Extracts a list of strings (or single string coerced as a 1-element list) from a directive argument.
    #[must_use]
    pub fn directive_arg_string_list(
        directive: &ast::Directive,
        arg_name: &str,
    ) -> Option<Vec<String>> {
        let value = directive.specified_argument_by_name(arg_name)?;
        if let Some(items) = value.as_list() {
            return Some(
                items
                    .iter()
                    .filter_map(|item| item.as_str().map(str::to_owned))
                    .collect(),
            );
        }
        value.as_str().map(|single| vec![single.to_owned()])
    }

    /// Returns `true` if the outer GraphQL type node is non-null (`T!` or `[T]!`).
    #[must_use]
    pub fn is_non_null(ty: &ast::Type) -> bool {
        matches!(ty, ast::Type::NonNullNamed(_) | ast::Type::NonNullList(_))
    }

    /// Returns `true` if the GraphQL type node is a list (`[T]` or `[T]!`).
    #[must_use]
    pub fn is_list(ty: &ast::Type) -> bool {
        matches!(ty, ast::Type::List(_) | ast::Type::NonNullList(_))
    }

    /// Unwraps any list and non-null wrappers and returns the inner named type name.
    #[must_use]
    pub fn unwrap_named_type(ty: &ast::Type) -> &str {
        ty.inner_named_type().as_str()
    }

    /// Parses `extension_sdl` as an AST document and merges all type system definitions
    /// and `extend ...` extensions into `schema` using Copy-on-Write (`Node::make_mut()`).
    pub fn merge_extensions(schema: &mut CompilerSchema, extension_sdl: &str) -> Result<()> {
        let doc = ast::Document::parse(extension_sdl, "extension.graphql")
            .map_err(|with_errs| diagnostics_to_error(&with_errs.errors))?;

        for def in doc.definitions {
            match def {
                ast::Definition::DirectiveDefinition(dir_def) => {
                    schema
                        .directive_definitions
                        .insert(dir_def.name.clone(), dir_def);
                }
                ast::Definition::SchemaDefinition(schema_def) => {
                    let target = schema.schema_definition.make_mut();
                    target.description = schema_def.description.clone();
                    for d in &schema_def.directives {
                        target.directives.push(Component::from(d.clone()));
                    }
                    for op in &schema_def.root_operations {
                        let (op_ty, named) = &**op;
                        assign_root_op(target, *op_ty, ComponentName::from(named));
                    }
                }
                ast::Definition::SchemaExtension(schema_ext) => {
                    let ext_id = ExtensionId::new(&schema_ext);
                    let origin = ComponentOrigin::Extension(ext_id);
                    let target = schema.schema_definition.make_mut();
                    for d in &schema_ext.directives {
                        target.directives.push(Component {
                            origin: origin.clone(),
                            node: d.clone(),
                        });
                    }
                    for op in &schema_ext.root_operations {
                        let (op_ty, named) = &**op;
                        assign_root_op(target, *op_ty, named.to_component(origin.clone()));
                    }
                }
                ast::Definition::ScalarTypeDefinition(scalar_def) => {
                    let node = ScalarType {
                        description: scalar_def.description.clone(),
                        name: scalar_def.name.clone(),
                        directives: scalar_def.directives.iter().cloned().collect(),
                    };
                    schema.types.insert(scalar_def.name.clone(), node.into());
                }
                ast::Definition::ObjectTypeDefinition(obj_def) => {
                    let node = ObjectType {
                        description: obj_def.description.clone(),
                        name: obj_def.name.clone(),
                        implements_interfaces: obj_def
                            .implements_interfaces
                            .iter()
                            .map(ComponentName::from)
                            .collect(),
                        directives: obj_def.directives.iter().cloned().collect(),
                        fields: obj_def
                            .fields
                            .iter()
                            .map(|f| (f.name.clone(), Component::from(f.clone())))
                            .collect(),
                    };
                    schema.types.insert(obj_def.name.clone(), node.into());
                }
                ast::Definition::InterfaceTypeDefinition(iface_def) => {
                    let node = InterfaceType {
                        description: iface_def.description.clone(),
                        name: iface_def.name.clone(),
                        implements_interfaces: iface_def
                            .implements_interfaces
                            .iter()
                            .map(ComponentName::from)
                            .collect(),
                        directives: iface_def.directives.iter().cloned().collect(),
                        fields: iface_def
                            .fields
                            .iter()
                            .map(|f| (f.name.clone(), Component::from(f.clone())))
                            .collect(),
                    };
                    schema.types.insert(iface_def.name.clone(), node.into());
                }
                ast::Definition::UnionTypeDefinition(union_def) => {
                    let node = UnionType {
                        description: union_def.description.clone(),
                        name: union_def.name.clone(),
                        directives: union_def.directives.iter().cloned().collect(),
                        members: union_def.members.iter().map(ComponentName::from).collect(),
                    };
                    schema.types.insert(union_def.name.clone(), node.into());
                }
                ast::Definition::EnumTypeDefinition(enum_def) => {
                    let node = EnumType {
                        description: enum_def.description.clone(),
                        name: enum_def.name.clone(),
                        directives: enum_def.directives.iter().cloned().collect(),
                        values: enum_def
                            .values
                            .iter()
                            .map(|v| (v.value.clone(), Component::from(v.clone())))
                            .collect(),
                    };
                    schema.types.insert(enum_def.name.clone(), node.into());
                }
                ast::Definition::InputObjectTypeDefinition(input_def) => {
                    let node = InputObjectType {
                        description: input_def.description.clone(),
                        name: input_def.name.clone(),
                        directives: input_def.directives.iter().cloned().collect(),
                        fields: input_def
                            .fields
                            .iter()
                            .map(|f| (f.name.clone(), Component::from(f.clone())))
                            .collect(),
                    };
                    schema.types.insert(input_def.name.clone(), node.into());
                }
                ast::Definition::ScalarTypeExtension(ext) => {
                    let origin = ComponentOrigin::Extension(ExtensionId::new(&ext));
                    let target = lookup_type_mut(schema, ext.name.as_str())?;
                    let ExtendedType::Scalar(node) = target else {
                        return Err(type_mismatch(&ext.name, "scalar"));
                    };
                    let inner = node.make_mut();
                    for d in &ext.directives {
                        inner.directives.push(Component {
                            origin: origin.clone(),
                            node: d.clone(),
                        });
                    }
                }
                ast::Definition::ObjectTypeExtension(ext) => {
                    let origin = ComponentOrigin::Extension(ExtensionId::new(&ext));
                    let target = lookup_type_mut(schema, ext.name.as_str())?;
                    let ExtendedType::Object(node) = target else {
                        return Err(type_mismatch(&ext.name, "object"));
                    };
                    let inner = node.make_mut();
                    for iface in &ext.implements_interfaces {
                        inner
                            .implements_interfaces
                            .insert(iface.to_component(origin.clone()));
                    }
                    for d in &ext.directives {
                        inner.directives.push(Component {
                            origin: origin.clone(),
                            node: d.clone(),
                        });
                    }
                    for f in &ext.fields {
                        inner.fields.insert(
                            f.name.clone(),
                            Component {
                                origin: origin.clone(),
                                node: f.clone(),
                            },
                        );
                    }
                }
                ast::Definition::InterfaceTypeExtension(ext) => {
                    let origin = ComponentOrigin::Extension(ExtensionId::new(&ext));
                    let target = lookup_type_mut(schema, ext.name.as_str())?;
                    let ExtendedType::Interface(node) = target else {
                        return Err(type_mismatch(&ext.name, "interface"));
                    };
                    let inner = node.make_mut();
                    for iface in &ext.implements_interfaces {
                        inner
                            .implements_interfaces
                            .insert(iface.to_component(origin.clone()));
                    }
                    for d in &ext.directives {
                        inner.directives.push(Component {
                            origin: origin.clone(),
                            node: d.clone(),
                        });
                    }
                    for f in &ext.fields {
                        inner.fields.insert(
                            f.name.clone(),
                            Component {
                                origin: origin.clone(),
                                node: f.clone(),
                            },
                        );
                    }
                }
                ast::Definition::UnionTypeExtension(ext) => {
                    let origin = ComponentOrigin::Extension(ExtensionId::new(&ext));
                    let target = lookup_type_mut(schema, ext.name.as_str())?;
                    let ExtendedType::Union(node) = target else {
                        return Err(type_mismatch(&ext.name, "union"));
                    };
                    let inner = node.make_mut();
                    for d in &ext.directives {
                        inner.directives.push(Component {
                            origin: origin.clone(),
                            node: d.clone(),
                        });
                    }
                    for m in &ext.members {
                        inner.members.insert(m.to_component(origin.clone()));
                    }
                }
                ast::Definition::EnumTypeExtension(ext) => {
                    let origin = ComponentOrigin::Extension(ExtensionId::new(&ext));
                    let target = lookup_type_mut(schema, ext.name.as_str())?;
                    let ExtendedType::Enum(node) = target else {
                        return Err(type_mismatch(&ext.name, "enum"));
                    };
                    let inner = node.make_mut();
                    for d in &ext.directives {
                        inner.directives.push(Component {
                            origin: origin.clone(),
                            node: d.clone(),
                        });
                    }
                    for v in &ext.values {
                        inner.values.insert(
                            v.value.clone(),
                            Component {
                                origin: origin.clone(),
                                node: v.clone(),
                            },
                        );
                    }
                }
                ast::Definition::InputObjectTypeExtension(ext) => {
                    let origin = ComponentOrigin::Extension(ExtensionId::new(&ext));
                    let target = lookup_type_mut(schema, ext.name.as_str())?;
                    let ExtendedType::InputObject(node) = target else {
                        return Err(type_mismatch(&ext.name, "input object"));
                    };
                    let inner = node.make_mut();
                    for d in &ext.directives {
                        inner.directives.push(Component {
                            origin: origin.clone(),
                            node: d.clone(),
                        });
                    }
                    for f in &ext.fields {
                        inner.fields.insert(
                            f.name.clone(),
                            Component {
                                origin: origin.clone(),
                                node: f.clone(),
                            },
                        );
                    }
                }
                ast::Definition::OperationDefinition(_) | ast::Definition::FragmentDefinition(_) => {
                    return Err(MeridiasBeaconError::definition(
                        "Cannot merge executable operation or fragment into schema AST",
                    ));
                }
            }
        }

        Ok(())
    }
}

fn assign_root_op(
    schema_def: &mut apollo_compiler::schema::SchemaDefinition,
    op_ty: OperationType,
    name: ComponentName,
) {
    match op_ty {
        OperationType::Query => schema_def.query = Some(name),
        OperationType::Mutation => schema_def.mutation = Some(name),
        OperationType::Subscription => schema_def.subscription = Some(name),
    }
}

fn lookup_type_mut<'a>(schema: &'a mut Schema, name: &str) -> Result<&'a mut ExtendedType> {
    schema.types.get_mut(name).ok_or_else(|| {
        MeridiasBeaconError::definition(format!("Cannot extend undefined GraphQL type `{name}`"))
    })
}

fn type_mismatch(name: &apollo_compiler::Name, expected_kind: &str) -> MeridiasBeaconError {
    MeridiasBeaconError::definition(format!(
        "Cannot apply {expected_kind} extension to `{name}`: incompatible type kind"
    ))
}
