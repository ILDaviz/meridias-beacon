#![forbid(unsafe_code)]
//! `lighthouse` — SDL-first GraphQL server framework for Laravel Rust.

pub mod ast;
pub mod config;
pub mod directives;
pub mod error;
pub mod events;
pub mod execution;
pub mod http;
#[cfg(feature = "database")]
pub mod orm;
pub mod provider;
pub mod scalars;
pub mod schema;
pub mod testing;
pub mod validation;

#[doc(hidden)]
pub use inventory as __inventory;

/// Default embedded GraphQL schema containing Lighthouse's built-in scalars,
/// enums, and core directive definitions.
pub const DEFAULT_SCHEMA: &str = include_str!("../resources/default-schema.graphql");

pub use ast::{ASTBuilder, ASTCache, ASTHelper, CachedAST, DocumentAST};
pub use config::LighthouseConfig;
pub use directives::{
    Directive, FieldMiddleware, FieldResolver, FieldValue, MockDirective, MockResolverService,
    NextField,
};
pub use error::{ClientSafe, LighthouseError, Result};
pub use events::{LifecycleEvent, LifecycleEventBus};
pub use lighthouse_macros::{
    directive, enum_type, include_schema, model, resolver, scalar, scope, scopes, validator,
};
#[cfg(feature = "database")]
pub use orm::{
    AggregateFunction, BindDefinition, BindDirective, BuilderInvocation, ColumnDescriptor,
    ErasedModel, GraphQLModel, ModelAdapter, ModelBinding, ModelFilter, ModelRegistry,
    PendingBinding, QuerySpec, RelationDescriptor, RelationKind, ScopeInvocation,
};
pub use provider::{LighthouseRegistry, LighthouseServiceProvider};
pub use scalars::{
    Date, DateFormat, DateScalar, DateTime, DateTimeTz, DateTimeUtc, EnumRegistry, GraphQLEnum,
    GraphQLScalar, LaravelEnumType, ScalarRegistry, Upload, UploadedFile,
};
pub use schema::{
    DirectiveLocator, RootType, SchemaBuilder, SchemaPrinter, SchemaSourceProvider,
    SchemaStitcher, SchemaValidator, TypeRegistry,
};
pub use validation::{
    ArgumentSetValidation, ArgumentValidation, AsyncValidationRule,
    CacheableValidationRulesProvider, ComplexityDirective, DisableIntrospectionRule,
    LaravelRuleAdapter, MaxQueryComplexityRule, MaxQueryDepthRule,
    ProvidesCacheableValidationRules, ProvidesValidationRules, QueryValidationContext,
    QueryValidationRule, RateLimitException, RateLimiterConfig, RateLimiterFn, RateLimiterRegistry,
    RegisteredValidator, RulesDirective, RulesForArrayDirective, RulesGatherer, ThrottleContext,
    ThrottleDecision, ThrottleDirective, ValidateDirective, ValidationEngine,
    ValidationErrorHandler, ValidationRulesProvider, Validator, ValidatorDirective,
    ValidatorRegistry, WithReferenceRule,
};

/// Commonly used types and traits for `lighthouse` applications.
pub mod prelude {
    pub use crate::ast::{
        ASTBuilder, ASTCache, ASTHelper, ArgManipulator, CachedAST, ConvertedType, DocumentAST,
        ExecutableTypeNodeConverter, FallbackTypeNodeConverter, FieldManipulator,
        InputFieldManipulator, ManipulatorSet, TypeExtensionManipulator, TypeManipulator,
        TypeNodeConverter,
    };
    pub use crate::config::LighthouseConfig;
    pub use crate::directives::{
        ArgBuilderDirective, ArgDirective, ArgDirectiveForArray, ArgResolver, ArgSanitizerDirective,
        ArgTransformerDirective, ArgTraversalDirective, ComplexityResolverDirective, Directive,
        FieldBuilderDirective, FieldMiddleware, FieldResolver, FieldValue, MockDirective,
        MockResolverService, NextField, NextType, PreSaveArgumentsAware, ProvidesResolver,
        SaveAwareArgResolver, TransformArgsDirective, TypeMiddleware, TypeResolver, TypeValue,
    };
    pub use crate::error::{ClientSafe, LighthouseError, Result};
    pub use crate::events::{GraphQLEvent, LifecycleEvent, LifecycleEventBus};
    #[cfg(feature = "database")]
    pub use crate::orm::{
        AggregateFunction, BindDefinition, BindDirective, BuilderInvocation, ColumnDescriptor,
        ErasedModel, GraphQLModel, ModelAdapter, ModelBinding, ModelFilter, ModelRegistry,
        PendingBinding, QuerySpec, RelationDescriptor, RelationKind, ScopeInvocation,
    };
    pub use crate::provider::{
        LighthouseRegistry, LighthouseServiceProvider, RegisteredDirective, RegisteredModel,
        RegisteredPolicy, RegisteredScalar,
    };
    pub use crate::scalars::{
        Date, DateFormat, DateScalar, DateTime, DateTimeTz, DateTimeUtc, EnumRegistration,
        EnumRegistry, EnumVariantMeta, GraphQLEnum, GraphQLScalar, LaravelEnumType,
        ScalarRegistry, Upload, UploadedFile,
    };
    pub use crate::schema::{
        BuiltSchema, DirectiveEntry, DirectiveLocator, DirectiveOrigin, FileSchemaSourceProvider,
        InMemorySchemaSourceProvider, RegisteredType, RootType, SchemaBuilder, SchemaPrintOptions,
        SchemaPrinter, SchemaSourceProvider, SchemaStitcher, SchemaValidator, StitchedSchema,
        TypeOrigin, TypeRegistry,
    };
    pub use crate::testing::{
        GraphQLTestResponseExt, MakesGraphQLRequests, MockableResolver, MocksResolvers,
        RefreshesSchemaCache, RethrowingErrorHandler, TestSchemaProvider, UsesTestSchema,
    };
    pub use crate::validation::{
        ArgumentSetValidation, ArgumentValidation, AsyncValidationRule,
        CacheableValidationRulesProvider, ComplexityDirective, DisableIntrospectionRule,
        LaravelRuleAdapter, MaxQueryComplexityRule, MaxQueryDepthRule,
        ProvidesCacheableValidationRules, ProvidesValidationRules, QueryValidationContext,
        QueryValidationRule, RateLimitException, RateLimiterConfig, RateLimiterFn,
        RateLimiterRegistry, RegisteredValidator, RulesDirective, RulesForArrayDirective,
        RulesGatherer, ThrottleContext, ThrottleDecision, ThrottleDirective, ValidateDirective,
        ValidationEngine, ValidationErrorHandler, ValidationRulesProvider, Validator,
        ValidatorDirective, ValidatorRegistry, WithReferenceRule,
    };
    pub use lighthouse_macros::{
    directive, enum_type, include_schema, model, resolver, scalar, scope, scopes, validator,
};
}
