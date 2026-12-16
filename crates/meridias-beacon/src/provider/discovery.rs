//! `inventory` auto-discovery registrations and collectors for `meridias-beacon`.

use std::any::Any;
use std::fmt;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use serde_json::Value;

use crate::error::Result;
use crate::scalars::EnumRegistration;

use super::registry::{ComponentEntry, MeridiasBeaconRegistry};

/// Boxed future returned by registered GraphQL resolver callbacks.
pub type BoxResolverFuture<'a> = Pin<Box<dyn Future<Output = Result<Value>> + Send + 'a>>;

/// Type-erased resolver callback stored in [`MeridiasBeaconRegistry`].
pub type ResolverCallback =
    Arc<dyn Fn(Value) -> BoxResolverFuture<'static> + Send + Sync + 'static>;

/// Auto-discovered full-context field resolver entry submitted via `inventory::submit!`.
#[derive(Clone)]
pub struct FieldResolverRegistration {
    /// Exact resolver key (e.g. `"Query.hello"` or `"recent_stats"`).
    pub name: &'static str,
    /// Factory creating the [`FieldResolverFn`](crate::execution::FieldResolverFn) receiving
    /// the parent [`ResolvedValue`](crate::execution::ResolvedValue) and [`ResolveInfo`](crate::execution::ResolveInfo).
    pub factory: fn() -> crate::execution::FieldResolverFn,
}

impl fmt::Debug for FieldResolverRegistration {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("FieldResolverRegistration")
            .field("name", &self.name)
            .finish_non_exhaustive()
    }
}

inventory::collect!(FieldResolverRegistration);

/// Auto-discovered model entry submitted via `inventory::submit!`.
#[derive(Clone)]
pub struct ModelRegistration {
    /// Exact model name.
    pub name: &'static str,
    /// Factory producing optional type-erased ORM metadata.
    pub metadata: fn() -> Option<Arc<dyn Any + Send + Sync>>,
}

impl fmt::Debug for ModelRegistration {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ModelRegistration")
            .field("name", &self.name)
            .finish_non_exhaustive()
    }
}

inventory::collect!(ModelRegistration);

/// Auto-discovered policy entry submitted via `inventory::submit!`.
#[derive(Clone)]
pub struct PolicyRegistration {
    /// Exact policy name.
    pub name: &'static str,
    /// Factory producing optional type-erased policy metadata.
    pub metadata: fn() -> Option<Arc<dyn Any + Send + Sync>>,
}

impl fmt::Debug for PolicyRegistration {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PolicyRegistration")
            .field("name", &self.name)
            .finish_non_exhaustive()
    }
}

inventory::collect!(PolicyRegistration);

/// Auto-discovered directive entry submitted via `inventory::submit!`.
#[derive(Clone)]
pub struct DirectiveRegistration {
    /// Exact directive name without leading `@`.
    pub name: &'static str,
    /// Factory producing optional type-erased directive instance.
    pub metadata: fn() -> Option<Arc<dyn Any + Send + Sync>>,
}

impl fmt::Debug for DirectiveRegistration {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DirectiveRegistration")
            .field("name", &self.name)
            .finish_non_exhaustive()
    }
}

inventory::collect!(DirectiveRegistration);

/// Auto-discovered scalar entry submitted via `inventory::submit!`.
#[derive(Clone)]
pub struct ScalarRegistration {
    /// Exact scalar name.
    pub name: &'static str,
    /// Factory producing optional type-erased scalar instance.
    pub metadata: fn() -> Option<Arc<dyn Any + Send + Sync>>,
}

impl fmt::Debug for ScalarRegistration {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ScalarRegistration")
            .field("name", &self.name)
            .finish_non_exhaustive()
    }
}

inventory::collect!(ScalarRegistration);

/// Auto-discovered resolver entry submitted via `inventory::submit!`.
#[derive(Clone)]
pub struct ResolverRegistration {
    /// Exact resolver key (e.g. `"Query.hello"` or `"recent_stats"`).
    pub name: &'static str,
    /// Factory creating the async resolver callback.
    pub factory: fn() -> ResolverCallback,
}

impl fmt::Debug for ResolverRegistration {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ResolverRegistration")
            .field("name", &self.name)
            .finish_non_exhaustive()
    }
}

inventory::collect!(ResolverRegistration);

/// Auto-discovered validator entry submitted via `inventory::submit!`.
#[derive(Clone)]
pub struct ValidatorRegistration {
    /// Exact validator name.
    pub name: &'static str,
    /// Factory producing optional type-erased validator metadata.
    pub metadata: fn() -> Option<Arc<dyn Any + Send + Sync>>,
}

impl fmt::Debug for ValidatorRegistration {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ValidatorRegistration")
            .field("name", &self.name)
            .finish_non_exhaustive()
    }
}

inventory::collect!(ValidatorRegistration);

/// Auto-discovered subscription entry submitted via `inventory::submit!`.
#[derive(Clone)]
pub struct SubscriptionRegistration {
    /// Exact subscription field name.
    pub name: &'static str,
    /// Factory producing optional type-erased subscription metadata.
    pub metadata: fn() -> Option<Arc<dyn Any + Send + Sync>>,
}

impl fmt::Debug for SubscriptionRegistration {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SubscriptionRegistration")
            .field("name", &self.name)
            .finish_non_exhaustive()
    }
}

inventory::collect!(SubscriptionRegistration);

fn component_from_inventory(
    name: &'static str,
    metadata: fn() -> Option<Arc<dyn Any + Send + Sync>>,
) -> ComponentEntry {
    ComponentEntry {
        name: name.to_owned(),
        type_id: None,
        metadata: metadata(),
    }
}

/// Populates `registry` with all `inventory`-submitted GraphQL components.
pub(crate) fn collect_into_registry(registry: &mut MeridiasBeaconRegistry) {
    for entry in inventory::iter::<ModelRegistration> {
        registry.models.insert(
            entry.name.to_owned(),
            component_from_inventory(entry.name, entry.metadata),
        );
    }
    for entry in inventory::iter::<PolicyRegistration> {
        registry.policies.insert(
            entry.name.to_owned(),
            component_from_inventory(entry.name, entry.metadata),
        );
    }
    for entry in inventory::iter::<DirectiveRegistration> {
        registry.directives.insert(
            entry.name.to_owned(),
            component_from_inventory(entry.name, entry.metadata),
        );
    }
    for entry in inventory::iter::<ScalarRegistration> {
        registry.scalars.insert(
            entry.name.to_owned(),
            component_from_inventory(entry.name, entry.metadata),
        );
    }
    for entry in inventory::iter::<EnumRegistration> {
        let instance = (entry.factory)();
        registry.enums.insert(entry.name.to_owned(), instance);
    }
    for entry in inventory::iter::<ResolverRegistration> {
        registry
            .resolvers
            .insert(entry.name.to_owned(), (entry.factory)());
    }
    for entry in inventory::iter::<FieldResolverRegistration> {
        registry
            .field_resolvers
            .insert(entry.name.to_owned(), (entry.factory)());
    }
    for entry in inventory::iter::<ValidatorRegistration> {
        registry.validators.insert(
            entry.name.to_owned(),
            component_from_inventory(entry.name, entry.metadata),
        );
    }
    for entry in inventory::iter::<SubscriptionRegistration> {
        registry.subscriptions.insert(
            entry.name.to_owned(),
            component_from_inventory(entry.name, entry.metadata),
        );
    }
}
