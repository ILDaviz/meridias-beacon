//! Built-in and custom GraphQL scalar types (`Date`, `DateTime`, `Upload`, enums, registry).

pub mod date;
pub mod enum_type;
pub mod mixed;
pub mod upload;

use std::any::Any;
use std::collections::BTreeMap;
use std::fmt;
use std::sync::Arc;

use apollo_compiler::ast;
use serde_json::Value as JsonValue;

use crate::error::{MeridiasBeaconError, Result};
use crate::execution::ResolvedValue;
use crate::provider::{MeridiasBeaconRegistry, ScalarRegistration};

pub use date::{
    Date, DateFormat, DateScalar, DateTime, DateTimeTz, DateTimeUtc, format_date, format_datetime,
    format_datetime_tz, format_datetime_utc, parse_date, parse_datetime, parse_datetime_tz,
    parse_datetime_utc,
};
pub use enum_type::{EnumRegistration, EnumRegistry, EnumVariantMeta, GraphQLEnum, LaravelEnumType};
pub use mixed::MixedScalar;
pub use upload::{Upload, UploadedFile};

/// Contract implemented by GraphQL scalar types (built-in and `#[meridias_beacon::scalar]`).
pub trait GraphQLScalar: Send + Sync + fmt::Debug {
    /// Exact GraphQL scalar type name in SDL.
    fn name(&self) -> &str;

    /// Serializes a resolved value into GraphQL JSON output.
    fn serialize(&self, value: &ResolvedValue) -> Result<JsonValue>;

    /// Validates and coerces a JSON variable/argument value into canonical scalar input.
    fn parse_value(&self, value: &JsonValue) -> Result<JsonValue>;

    /// Validates and coerces a GraphQL AST literal value into canonical scalar input.
    fn parse_literal(&self, literal: &ast::Value) -> Result<JsonValue> {
        let json = ast_literal_to_json(literal)?;
        self.parse_value(&json)
    }
}

/// Converts a GraphQL AST literal [`ast::Value`] into a `serde_json::Value`.
pub fn ast_literal_to_json(literal: &ast::Value) -> Result<JsonValue> {
    match literal {
        ast::Value::Null => Ok(JsonValue::Null),
        ast::Value::Boolean(b) => Ok(JsonValue::Bool(*b)),
        ast::Value::String(s) => Ok(JsonValue::String(s.clone())),
        ast::Value::Enum(e) => Ok(JsonValue::String(e.as_str().to_owned())),
        ast::Value::Int(i) => {
            if let Ok(n) = i.as_str().parse::<i64>() {
                Ok(JsonValue::from(n))
            } else {
                Ok(JsonValue::String(i.as_str().to_owned()))
            }
        }
        ast::Value::Float(f) => f
            .try_to_f64()
            .ok()
            .and_then(serde_json::Number::from_f64)
            .map(JsonValue::Number)
            .ok_or_else(|| MeridiasBeaconError::Execution("Invalid float literal".to_owned())),
        ast::Value::List(items) => {
            let mut out = Vec::with_capacity(items.len());
            for item in items {
                out.push(ast_literal_to_json(item)?);
            }
            Ok(JsonValue::Array(out))
        }
        ast::Value::Object(entries) => {
            let mut map = serde_json::Map::new();
            for (k, v) in entries {
                map.insert(k.as_str().to_owned(), ast_literal_to_json(v)?);
            }
            Ok(JsonValue::Object(map))
        }
        ast::Value::Variable(var) => Err(MeridiasBeaconError::Execution(format!(
            "Unresolved variable `${}` in scalar literal",
            var.as_str()
        ))),
    }
}

/// Type-erases a [`GraphQLScalar`] for storage in `ScalarRegistration` / `RegisteredScalar`.
#[must_use]
pub fn box_scalar<S: GraphQLScalar + 'static>(scalar: S) -> Arc<dyn Any + Send + Sync> {
    let erased: Arc<dyn GraphQLScalar> = Arc::new(scalar);
    Arc::new(erased)
}

/// Extracts an `Arc<dyn GraphQLScalar>` stored via [`box_scalar`].
#[must_use]
pub fn unbox_scalar(meta: &(dyn Any + Send + Sync)) -> Option<Arc<dyn GraphQLScalar>> {
    meta.downcast_ref::<Arc<dyn GraphQLScalar>>().map(Arc::clone)
}

/// Registry mapping GraphQL scalar names (and `@scalar(class: ...)` names) to
/// [`GraphQLScalar`] implementations.
#[derive(Debug, Clone, Default)]
pub struct ScalarRegistry {
    scalars: BTreeMap<String, Arc<dyn GraphQLScalar>>,
    class_aliases: BTreeMap<String, String>,
}

impl ScalarRegistry {
    /// Creates an empty [`ScalarRegistry`].
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Creates a [`ScalarRegistry`] pre-populated with Lighthouse's built-in scalars:
    /// `Date`, `DateTime`, `DateTimeTz`, `DateTimeUtc`, and `Upload`.
    #[must_use]
    pub fn with_builtins() -> Self {
        let mut registry = Self::new();
        registry.register(Arc::new(Date));
        registry.register(Arc::new(DateTime));
        registry.register(Arc::new(DateTimeTz));
        registry.register(Arc::new(DateTimeUtc));
        registry.register(Arc::new(Upload));
        registry.register(Arc::new(MixedScalar));
        registry
    }

    /// Creates a [`ScalarRegistry`] with built-ins plus `inventory`-discovered scalars.
    #[must_use]
    pub fn from_inventory() -> Self {
        let mut registry = Self::with_builtins();
        for entry in inventory::iter::<ScalarRegistration> {
            if let Some(meta) = (entry.metadata)()
                && let Some(scalar) = unbox_scalar(&*meta)
            {
                registry.register_under(entry.name, scalar);
            }
        }
        registry
    }

    /// Creates a [`ScalarRegistry`] merging built-ins, `inventory`, and explicit
    /// scalar registrations from [`MeridiasBeaconRegistry`] (explicit wins on conflicts).
    #[must_use]
    pub fn from_meridias_beacon_registry(lighthouse: &MeridiasBeaconRegistry) -> Self {
        let mut registry = Self::from_inventory();
        for (name, entry) in &lighthouse.scalars {
            if let Some(meta) = &entry.metadata
                && let Some(scalar) = unbox_scalar(&**meta)
            {
                registry.register_under(name.clone(), scalar);
            }
        }
        for (sdl_name, scalar) in &lighthouse.scalar_instances {
            registry.register_under(sdl_name.clone(), Arc::clone(scalar));
        }
        registry
    }

    /// Registers a [`GraphQLScalar`] under its own [`GraphQLScalar::name`].
    pub fn register(&mut self, scalar: Arc<dyn GraphQLScalar>) {
        let name = scalar.name().to_owned();
        self.scalars.insert(name, scalar);
    }

    /// Registers a [`GraphQLScalar`] under an explicit SDL/class name (as well as its own name).
    pub fn register_under(&mut self, name: impl Into<String>, scalar: Arc<dyn GraphQLScalar>) {
        let key = name.into();
        let own = scalar.name().to_owned();
        self.scalars.insert(key.clone(), Arc::clone(&scalar));
        if own != key {
            self.class_aliases.insert(own, key);
        }
    }

    /// Looks up a scalar by exact SDL type name or `@scalar(class: ...)` identifier.
    #[must_use]
    pub fn get(&self, name: &str) -> Option<&Arc<dyn GraphQLScalar>> {
        self.scalars
            .get(name)
            .or_else(|| self.class_aliases.get(name).and_then(|k| self.scalars.get(k)))
    }

    /// Returns the number of registered scalar entries.
    #[must_use]
    pub fn len(&self) -> usize {
        self.scalars.len()
    }

    /// Returns `true` if no scalars are registered.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.scalars.is_empty()
    }
}
