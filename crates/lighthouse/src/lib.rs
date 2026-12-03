#![forbid(unsafe_code)]
//! `lighthouse` — SDL-first GraphQL server framework for Laravel Rust.

pub mod ast;
pub mod auth;
pub mod cache;
pub mod cache_control;
pub mod config;
pub mod directives;
pub mod error;
pub mod events;
pub mod execution;
pub mod http;
pub mod order_by;
#[cfg(feature = "database")]
pub mod orm;
pub mod pagination;
pub mod provider;
pub mod scalars;
pub mod schema;
pub mod testing;
pub mod validation;
pub mod where_conditions;

#[doc(hidden)]
pub use async_trait as __async_trait;
#[doc(hidden)]
pub use inventory as __inventory;

/// Default embedded GraphQL schema containing Lighthouse's built-in scalars,
/// enums, and core directive definitions.
pub const DEFAULT_SCHEMA: &str = include_str!("../resources/default-schema.graphql");

pub use ast::{ASTBuilder, ASTCache, ASTHelper, CachedAST, DocumentAST};
pub use auth::{
    AuthDirective, AuthGuard, AuthenticatedUser, AuthenticationErrorHandler,
    AuthorizationErrorHandler, CanDirective, CanFindDirective, CanModelDirective,
    CanQueryDirective, CanResolvedDirective, CanRootDirective, ContextAuthGuard, FnAuthGuard,
    GateCallback, GraphQLPolicy, GuardDirective, GuardRegistry, PolicyContext, PolicyRegistry,
    QueryAuthorization, QueryPolicyCallback, WhereAuthDirective, access_to_result, box_policy,
    build_policy_args, unbox_policy,
};
pub use cache::{
    CACHE_DIRECTIVE_SDL, CACHE_KEY_DIRECTIVE_SDL, CLEAR_CACHE_DIRECTIVE_SDL, CacheClearIdSource,
    CacheDirective, CacheKeyAndTags, CacheKeyAndTagsGenerator, CacheKeyDirective,
    ClearCacheDirective, QueryCache, extract_parent_cache_key, find_cache_key_field,
};
pub use cache_control::{
    CACHE_CONTROL_DIRECTIVE_SDL, CacheControl, CacheControlDirective, CacheControlScope,
};
pub use config::LighthouseConfig;
pub use directives::{
    Directive, FieldMiddleware, FieldResolver, FieldValue, MockDirective, MockResolverService,
    NextField, SoftDeletesDirective, SoftDeletesManipulator, TrashedDirective, TrashedMode,
};
pub use error::{ClientSafe, LighthouseError, Result};
pub use events::{LifecycleEvent, LifecycleEventBus};
pub use lighthouse_macros::{
    directive, enum_type, include_schema, model, policy, resolver, scalar, scope, scopes, validator,
};
pub use order_by::{
    OrderByAggregate, OrderByClause, OrderByDirectiveConfig, OrderByHandler, OrderByManipulator,
    OrderByMetadata, OrderByRelationConfig, OrderByRelationMetadata, SortDirection,
};
#[cfg(feature = "database")]
pub use orm::{
    AggregateFunction, AggregateModelsLoader, AnnotatedObject, BatchKey, BatchLoaderRegistry,
    BindDefinition, BindDirective, BuilderInvocation, ColumnDescriptor, CountModelsLoader,
    DelegatesPreSaveArguments, ErasedModel, ExistenceAction, ForceDeleteDirective, GraphQLModel,
    LoadedRelation, ManyModelMutationDirective, ManyMutationKind, ModelAdapter, ModelBinding,
    ModelFilter, ModelRegistry, ModelsLoader, ModifyModelExistenceDirective, NestedBelongsTo,
    NestedManyToMany, NestedMorphTo, NestedOneToMany, NestedOneToOne, PaginatedModelsLoader,
    PendingBinding, PivotObject, QueryCounter, QuerySpec, RelationBatchLoader, RelationDescriptor,
    RelationKind, RelationSpec, ResolveNested, RestoreDirective, SaveModel, ScopeInvocation,
    SimpleModelsLoader, TransactionalMutations, UpdateModel, UpsertModel, decode_global_id,
    encode_global_id,
};
pub use pagination::{
    ConnectionField, Cursor, PageInfo, PaginationArgs, PaginationManipulator, PaginationType,
    PaginationWindow, PaginatorField, PaginatorInfo, SimplePaginatorField, SimplePaginatorInfo,
    ZeroPerPageLengthAwarePaginator, ZeroPerPagePaginator, paginate_slice,
};
pub use provider::{LighthouseRegistry, LighthouseServiceProvider};
pub use scalars::{
    Date, DateFormat, DateScalar, DateTime, DateTimeTz, DateTimeUtc, EnumRegistry, GraphQLEnum,
    GraphQLScalar, LaravelEnumType, MixedScalar, ScalarRegistry, Upload, UploadedFile,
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
pub use where_conditions::{
    HasCondition, Operator, SQLOperator, WhereConditionNode, WhereConditionsDirective,
    WhereConditionsDirectiveConfig, WhereConditionsHandler, WhereConditionsHandlerCallback,
    WhereConditionsManipulator, WhereHasConditionsDirective, WhereHasConditionsManipulator,
};

/// Commonly used types and traits for `lighthouse` applications.
pub mod prelude {
    pub use crate::ast::{
        ASTBuilder, ASTCache, ASTHelper, ArgManipulator, CachedAST, ConvertedType, DocumentAST,
        ExecutableTypeNodeConverter, FallbackTypeNodeConverter, FieldManipulator,
        InputFieldManipulator, ManipulatorSet, TypeExtensionManipulator, TypeManipulator,
        TypeNodeConverter,
    };
    pub use crate::auth::{
        AuthDirective, AuthGuard, AuthenticatedUser, AuthenticationErrorHandler,
        AuthorizationErrorHandler, CanDirective, CanFindDirective, CanModelDirective,
        CanQueryDirective, CanResolvedDirective, CanRootDirective, ContextAuthGuard, FnAuthGuard,
        GateCallback, GraphQLPolicy, GuardDirective, GuardRegistry, PolicyContext, PolicyRegistry,
        QueryAuthorization, QueryPolicyCallback, WhereAuthDirective, access_to_result,
    };
    pub use crate::cache::{
        CACHE_DIRECTIVE_SDL, CACHE_KEY_DIRECTIVE_SDL, CLEAR_CACHE_DIRECTIVE_SDL,
        CacheClearIdSource, CacheDirective, CacheKeyAndTags, CacheKeyAndTagsGenerator,
        CacheKeyDirective, ClearCacheDirective, QueryCache, extract_parent_cache_key,
        find_cache_key_field,
    };
    pub use crate::cache_control::{
        CACHE_CONTROL_DIRECTIVE_SDL, CacheControl, CacheControlDirective, CacheControlScope,
    };
    pub use crate::config::LighthouseConfig;
    pub use crate::directives::{
        ArgBuilderDirective, ArgDirective, ArgDirectiveForArray, ArgResolver, ArgSanitizerDirective,
        ArgTransformerDirective, ArgTraversalDirective, ComplexityResolverDirective, Directive,
        FieldBuilderDirective, FieldMiddleware, FieldResolver, FieldValue, MockDirective,
        MockResolverService, NextField, NextType, PreSaveArgumentsAware, ProvidesResolver,
        SaveAwareArgResolver, SoftDeletesDirective, SoftDeletesManipulator, TransformArgsDirective,
        TrashedDirective, TrashedMode, TypeMiddleware, TypeResolver, TypeValue,
    };
    pub use crate::error::{ClientSafe, LighthouseError, Result};
    pub use crate::events::{GraphQLEvent, LifecycleEvent, LifecycleEventBus};
    pub use crate::order_by::{
        OrderByAggregate, OrderByClause, OrderByDirectiveConfig, OrderByHandler,
        OrderByManipulator, OrderByMetadata, OrderByRelationConfig, OrderByRelationMetadata,
        SortDirection,
    };
    #[cfg(feature = "database")]
    pub use crate::orm::{
        AggregateFunction, AggregateModelsLoader, AnnotatedObject, BatchKey, BatchLoaderRegistry,
        BindDefinition, BindDirective, BuilderInvocation, ColumnDescriptor, CountModelsLoader,
        DelegatesPreSaveArguments, ErasedModel, ExistenceAction, ForceDeleteDirective,
        GraphQLModel, LoadedRelation, ManyModelMutationDirective, ManyMutationKind, ModelAdapter,
        ModelBinding, ModelFilter, ModelRegistry, ModelsLoader, ModifyModelExistenceDirective,
        NestedBelongsTo, NestedManyToMany, NestedMorphTo, NestedOneToMany, NestedOneToOne,
        PaginatedModelsLoader, PendingBinding, PivotObject, QueryCounter, QuerySpec,
        RelationBatchLoader, RelationDescriptor, RelationKind, RelationSpec, ResolveNested,
        RestoreDirective, SaveModel, ScopeInvocation, SimpleModelsLoader, TransactionalMutations,
        UpdateModel, UpsertModel, decode_global_id, encode_global_id,
    };
    pub use crate::pagination::{
        ConnectionField, Cursor, PageInfo, PaginationArgs, PaginationManipulator, PaginationType,
        PaginationWindow, PaginatorField, PaginatorInfo, SimplePaginatorField, SimplePaginatorInfo,
        ZeroPerPageLengthAwarePaginator, ZeroPerPagePaginator, paginate_slice,
    };
    pub use crate::provider::{
        LighthouseRegistry, LighthouseServiceProvider, RegisteredDirective, RegisteredModel,
        RegisteredPolicy, RegisteredScalar,
    };
    pub use crate::scalars::{
        Date, DateFormat, DateScalar, DateTime, DateTimeTz, DateTimeUtc, EnumRegistration,
        EnumRegistry, EnumVariantMeta, GraphQLEnum, GraphQLScalar, LaravelEnumType, MixedScalar,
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
    pub use crate::where_conditions::{
        HasCondition, Operator, SQLOperator, WhereConditionNode, WhereConditionsDirective,
        WhereConditionsDirectiveConfig, WhereConditionsHandler, WhereConditionsHandlerCallback,
        WhereConditionsManipulator, WhereHasConditionsDirective, WhereHasConditionsManipulator,
    };
    pub use lighthouse_macros::{
        directive, enum_type, include_schema, model, policy, resolver, scalar, scope, scopes,
        validator,
    };
}
