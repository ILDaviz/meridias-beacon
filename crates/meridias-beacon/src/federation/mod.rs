//! Apollo Federation v1 & v2 subgraph support (`#[cfg(feature = "federation")]`).
//!
//! Provides:
//! - All 12 core Federation directive descriptors (`@key`, `@external`, `@requires`, `@provides`,
//!   `@extends`, `@shareable`, `@inaccessible`, `@override`, `@tag`, `@link`,
//!   `@composeDirective`, `@interfaceObject`) plus the 8 import-gated Federation v2 router
//!   directives (`@authenticated`, `@requiresScopes`, `@policy`, `@context`, `@fromContext`,
//!   `@cost`, `@listSize`, `@cacheTag`).
//! - [`ASTManipulator`] injecting `_Any`, `_Service`, `_Entity`, `Query._service`, and `Query._entities`.
//! - [`FederationHelper`] for v1/v2 detection, `FieldSet` parsing, and key extraction.
//! - [`FederationPrinter`] producing clean subgraph SDL for `_service { sdl }`.
//! - [`FederationSchemaValidator`] validating Federation rules, `@link` imports, and `FieldSet` references.
//! - [`EntityResolverProvider`] & [`BatchedEntityResolver`] for batched `_entities` resolution.

pub mod directives;
pub mod entities;
pub mod helper;
pub mod manipulator;
pub mod printer;
pub mod validator;

pub use directives::{
    AUTHENTICATED_DIRECTIVE_SDL, AuthenticatedDirective, CACHE_TAG_DIRECTIVE_SDL,
    COMPOSE_DIRECTIVE_SDL, CONTEXT_DIRECTIVE_SDL, COST_DIRECTIVE_SDL, CacheTagDirective,
    ComposeDirective, ContextDirective, CostDirective, EXTENDS_DIRECTIVE_SDL,
    EXTERNAL_DIRECTIVE_SDL, ExtendsDirective, ExternalDirective, FEDERATION_DIRECTIVE_NAMES,
    FEDERATION_V1_DIRECTIVE_NAMES, FEDERATION_V2_DIRECTIVE_NAMES,
    FEDERATION_V2_ONLY_DIRECTIVE_NAMES, FROM_CONTEXT_DIRECTIVE_SDL, FromContextDirective,
    INACCESSIBLE_DIRECTIVE_SDL, INTERFACE_OBJECT_DIRECTIVE_SDL, InaccessibleDirective,
    InterfaceObjectDirective, KEY_DIRECTIVE_SDL, KeyDirective, LINK_DIRECTIVE_SDL,
    LIST_SIZE_DIRECTIVE_SDL, LinkDirective, LinkImport, LinkPurpose, ListSizeDirective,
    OVERRIDE_DIRECTIVE_SDL, OverrideDirective, POLICY_DIRECTIVE_SDL, PROVIDES_DIRECTIVE_SDL,
    PolicyDirective, ProvidesDirective, REQUIRES_DIRECTIVE_SDL, REQUIRES_SCOPES_DIRECTIVE_SDL,
    RequiresDirective, RequiresScopesDirective, SHAREABLE_DIRECTIVE_SDL, ShareableDirective,
    TAG_DIRECTIVE_SDL, TagDirective, all_federation_directives, all_federation_v2_directives,
    is_federation_directive, is_federation_v2_directive,
};
pub use entities::{
    BatchedEntityResolver, BatchedEntityResolverFn, BoxBatchedEntityFuture, BoxEntityFuture,
    EntityResolver, EntityResolverProvider, SingleEntityResolverFn,
};
pub use helper::{EntityKey, FederationHelper, FederationVersion, FieldSelection, FieldSet};
pub use manipulator::{ASTManipulator, register_on_builder};
pub use printer::{FederationPrintOptions, FederationPrinter};
pub use validator::FederationSchemaValidator;
