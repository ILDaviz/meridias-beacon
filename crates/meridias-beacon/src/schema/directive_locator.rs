//! Directive locator supporting exact SDL name lookup, multi-instance directives,
//! explicit-over-`inventory` priority, and AST manipulator attachment.

use std::any::Any;
use std::collections::{BTreeMap, HashSet};
use std::fmt;
use std::sync::Arc;

use crate::ast::{
    ASTBuilder, ArgManipulator, FieldManipulator, InputFieldManipulator, ManipulatorSet,
    TypeExtensionManipulator, TypeManipulator,
};
use crate::provider::{DirectiveRegistration, MeridiasBeaconRegistry};

/// Source priority of a directive entry registered in [`DirectiveLocator`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DirectiveOrigin {
    /// Built-in Lighthouse directive from `default-schema.graphql` (`@all`, `@model`, ...).
    BuiltIn,
    /// Auto-discovered via `inventory::submit!(DirectiveRegistration { ... })`.
    AutoDiscovered,
    /// Explicitly registered on `MeridiasBeaconServiceProvider` or [`DirectiveLocator`].
    Explicit,
}

/// Metadata entry for a directive known to [`DirectiveLocator`].
#[derive(Clone)]
pub struct DirectiveEntry {
    /// Exact directive name without leading `@`.
    pub name: String,
    /// Registration priority origin.
    pub origin: DirectiveOrigin,
    /// Attached AST manipulators for this directive instance.
    pub manipulators: ManipulatorSet,
    /// Optional type-erased directive metadata/instance payload.
    pub metadata: Option<Arc<dyn Any + Send + Sync>>,
}

impl fmt::Debug for DirectiveEntry {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DirectiveEntry")
            .field("name", &self.name)
            .field("origin", &self.origin)
            .field("manipulators", &self.manipulators)
            .field("has_metadata", &self.metadata.is_some())
            .finish()
    }
}

impl DirectiveEntry {
    /// Creates an explicit [`DirectiveEntry`] with no manipulators or metadata.
    #[must_use]
    pub fn explicit(name: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            origin: DirectiveOrigin::Explicit,
            manipulators: ManipulatorSet::default(),
            metadata: None,
        }
    }

    /// Attaches a [`ManipulatorSet`] to this directive entry.
    #[must_use]
    pub fn with_manipulators(mut self, manipulators: ManipulatorSet) -> Self {
        self.manipulators = manipulators;
        self
    }

    /// Attaches arbitrary type-erased metadata to this directive entry.
    #[must_use]
    pub fn with_metadata(mut self, metadata: Arc<dyn Any + Send + Sync>) -> Self {
        self.metadata = Some(metadata);
        self
    }
}

/// Locates GraphQL directives by exact SDL name, supporting multi-instance directives
/// and explicit registration priority over `inventory` auto-discovery.
#[derive(Debug, Clone, Default)]
pub struct DirectiveLocator {
    entries: BTreeMap<String, Vec<DirectiveEntry>>,
    explicit_names: HashSet<String>,
}

impl DirectiveLocator {
    /// Creates an empty [`DirectiveLocator`].
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Creates a [`DirectiveLocator`] populated from `inventory` auto-discovery
    /// (`DirectiveRegistration`), marked as [`DirectiveOrigin::AutoDiscovered`].
    #[must_use]
    pub fn from_inventory() -> Self {
        let mut locator = Self::new();
        for reg in inventory::iter::<DirectiveRegistration>() {
            let metadata = (reg.metadata)();
            let manipulators = extract_manipulators(metadata.as_ref());
            locator.push_auto_discovered(DirectiveEntry {
                name: reg.name.to_owned(),
                origin: DirectiveOrigin::AutoDiscovered,
                manipulators,
                metadata,
            });
        }
        locator
    }

    /// Creates a [`DirectiveLocator`] from a [`MeridiasBeaconRegistry`], preserving
    /// explicit-over-`inventory` precedence.
    #[must_use]
    pub fn from_registry(registry: &MeridiasBeaconRegistry) -> Self {
        let mut locator = Self::new();
        for (name, component) in &registry.directives {
            let manipulators = extract_manipulators(component.metadata.as_ref());
            let origin = if component.type_id.is_some() {
                DirectiveOrigin::Explicit
            } else {
                DirectiveOrigin::AutoDiscovered
            };
            let entry = DirectiveEntry {
                name: name.clone(),
                origin,
                manipulators,
                metadata: component.metadata.clone(),
            };
            if origin == DirectiveOrigin::Explicit {
                locator.register_explicit(entry);
            } else {
                locator.push_auto_discovered(entry);
            }
        }
        locator
    }

    fn push_auto_discovered(&mut self, entry: DirectiveEntry) {
        if self.explicit_names.contains(&entry.name) {
            return;
        }
        self.entries
            .entry(entry.name.clone())
            .or_default()
            .push(entry);
    }

    /// Explicitly registers (or overrides) a directive, shadowing any `inventory`
    /// auto-discovered entries of the same name.
    pub fn register_explicit(&mut self, mut entry: DirectiveEntry) {
        entry.origin = DirectiveOrigin::Explicit;
        self.explicit_names.insert(entry.name.clone());
        self.entries.insert(entry.name.clone(), vec![entry]);
    }

    /// Appends an explicit directive instance for `entry.name`, supporting
    /// multi-instance directives while still shadowing any `inventory` auto-discovered
    /// entries of the same name.
    pub fn register_instance(&mut self, mut entry: DirectiveEntry) {
        entry.origin = DirectiveOrigin::Explicit;
        if self.explicit_names.insert(entry.name.clone()) {
            self.entries.insert(entry.name.clone(), vec![entry]);
        } else {
            self.entries
                .entry(entry.name.clone())
                .or_default()
                .push(entry);
        }
    }

    /// Registers a [`TypeManipulator`] explicitly for `directive_name`.
    pub fn register_type_manipulator(
        &mut self,
        directive_name: impl Into<String>,
        manipulator: Arc<dyn TypeManipulator>,
    ) {
        let mut set = ManipulatorSet::default();
        set.type_manipulators.push(manipulator);
        self.register_instance(DirectiveEntry::explicit(directive_name).with_manipulators(set));
    }

    /// Registers a [`TypeExtensionManipulator`] explicitly for `directive_name`.
    pub fn register_type_extension_manipulator(
        &mut self,
        directive_name: impl Into<String>,
        manipulator: Arc<dyn TypeExtensionManipulator>,
    ) {
        let mut set = ManipulatorSet::default();
        set.type_extension_manipulators.push(manipulator);
        self.register_instance(DirectiveEntry::explicit(directive_name).with_manipulators(set));
    }

    /// Registers a [`FieldManipulator`] explicitly for `directive_name`.
    pub fn register_field_manipulator(
        &mut self,
        directive_name: impl Into<String>,
        manipulator: Arc<dyn FieldManipulator>,
    ) {
        let mut set = ManipulatorSet::default();
        set.field_manipulators.push(manipulator);
        self.register_instance(DirectiveEntry::explicit(directive_name).with_manipulators(set));
    }

    /// Registers an [`ArgManipulator`] explicitly for `directive_name`.
    pub fn register_arg_manipulator(
        &mut self,
        directive_name: impl Into<String>,
        manipulator: Arc<dyn ArgManipulator>,
    ) {
        let mut set = ManipulatorSet::default();
        set.arg_manipulators.push(manipulator);
        self.register_instance(DirectiveEntry::explicit(directive_name).with_manipulators(set));
    }

    /// Registers an [`InputFieldManipulator`] explicitly for `directive_name`.
    pub fn register_input_field_manipulator(
        &mut self,
        directive_name: impl Into<String>,
        manipulator: Arc<dyn InputFieldManipulator>,
    ) {
        let mut set = ManipulatorSet::default();
        set.input_field_manipulators.push(manipulator);
        self.register_instance(DirectiveEntry::explicit(directive_name).with_manipulators(set));
    }

    /// Registers a complete [`ManipulatorSet`] explicitly for `directive_name`.
    pub fn register_manipulator_set(
        &mut self,
        directive_name: impl Into<String>,
        set: ManipulatorSet,
    ) {
        self.register_instance(DirectiveEntry::explicit(directive_name).with_manipulators(set));
    }

    /// Returns the primary registered [`DirectiveEntry`] for exact SDL directive `name`.
    #[must_use]
    pub fn get(&self, name: &str) -> Option<&DirectiveEntry> {
        self.entries.get(name).and_then(|list| list.first())
    }

    /// Returns all active [`DirectiveEntry`] instances for exact SDL directive `name`.
    #[must_use]
    pub fn get_all(&self, name: &str) -> &[DirectiveEntry] {
        self.entries.get(name).map_or(&[], Vec::as_slice)
    }

    /// Returns `true` if any directive entry is registered for `name`.
    #[must_use]
    pub fn contains(&self, name: &str) -> bool {
        self.entries.get(name).is_some_and(|list| !list.is_empty())
    }

    /// Returns all registered directive names in sorted order.
    #[must_use]
    pub fn names(&self) -> Vec<&str> {
        self.entries.keys().map(String::as_str).collect()
    }

    /// Aggregates all [`ManipulatorSet`]s registered across instances of `name`.
    #[must_use]
    pub fn manipulators_for(&self, name: &str) -> ManipulatorSet {
        let mut merged = ManipulatorSet::default();
        for entry in self.get_all(name) {
            merged
                .type_manipulators
                .extend(entry.manipulators.type_manipulators.iter().cloned());
            merged
                .type_extension_manipulators
                .extend(entry.manipulators.type_extension_manipulators.iter().cloned());
            merged
                .field_manipulators
                .extend(entry.manipulators.field_manipulators.iter().cloned());
            merged
                .arg_manipulators
                .extend(entry.manipulators.arg_manipulators.iter().cloned());
            merged
                .input_field_manipulators
                .extend(entry.manipulators.input_field_manipulators.iter().cloned());
        }
        merged
    }

    /// Feeds all attached AST manipulators into an [`ASTBuilder`].
    pub fn populate_ast_builder(&self, builder: &mut ASTBuilder) {
        for name in self.entries.keys() {
            let set = self.manipulators_for(name);
            if !is_manipulator_set_empty(&set) {
                builder.register_manipulator_set(name, set);
            }
        }
    }
}

fn is_manipulator_set_empty(set: &ManipulatorSet) -> bool {
    set.type_manipulators.is_empty()
        && set.type_extension_manipulators.is_empty()
        && set.field_manipulators.is_empty()
        && set.arg_manipulators.is_empty()
        && set.input_field_manipulators.is_empty()
}

fn extract_manipulators(metadata: Option<&Arc<dyn Any + Send + Sync>>) -> ManipulatorSet {
    metadata
        .and_then(|arc| arc.downcast_ref::<ManipulatorSet>())
        .cloned()
        .unwrap_or_default()
}
