//! GraphQL enum mapping (`GraphQLEnum`, `LaravelEnumType`) and `inventory` registration.

use std::collections::BTreeMap;
use std::fmt;
use std::sync::Arc;

use apollo_compiler::schema::EnumType;
use serde_json::Value as JsonValue;

use crate::ast::ASTHelper;
use crate::provider::MeridiasBeaconRegistry;

/// Metadata for a single GraphQL enum value mapped to an internal Rust/DB value.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EnumVariantMeta {
    /// Exact member name exposed in GraphQL SDL (e.g. `"PUBLISHED"`).
    pub graphql_name: String,
    /// Underlying internal value (e.g. `"published"` or `1`).
    pub value: JsonValue,
}

/// Contract implemented by Rust enums exposed to GraphQL via `#[meridias_beacon::enum_type]`
/// or [`LaravelEnumType`].
pub trait GraphQLEnum: Send + Sync + fmt::Debug {
    /// Exact GraphQL enum type name in SDL.
    fn name(&self) -> &str;

    /// Ordered list of enum variants and their mapped internal values.
    fn variants(&self) -> &[EnumVariantMeta];

    /// Maps an incoming GraphQL enum member name to its internal value.
    fn resolve_graphql_name(&self, graphql_name: &str) -> Option<JsonValue> {
        self.variants()
            .iter()
            .find(|v| v.graphql_name == graphql_name)
            .map(|v| v.value.clone())
    }

    /// Maps an internal Rust/DB value back to its GraphQL enum member name.
    fn to_graphql_name(&self, value: &JsonValue) -> Option<&str> {
        self.variants()
            .iter()
            .find(|v| &v.value == value)
            .map(|v| v.graphql_name.as_str())
    }
}

/// Auto-discovered GraphQL enum entry submitted via `inventory::submit!`.
#[derive(Clone)]
pub struct EnumRegistration {
    /// Exact GraphQL enum type name.
    pub name: &'static str,
    /// Factory constructing the [`GraphQLEnum`] descriptor.
    pub factory: fn() -> Arc<dyn GraphQLEnum>,
}

impl fmt::Debug for EnumRegistration {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("EnumRegistration")
            .field("name", &self.name)
            .finish_non_exhaustive()
    }
}

inventory::collect!(EnumRegistration);

/// Dynamic/builder-friendly [`GraphQLEnum`] implementation supporting `@enum(value: ...)`.
///
/// Mirrors `Nuwave\Lighthouse\Schema\Types\LaravelEnumType`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LaravelEnumType {
    name: String,
    variants: Vec<EnumVariantMeta>,
}

impl LaravelEnumType {
    /// Creates an empty [`LaravelEnumType`] named `name`.
    #[must_use]
    pub fn new(name: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            variants: Vec::new(),
        }
    }

    /// Adds a variant mapping `graphql_name` <-> `value`.
    #[must_use]
    pub fn variant(mut self, graphql_name: impl Into<String>, value: impl Into<JsonValue>) -> Self {
        self.variants.push(EnumVariantMeta {
            graphql_name: graphql_name.into(),
            value: value.into(),
        });
        self
    }

    /// Builds a [`LaravelEnumType`] by inspecting `@enum(value: "...")` directives on an
    /// `apollo_compiler::schema::EnumType`. Variants without `@enum` default to their GraphQL name.
    #[must_use]
    pub fn from_schema_enum(enum_def: &EnumType) -> Self {
        let mut instance = Self::new(enum_def.name.as_str());
        for (member_name, member_def) in &enum_def.values {
            let internal = ASTHelper::find_directive(&member_def.directives, "enum")
                .and_then(|dir| ASTHelper::directive_arg_string(dir, "value"))
                .unwrap_or_else(|| member_name.as_str().to_owned());
            instance = instance.variant(member_name.as_str(), JsonValue::String(internal));
        }
        instance
    }
}

impl GraphQLEnum for LaravelEnumType {
    fn name(&self) -> &str {
        &self.name
    }

    fn variants(&self) -> &[EnumVariantMeta] {
        &self.variants
    }
}

/// Consolidated registry of [`GraphQLEnum`] descriptors from `inventory` and explicit overrides.
#[derive(Debug, Clone, Default)]
pub struct EnumRegistry {
    enums: BTreeMap<String, Arc<dyn GraphQLEnum>>,
}

impl EnumRegistry {
    /// Creates an empty [`EnumRegistry`].
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Builds an [`EnumRegistry`] populated from `inventory` auto-discovery.
    #[must_use]
    pub fn from_inventory() -> Self {
        let mut registry = Self::new();
        for entry in inventory::iter::<EnumRegistration> {
            registry.register((entry.factory)());
        }
        registry
    }

    /// Builds an [`EnumRegistry`] merging `inventory` discovery with explicit overrides
    /// stored on [`MeridiasBeaconRegistry`].
    #[must_use]
    pub fn from_meridias_beacon_registry(lighthouse: &MeridiasBeaconRegistry) -> Self {
        let mut registry = Self::from_inventory();
        for (name, enum_impl) in &lighthouse.enums {
            registry
                .enums
                .insert(name.clone(), Arc::clone(enum_impl));
        }
        registry
    }

    /// Registers or replaces a [`GraphQLEnum`].
    pub fn register(&mut self, enum_type: Arc<dyn GraphQLEnum>) {
        self.enums.insert(enum_type.name().to_owned(), enum_type);
    }

    /// Looks up a registered [`GraphQLEnum`] by exact SDL enum name.
    #[must_use]
    pub fn get(&self, name: &str) -> Option<&Arc<dyn GraphQLEnum>> {
        self.enums.get(name)
    }

    /// Returns the number of registered enums.
    #[must_use]
    pub fn len(&self) -> usize {
        self.enums.len()
    }

    /// Returns `true` if no enums are registered.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.enums.is_empty()
    }
}
