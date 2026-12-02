//! Clean SDL printer built on `apollo-compiler` with configurable filtering.

use std::collections::HashSet;
use std::sync::OnceLock;

use apollo_compiler::Schema;
use apollo_compiler::schema::ExtendedType;

/// Options controlling what definitions [`SchemaPrinter`] includes in its SDL output.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SchemaPrintOptions {
    /// Include GraphQL built-in introspection types (`__Schema`, `__Type`, ...) and scalars.
    pub include_builtins: bool,
    /// Include Lighthouse's built-in directives and helper types from `default-schema.graphql`.
    pub include_lighthouse_defaults: bool,
    /// Include directive applications on schema definitions/types/fields in the printed SDL.
    pub include_directives: bool,
}

impl Default for SchemaPrintOptions {
    fn default() -> Self {
        Self {
            include_builtins: false,
            include_lighthouse_defaults: false,
            include_directives: true,
        }
    }
}

impl SchemaPrintOptions {
    /// Prints only application-defined types and fields without built-ins or Lighthouse default declarations.
    #[must_use]
    pub const fn clean() -> Self {
        Self {
            include_builtins: false,
            include_lighthouse_defaults: false,
            include_directives: true,
        }
    }

    /// Prints the complete schema including Lighthouse default directives and built-in definitions.
    #[must_use]
    pub const fn full() -> Self {
        Self {
            include_builtins: true,
            include_lighthouse_defaults: true,
            include_directives: true,
        }
    }
}

/// Formats an `apollo_compiler::Schema` back into GraphQL SDL.
#[derive(Debug, Default, Clone, Copy)]
pub struct SchemaPrinter;

impl SchemaPrinter {
    /// Prints `schema` using the provided [`SchemaPrintOptions`].
    #[must_use]
    pub fn print(schema: &Schema, options: SchemaPrintOptions) -> String {
        if options.include_builtins && options.include_lighthouse_defaults && options.include_directives {
            return schema.serialize().to_string();
        }

        let mut cloned = schema.clone();

        if !options.include_builtins {
            cloned.types.retain(|name, ty| {
                if name.as_str().starts_with("__") {
                    return false;
                }
                if is_spec_builtin_scalar(name.as_str()) {
                    return false;
                }
                let _ = ty;
                true
            });
            cloned
                .directive_definitions
                .retain(|name, _| !is_spec_builtin_directive(name.as_str()));
        }

        if !options.include_lighthouse_defaults {
            let defaults = default_schema_symbols();
            cloned
                .directive_definitions
                .retain(|name, _| !defaults.directives.contains(name.as_str()));

            let referenced = collect_referenced_type_names(&cloned, &defaults.types);
            cloned.types.retain(|name, _| {
                !defaults.types.contains(name.as_str()) || referenced.contains(name.as_str())
            });
        }

        if !options.include_directives {
            strip_directive_applications(&mut cloned);
        }

        cloned.serialize().to_string()
    }
}

struct DefaultSymbols {
    directives: HashSet<String>,
    types: HashSet<String>,
}

fn default_schema_symbols() -> &'static DefaultSymbols {
    static SYMBOLS: OnceLock<DefaultSymbols> = OnceLock::new();
    SYMBOLS.get_or_init(|| {
        let parsed = Schema::parse(crate::DEFAULT_SCHEMA, "default-schema.graphql")
            .unwrap_or_else(|with_errs| with_errs.partial);

        let directives = parsed
            .directive_definitions
            .keys()
            .filter(|name| !is_spec_builtin_directive(name.as_str()))
            .map(|name| name.as_str().to_owned())
            .collect();

        let types = parsed
            .types
            .keys()
            .filter(|name| !name.as_str().starts_with("__") && !is_spec_builtin_scalar(name.as_str()))
            .map(|name| name.as_str().to_owned())
            .collect();

        DefaultSymbols { directives, types }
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
    referenced
}

fn strip_directive_applications(schema: &mut Schema) {
    schema.schema_definition.make_mut().directives.0.clear();

    for ty in schema.types.values_mut() {
        match ty {
            ExtendedType::Scalar(node) => {
                node.make_mut().directives.0.clear();
            }
            ExtendedType::Object(node) => {
                let obj = node.make_mut();
                obj.directives.0.clear();
                for field in obj.fields.values_mut() {
                    let f = field.make_mut();
                    f.directives.0.clear();
                    for arg in &mut f.arguments {
                        arg.make_mut().directives.0.clear();
                    }
                }
            }
            ExtendedType::Interface(node) => {
                let iface = node.make_mut();
                iface.directives.0.clear();
                for field in iface.fields.values_mut() {
                    let f = field.make_mut();
                    f.directives.0.clear();
                    for arg in &mut f.arguments {
                        arg.make_mut().directives.0.clear();
                    }
                }
            }
            ExtendedType::Union(node) => {
                node.make_mut().directives.0.clear();
            }
            ExtendedType::Enum(node) => {
                let enum_ty = node.make_mut();
                enum_ty.directives.0.clear();
                for val in enum_ty.values.values_mut() {
                    val.make_mut().directives.0.clear();
                }
            }
            ExtendedType::InputObject(node) => {
                let input = node.make_mut();
                input.directives.0.clear();
                for field in input.fields.values_mut() {
                    field.make_mut().directives.0.clear();
                }
            }
        }
    }
}
