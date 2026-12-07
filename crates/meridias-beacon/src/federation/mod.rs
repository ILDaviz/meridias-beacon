//! Apollo Federation v1 & v2 subgraph support (`#[cfg(feature = "federation")]`).
//!
//! Provides:
//! - All 12 Federation directive descriptors (`@key`, `@external`, `@requires`, `@provides`,
//!   `@extends`, `@shareable`, `@inaccessible`, `@override`, `@tag`, `@link`,
//!   `@composeDirective`, `@interfaceObject`).
//! - [`ASTManipulator`] injecting `_Any`, `_Service`, `_Entity`, `Query._service`, and `Query._entities`.
//! - [`FederationHelper`] for v1/v2 detection, `FieldSet` parsing, and key extraction.
//! - [`FederationPrinter`] producing clean subgraph SDL for `_service { sdl }`.
//! - [`FederationSchemaValidator`] validating Federation rules and `FieldSet` references.
//! - [`EntityResolverProvider`] & [`BatchedEntityResolver`] for batched `_entities` resolution.

pub mod directives;
pub mod entities;
pub mod helper;
pub mod manipulator;
pub mod printer;
pub mod validator;

pub use directives::{
    COMPOSE_DIRECTIVE_SDL, ComposeDirective, EXTENDS_DIRECTIVE_SDL, EXTERNAL_DIRECTIVE_SDL,
    ExtendsDirective, ExternalDirective, FEDERATION_DIRECTIVE_NAMES, FEDERATION_V1_DIRECTIVE_NAMES,
    FEDERATION_V2_ONLY_DIRECTIVE_NAMES, INACCESSIBLE_DIRECTIVE_SDL, INTERFACE_OBJECT_DIRECTIVE_SDL,
    InaccessibleDirective, InterfaceObjectDirective, KEY_DIRECTIVE_SDL, KeyDirective,
    LINK_DIRECTIVE_SDL, LinkDirective, LinkImport, LinkPurpose, OVERRIDE_DIRECTIVE_SDL,
    OverrideDirective, PROVIDES_DIRECTIVE_SDL, ProvidesDirective, REQUIRES_DIRECTIVE_SDL,
    RequiresDirective, SHAREABLE_DIRECTIVE_SDL, ShareableDirective, TAG_DIRECTIVE_SDL, TagDirective,
    all_federation_directives, is_federation_directive,
};
pub use entities::{
    BatchedEntityResolver, BatchedEntityResolverFn, BoxBatchedEntityFuture, BoxEntityFuture,
    EntityResolver, EntityResolverProvider, SingleEntityResolverFn,
};
pub use helper::{EntityKey, FederationHelper, FederationVersion, FieldSelection, FieldSet};
pub use manipulator::{ASTManipulator, register_on_builder};
pub use printer::{FederationPrintOptions, FederationPrinter};
pub use validator::FederationSchemaValidator;
