//! Validator contracts (`Validator`, `AsyncValidationRule`, `LaravelRuleAdapter`),
//! boxing helpers (`box_validator`, `unbox_validator`), `RegisteredValidator`, and
//! `ValidatorRegistry` (merging `inventory` auto-discovery with explicit overrides).

use std::any::Any;
use std::collections::BTreeMap;
use std::fmt;
use std::sync::Arc;

use async_trait::async_trait;
use laravel::validation::{Rule, Rules, ValidationError, ValidationRule};
use serde_json::{Map as JsonMap, Value as JsonValue};

use crate::error::{MeridiasBeaconError, Result};
use crate::provider::{MeridiasBeaconRegistry, ValidatorRegistration};

/// Asynchronous custom validation rule usable inside [`Validator::async_rules`] or registered
/// by name on [`MeridiasBeaconServiceProvider`](crate::provider::MeridiasBeaconServiceProvider).
#[async_trait]
pub trait AsyncValidationRule: Send + Sync + fmt::Debug {
    /// Exact rule name (e.g. `"not_reserved"` or `"valid_coupon"`).
    fn name(&self) -> &str;

    /// Validates `value` at dotted `attribute` path with access to the full argument map.
    ///
    /// - Return `Ok(None)` when valid.
    /// - Return `Ok(Some(message))` when validation fails for `attribute`.
    /// - Return `Err(err)` for unexpected runtime/database failures.
    async fn validate(
        &self,
        attribute: &str,
        value: &JsonValue,
        all_args: &JsonMap<String, JsonValue>,
    ) -> Result<Option<String>>;
}

/// Adapter bridging any `laravel::validation::ValidationRule` into an [`AsyncValidationRule`].
pub struct LaravelRuleAdapter<R> {
    name: String,
    rule: R,
}

impl<R> fmt::Debug for LaravelRuleAdapter<R> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("LaravelRuleAdapter")
            .field("name", &self.name)
            .finish_non_exhaustive()
    }
}

impl<R> LaravelRuleAdapter<R>
where
    R: ValidationRule + Clone + Send + Sync + 'static,
{
    /// Wraps a `laravel::validation::ValidationRule` under `name`.
    #[must_use]
    pub fn new(name: impl Into<String>, rule: R) -> Self {
        Self {
            name: name.into(),
            rule,
        }
    }
}

#[async_trait]
impl<R> AsyncValidationRule for LaravelRuleAdapter<R>
where
    R: ValidationRule + Clone + Send + Sync + 'static,
{
    fn name(&self) -> &str {
        &self.name
    }

    async fn validate(
        &self,
        attribute: &str,
        _value: &JsonValue,
        all_args: &JsonMap<String, JsonValue>,
    ) -> Result<Option<String>> {
        let rules = Rules::new().field(attribute.to_owned(), [Rule::custom(self.rule.clone())]);
        match rules.validate(all_args).await {
            Ok(()) => Ok(None),
            Err(ValidationError::Invalid(invalid)) => {
                let first = invalid
                    .errors()
                    .get(attribute)
                    .and_then(|msgs| msgs.first())
                    .cloned()
                    .or_else(|| {
                        invalid
                            .errors()
                            .values()
                            .flatten()
                            .next()
                            .cloned()
                    })
                    .unwrap_or_else(|| format!("The {attribute} field is invalid."));
                Ok(Some(first))
            }
            Err(ValidationError::Failed(err)) => Err(MeridiasBeaconError::Execution(format!(
                "Laravel validation rule `{}` failed: {err}",
                self.name
            ))),
        }
    }
}

/// GraphQL input validator contract matching `nuwave/lighthouse`'s `Validation\Validator`.
///
/// Typically paired with `#[meridias_beacon::validator]` for automatic `inventory` discovery.
pub trait Validator: Send + Sync + fmt::Debug {
    /// Returns the Laravel-style rule lists keyed by argument/input-field path.
    fn rules(&self, args: &JsonMap<String, JsonValue>) -> BTreeMap<String, Vec<String>>;

    /// Optional custom error messages keyed by `"<field>.<rule>"` or `"<rule>"`.
    fn messages(&self) -> BTreeMap<String, String> {
        BTreeMap::new()
    }

    /// Optional human-readable `:attribute` labels keyed by field path.
    fn attributes(&self) -> BTreeMap<String, String> {
        BTreeMap::new()
    }

    /// Optional async custom validation rules keyed by field path.
    fn async_rules(&self) -> BTreeMap<String, Vec<Arc<dyn AsyncValidationRule>>> {
        BTreeMap::new()
    }

    /// Optional native `laravel::validation::Rules` evaluated against the argument object.
    fn laravel_rules(&self, _args: &JsonMap<String, JsonValue>) -> Option<Rules> {
        None
    }
}

/// Trait for validators that can be registered explicitly via
/// [`MeridiasBeaconServiceProvider::register_validator`](crate::provider::MeridiasBeaconServiceProvider::register_validator).
///
/// Implemented automatically by `#[meridias_beacon::validator]`.
pub trait RegisteredValidator: Send + Sync + 'static {
    /// Exact validator name referenced by `@validator(class: "...")` or default naming.
    fn validator_name() -> &'static str;

    /// Optional type-erased validator instance created with [`box_validator`].
    fn validator_metadata() -> Option<Arc<dyn Any + Send + Sync>> {
        None
    }
}

/// Wrapper storing a boxed [`Validator`] trait object inside `ComponentEntry::metadata`
/// and `ValidatorRegistration::metadata`.
#[derive(Clone)]
struct BoxedValidator(Arc<dyn Validator>);

impl fmt::Debug for BoxedValidator {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("BoxedValidator").field(&self.0).finish()
    }
}

/// Boxes a concrete [`Validator`] into `Arc<dyn Any + Send + Sync>` for `inventory` / registry storage.
#[must_use]
pub fn box_validator<V: Validator + 'static>(validator: V) -> Arc<dyn Any + Send + Sync> {
    Arc::new(BoxedValidator(Arc::new(validator)))
}

/// Extracts a [`Validator`] trait object previously stored via [`box_validator`].
#[must_use]
pub fn unbox_validator(metadata: &(dyn Any + Send + Sync)) -> Option<Arc<dyn Validator>> {
    metadata
        .downcast_ref::<BoxedValidator>()
        .map(|boxed| Arc::clone(&boxed.0))
}

/// Registry mapping exact validator names to [`Validator`] implementations.
#[derive(Clone, Default)]
pub struct ValidatorRegistry {
    validators: BTreeMap<String, Arc<dyn Validator>>,
}

impl fmt::Debug for ValidatorRegistry {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ValidatorRegistry")
            .field("validators", &self.validators.keys().collect::<Vec<_>>())
            .finish()
    }
}

impl ValidatorRegistry {
    /// Creates an empty [`ValidatorRegistry`].
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Builds a [`ValidatorRegistry`] populated from `inventory::iter::<ValidatorRegistration>`.
    #[must_use]
    pub fn from_inventory() -> Self {
        let mut reg = Self::new();
        for entry in inventory::iter::<ValidatorRegistration> {
            if let Some(meta) = (entry.metadata)()
                && let Some(validator) = unbox_validator(meta.as_ref())
            {
                reg.validators.insert(entry.name.to_owned(), validator);
            }
        }
        reg
    }

    /// Builds a [`ValidatorRegistry`] from a [`MeridiasBeaconRegistry`] (combining discovered
    /// `ComponentEntry` metadata and explicit `validator_instances`).
    #[must_use]
    pub fn from_registry(registry: &MeridiasBeaconRegistry) -> Self {
        let mut reg = Self::new();
        for (name, entry) in &registry.validators {
            if let Some(meta) = &entry.metadata
                && let Some(validator) = unbox_validator(meta.as_ref())
            {
                reg.validators.insert(name.clone(), validator);
            }
        }
        for (name, validator) in &registry.validator_instances {
            reg.validators.insert(name.clone(), Arc::clone(validator));
        }
        reg
    }

    /// Registers (or overrides) a [`Validator`] under `name`.
    pub fn register(&mut self, name: impl Into<String>, validator: Arc<dyn Validator>) {
        self.validators.insert(name.into(), validator);
    }

    /// Registers a concrete [`Validator`] + [`RegisteredValidator`] implementation.
    pub fn register_typed<V: Validator + Default + RegisteredValidator>(&mut self) {
        self.validators
            .insert(V::validator_name().to_owned(), Arc::new(V::default()));
    }

    /// Looks up a registered [`Validator`] by exact name.
    #[must_use]
    pub fn get(&self, name: &str) -> Option<&Arc<dyn Validator>> {
        self.validators.get(name)
    }

    /// Returns `true` if a validator with exact `name` is registered.
    #[must_use]
    pub fn contains(&self, name: &str) -> bool {
        self.validators.contains_key(name)
    }

    /// Returns `true` if no validators are registered.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.validators.is_empty()
    }

    /// Returns all registered validator names.
    #[must_use]
    pub fn names(&self) -> Vec<&str> {
        self.validators.keys().map(String::as_str).collect()
    }
}
