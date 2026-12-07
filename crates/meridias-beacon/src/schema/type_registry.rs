//! Type registry tracking built-in, Lighthouse default, SDL, and dynamically generated types.

use std::collections::{BTreeMap, HashSet};
use std::sync::OnceLock;

use apollo_compiler::Schema;
use apollo_compiler::ast::NamedType;
use apollo_compiler::schema::ExtendedType;

use crate::error::{MeridiasBeaconError, Result};

/// Origin category for a GraphQL type tracked in [`TypeRegistry`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TypeOrigin {
    /// GraphQL specification built-in scalar (`Int`, `Float`, `String`, `Boolean`, `ID`).
    BuiltIn,
    /// Lighthouse built-in scalar or enum from `default-schema.graphql` (`DateTime`, `SortOrder`, ...).
    LighthouseDefault,
    /// User-defined type parsed from application `.graphql` SDL files.
    Sdl,
    /// Dynamically generated type (e.g. `*Paginator`, `*Connection`, `WhereConditions`).
    Dynamic,
}

/// Entry stored in [`TypeRegistry`].
#[derive(Debug, Clone)]
pub struct RegisteredType {
    /// Exact GraphQL type name.
    pub name: String,
    /// Where this type definition originated.
    pub origin: TypeOrigin,
    /// `apollo-compiler` semantic type definition.
    pub definition: ExtendedType,
}

/// Registry of GraphQL types across built-ins, `default-schema.graphql`, user SDL,
/// and AST-manipulator-generated types.
#[derive(Debug, Clone)]
pub struct TypeRegistry {
    types: BTreeMap<String, RegisteredType>,
}

impl Default for TypeRegistry {
    fn default() -> Self {
        Self::new()
    }
}

impl TypeRegistry {
    /// Creates a [`TypeRegistry`] pre-populated with GraphQL built-in scalars and
    /// Lighthouse's `default-schema.graphql` types.
    #[must_use]
    pub fn new() -> Self {
        let base_schema = Schema::parse(crate::DEFAULT_SCHEMA, "default-schema.graphql")
            .unwrap_or_else(|with_errs| with_errs.partial);

        let mut types = BTreeMap::new();
        let default_names = lighthouse_default_type_names();
        for (name, def) in &base_schema.types {
            let key = name.as_str();
            if key.starts_with("__") {
                continue;
            }
            let origin = if is_spec_builtin_scalar(key) {
                TypeOrigin::BuiltIn
            } else if default_names.contains(key) {
                TypeOrigin::LighthouseDefault
            } else {
                continue;
            };
            types.insert(
                key.to_owned(),
                RegisteredType {
                    name: key.to_owned(),
                    origin,
                    definition: def.clone(),
                },
            );
        }

        Self { types }
    }

    /// Indexes all non-introspection types present in `schema`, preserving `BuiltIn`
    /// and `LighthouseDefault` origins and marking user types as [`TypeOrigin::Sdl`].
    #[must_use]
    pub fn from_schema(schema: &Schema) -> Self {
        let mut registry = Self::new();
        let default_names = lighthouse_default_type_names();

        for (name, def) in &schema.types {
            let key = name.as_str();
            if key.starts_with("__") {
                continue;
            }
            let origin = if is_spec_builtin_scalar(key) {
                TypeOrigin::BuiltIn
            } else if default_names.contains(key) {
                TypeOrigin::LighthouseDefault
            } else {
                TypeOrigin::Sdl
            };
            registry.types.insert(
                key.to_owned(),
                RegisteredType {
                    name: key.to_owned(),
                    origin,
                    definition: def.clone(),
                },
            );
        }

        registry
    }

    /// Registers (or replaces) a dynamically generated [`ExtendedType`].
    pub fn register_dynamic(&mut self, definition: ExtendedType) {
        let name = extended_type_name(&definition).to_owned();
        self.types.insert(
            name.clone(),
            RegisteredType {
                name,
                origin: TypeOrigin::Dynamic,
                definition,
            },
        );
    }

    /// Parses an SDL type-definition snippet and registers all declared types as
    /// [`TypeOrigin::Dynamic`], returning their names.
    pub fn register_dynamic_sdl(&mut self, sdl: &str) -> Result<Vec<String>> {
        let parsed = Schema::builder()
            .ignore_builtin_redefinitions()
            .parse(sdl, "dynamic-types.graphql")
            .build()
            .map_err(|with_errs| {
                let msg = with_errs
                    .errors
                    .iter()
                    .next()
                    .map_or_else(|| "Invalid dynamic type SDL".to_owned(), |d| d.to_string());
                MeridiasBeaconError::definition(msg)
            })?;

        let default_names = lighthouse_default_type_names();
        let mut added = Vec::new();
        for (name, def) in parsed.types {
            let key = name.as_str();
            if key.starts_with("__") || is_spec_builtin_scalar(key) || default_names.contains(key) {
                continue;
            }
            let owned = key.to_owned();
            self.types.insert(
                owned.clone(),
                RegisteredType {
                    name: owned.clone(),
                    origin: TypeOrigin::Dynamic,
                    definition: def,
                },
            );
            added.push(owned);
        }
        Ok(added)
    }

    /// Looks up a registered type by its exact GraphQL name.
    #[must_use]
    pub fn get(&self, name: &str) -> Option<&RegisteredType> {
        self.types.get(name)
    }

    /// Returns `true` if a type with the given exact name is registered.
    #[must_use]
    pub fn contains(&self, name: &str) -> bool {
        self.types.contains_key(name)
    }

    /// Returns all registered type names in deterministic order.
    #[must_use]
    pub fn names(&self) -> Vec<&str> {
        self.types.keys().map(String::as_str).collect()
    }

    /// Returns an iterator over all registered [`RegisteredType`] entries.
    pub fn iter(&self) -> impl Iterator<Item = &RegisteredType> {
        self.types.values()
    }

    /// Returns an iterator over all dynamically generated types.
    pub fn dynamic_types(&self) -> impl Iterator<Item = &RegisteredType> {
        self.types
            .values()
            .filter(|entry| entry.origin == TypeOrigin::Dynamic)
    }

    /// Returns the number of registered types.
    #[must_use]
    pub fn len(&self) -> usize {
        self.types.len()
    }

    /// Returns `true` if no types are registered.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.types.is_empty()
    }

    /// Merges all [`TypeOrigin::Dynamic`] types from this registry into `schema`.
    pub fn sync_dynamic_to_schema(&self, schema: &mut Schema) -> Result<()> {
        for entry in self.dynamic_types() {
            let named = NamedType::new(&entry.name).map_err(|err| {
                MeridiasBeaconError::definition(format!("Invalid GraphQL type name `{}`: {err}", entry.name))
            })?;
            schema.types.insert(named, entry.definition.clone());
        }
        Ok(())
    }
}

fn extended_type_name(ty: &ExtendedType) -> &str {
    match ty {
        ExtendedType::Scalar(s) => s.name.as_str(),
        ExtendedType::Object(o) => o.name.as_str(),
        ExtendedType::Interface(i) => i.name.as_str(),
        ExtendedType::Union(u) => u.name.as_str(),
        ExtendedType::Enum(e) => e.name.as_str(),
        ExtendedType::InputObject(i) => i.name.as_str(),
    }
}

fn is_spec_builtin_scalar(name: &str) -> bool {
    matches!(name, "Int" | "Float" | "String" | "Boolean" | "ID")
}

fn lighthouse_default_type_names() -> &'static HashSet<String> {
    static NAMES: OnceLock<HashSet<String>> = OnceLock::new();
    NAMES.get_or_init(|| {
        let parsed = Schema::parse(crate::DEFAULT_SCHEMA, "default-schema.graphql")
            .unwrap_or_else(|with_errs| with_errs.partial);
        parsed
            .types
            .keys()
            .map(|n| n.as_str().to_owned())
            .filter(|n| !n.starts_with("__") && !is_spec_builtin_scalar(n))
            .collect()
    })
}
