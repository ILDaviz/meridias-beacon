//! Full schema assembly pipeline (`SchemaSourceProvider` -> `ASTCache` -> `DocumentAST` -> `ExecutableSchema`).

use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::sync::Arc;

use apollo_compiler::Schema;
use apollo_compiler::validation::Valid;

use crate::ast::{ASTBuilder, ASTCache, CachedAST, DocumentAST};
use crate::directives::soft_deletes::SoftDeletesManipulator;
use crate::directives::void::VoidManipulator;
use crate::error::Result;
use crate::execution::ExecutableSchema;
use crate::order_by::OrderByManipulator;
use crate::pagination::PaginationManipulator;
use crate::provider::MeridiasBeaconRegistry;
use crate::where_conditions::{
    WhereConditionsManipulator, WhereDoesntHaveConditionsManipulator, WhereHasConditionsManipulator,
};

use super::directive_locator::DirectiveLocator;
use super::source::SchemaSourceProvider;
use super::stitcher::SchemaStitcher;
use super::type_registry::TypeRegistry;
use super::validator::SchemaValidator;

/// Output of [`SchemaBuilder::build_document`] containing the validated schema,
/// expanded [`DocumentAST`], and [`TypeRegistry`].
#[derive(Debug, Clone)]
pub struct BuiltSchema {
    /// Validated `apollo-compiler` schema ready for execution.
    pub valid_schema: Valid<Schema>,
    /// Expanded mutable AST (including collected metadata).
    pub document: DocumentAST,
    /// Indexed registry of built-in, default, SDL, and dynamic types.
    pub type_registry: TypeRegistry,
    /// Whether this build was served from `ASTCache`.
    pub from_cache: bool,
}

/// Orchestrates stitching, optional `ASTCache` lookup, `ASTBuilder` manipulation,
/// `TypeRegistry` synchronization, `SchemaValidator`, and `ExecutableSchema` creation.
#[derive(Debug, Clone)]
pub struct SchemaBuilder {
    source: Arc<dyn SchemaSourceProvider>,
    registry: MeridiasBeaconRegistry,
    locator: DirectiveLocator,
    cache: Option<ASTCache>,
    validator: SchemaValidator,
}

impl SchemaBuilder {
    /// Creates a new [`SchemaBuilder`] reading SDL from `source`.
    #[must_use]
    pub fn new(source: Arc<dyn SchemaSourceProvider>) -> Self {
        Self {
            source,
            registry: MeridiasBeaconRegistry::default(),
            locator: DirectiveLocator::new(),
            cache: None,
            validator: SchemaValidator::new(),
        }
    }

    /// Attaches a [`MeridiasBeaconRegistry`] (resolvers, models, and registered directives).
    #[must_use]
    pub fn with_registry(mut self, registry: MeridiasBeaconRegistry) -> Self {
        self.locator = DirectiveLocator::from_registry(&registry);
        self.registry = registry;
        self
    }

    /// Overrides the [`DirectiveLocator`] used to populate AST manipulators and validation.
    #[must_use]
    pub fn with_locator(mut self, locator: DirectiveLocator) -> Self {
        self.locator = locator;
        self
    }

    /// Enables [`ASTCache`] lookup and persistence during schema construction.
    #[must_use]
    pub fn with_cache(mut self, cache: ASTCache) -> Self {
        self.cache = Some(cache);
        self
    }

    /// Overrides the [`SchemaValidator`] used before producing [`ExecutableSchema`].
    #[must_use]
    pub fn with_validator(mut self, validator: SchemaValidator) -> Self {
        self.validator = validator;
        self
    }

    /// Runs the full asynchronous schema build pipeline (supports both file-backed
    /// and `laravel::cache`-backed [`ASTCache`]).
    pub async fn build_document(&self) -> Result<BuiltSchema> {
        let stitched = SchemaStitcher::new().stitch(self.source.as_ref())?;
        let fingerprint = self.compute_fingerprint(&stitched.sdl);

        if let Some(cache) = &self.cache
            && let Some(cached) = cache.get().await?
            && cached.fingerprint == fingerprint
        {
            return self.finish_from_cached(cached);
        }

        let built = self.compile_from_stitched(&stitched.sdl)?;
        if let Some(cache) = &self.cache {
            let snapshot = CachedAST::from_document(&built.document, fingerprint);
            cache.put(&snapshot).await?;
        }
        Ok(built)
    }

    /// Runs the synchronous schema build pipeline (supports file-backed [`ASTCache`]
    /// for synchronous `ServiceProvider::register` initialization).
    pub fn build_document_sync(&self) -> Result<BuiltSchema> {
        let stitched = SchemaStitcher::new().stitch(self.source.as_ref())?;
        let fingerprint = self.compute_fingerprint(&stitched.sdl);

        if let Some(cache) = &self.cache
            && let Some(cached) = cache.get_sync()?
            && cached.fingerprint == fingerprint
        {
            return self.finish_from_cached(cached);
        }

        let built = self.compile_from_stitched(&stitched.sdl)?;
        if let Some(cache) = &self.cache {
            let snapshot = CachedAST::from_document(&built.document, fingerprint);
            cache.put_sync(&snapshot)?;
        }
        Ok(built)
    }

    /// Builds a ready-to-execute [`ExecutableSchema`] asynchronously.
    pub async fn build(&self) -> Result<ExecutableSchema> {
        let built = self.build_document().await?;
        let mut schema = ExecutableSchema::from_valid_schema(built.valid_schema, &self.registry);
        schema.set_metadata(built.document.metadata);
        Ok(schema)
    }

    /// Builds a ready-to-execute [`ExecutableSchema`] synchronously.
    pub fn build_sync(&self) -> Result<ExecutableSchema> {
        let built = self.build_document_sync()?;
        let mut schema = ExecutableSchema::from_valid_schema(built.valid_schema, &self.registry);
        schema.set_metadata(built.document.metadata);
        Ok(schema)
    }

    fn finish_from_cached(&self, cached: CachedAST) -> Result<BuiltSchema> {
        let document = cached.into_document()?;
        let type_registry = TypeRegistry::from_schema(document.schema());
        let valid_schema = self
            .validator
            .validate_with_locator(&document, Some(&self.locator))?;

        Ok(BuiltSchema {
            valid_schema,
            document,
            type_registry,
            from_cache: true,
        })
    }

    fn compile_from_stitched(&self, stitched_sdl: &str) -> Result<BuiltSchema> {
        let mut document = DocumentAST::from_sdl(stitched_sdl)?;

        let mut ast_builder = ASTBuilder::new();
        SoftDeletesManipulator::new().register_on_builder(&mut ast_builder);
        VoidManipulator::new().register_on_builder(&mut ast_builder);
        PaginationManipulator::from_config(&self.registry.pagination)
            .register_on_builder(&mut ast_builder);
        match &self.registry.where_operator {
            Some(op) => {
                WhereConditionsManipulator::with_operator(Arc::clone(op))
                    .register_on_builder(&mut ast_builder);
                WhereHasConditionsManipulator::with_operator(Arc::clone(op))
                    .register_on_builder(&mut ast_builder);
                WhereDoesntHaveConditionsManipulator::with_operator(Arc::clone(op))
                    .register_on_builder(&mut ast_builder);
            }
            None => {
                WhereConditionsManipulator::new().register_on_builder(&mut ast_builder);
                WhereHasConditionsManipulator::new().register_on_builder(&mut ast_builder);
                WhereDoesntHaveConditionsManipulator::new().register_on_builder(&mut ast_builder);
            }
        }
        OrderByManipulator::new().register_on_builder(&mut ast_builder);
        self.locator.populate_ast_builder(&mut ast_builder);
        ast_builder.manipulate(&mut document)?;
        #[cfg(feature = "global-id")]
        let _ = crate::global_id::NodeManipulator::new().manipulate_document(&mut document)?;
        #[cfg(feature = "federation")]
        let _ = crate::federation::ASTManipulator::new().manipulate_if_federated(&mut document)?;

        let type_registry = TypeRegistry::from_schema(document.schema());
        let valid_schema = self
            .validator
            .validate_with_locator(&document, Some(&self.locator))?;

        Ok(BuiltSchema {
            valid_schema,
            document,
            type_registry,
            from_cache: false,
        })
    }

    fn compute_fingerprint(&self, stitched_sdl: &str) -> String {
        let mut hasher = DefaultHasher::new();
        crate::DEFAULT_SCHEMA.hash(&mut hasher);
        self.registry.pagination.default_count.hash(&mut hasher);
        self.registry.pagination.max_count.hash(&mut hasher);
        self.registry
            .where_conditions
            .allow_custom_operators
            .hash(&mut hasher);
        self.registry
            .where_operator
            .as_ref()
            .map(|op| op.enum_name())
            .hash(&mut hasher);
        self.registry
            .order_by
            .most_recent_column
            .hash(&mut hasher);
        stitched_sdl.hash(&mut hasher);
        for name in self.locator.names() {
            name.hash(&mut hasher);
            let set = self.locator.manipulators_for(name);
            set.type_manipulators.len().hash(&mut hasher);
            set.type_extension_manipulators.len().hash(&mut hasher);
            set.field_manipulators.len().hash(&mut hasher);
            set.arg_manipulators.len().hash(&mut hasher);
            set.input_field_manipulators.len().hash(&mut hasher);
        }
        format!("{:016x}", hasher.finish())
    }
}
