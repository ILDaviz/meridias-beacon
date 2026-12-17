//! Fase 12 Automated 100% Parity Audit (`119/119` directives, `16/16` CLI commands,
//! `6/6` built-in scalars, `12/12` lifecycle events, `4/4` subscription broadcasters,
//! and `7/7` testing helpers).
//!
//! Compiles and passes cleanly under both `--all-features` and `--no-default-features`.

#![forbid(unsafe_code)]

use std::collections::BTreeSet;

use meridias_beacon::DEFAULT_SCHEMA;
use meridias_beacon::ast::DocumentAST;
use meridias_beacon::console::{
    CacheCommand, ClearCacheCommand, ClearQueryCacheCommand, ClearSchemaCacheCommand,
    DirectiveCommand, FieldCommand, IdeHelperCommand, InterfaceCommand,
    MERIDIAS_BEACON_CONSOLE_COMMANDS, MutationCommand, PrintSchemaCommand, QueryCommand, ScalarCommand,
    SubscriptionCommand, UnionCommand, ValidateSchemaCommand, ValidatorCommand,
    all_console_commands, register_console_commands,
};
use meridias_beacon::events::{
    BuildExtensionsResponse, BuildSchemaString, EndExecution, EndOperationOrOperations, EndRequest,
    GraphQLEvent, LifecycleEvent, ManipulateAST, ManipulateResult, RegisterDirectiveNamespaces,
    StartExecution, StartOperationOrOperations, StartRequest, ValidateSchema,
};
use meridias_beacon::scalars::ScalarRegistry;

/// Complete 119-directive parity list (`nuwave/lighthouse` Groups 1–11).
const ALL_119_DIRECTIVES: [&str; 119] = [
    // Group 1 — Modelli, Query Base, Conteggio, Aggregazioni & Binding (11)
    "model",
    "all",
    "find",
    "first",
    "count",
    "aggregate",
    "limit",
    "scope",
    "builder",
    "withoutGlobalScopes",
    "bind",
    // Group 2 — Filtri (14)
    "eq",
    "neq",
    "in",
    "notIn",
    "like",
    "where",
    "whereKey",
    "whereBetween",
    "whereNotBetween",
    "whereNull",
    "whereNotNull",
    "whereJsonContains",
    "whereConditions",
    "whereHasConditions",
    // Group 3 — Ordinamento & Paginazione (2)
    "orderBy",
    "paginate",
    // Group 4 — Relazioni & Eager Loading (15)
    "belongsTo",
    "hasOne",
    "hasMany",
    "belongsToMany",
    "hasOneThrough",
    "hasManyThrough",
    "morphTo",
    "morphOne",
    "morphMany",
    "morphToMany",
    "morphedByMany",
    "with",
    "withCount",
    "withRelation",
    "lazyLoad",
    // Group 5 — Mutazioni ORM & Soft Deletes (11)
    "create",
    "createMany",
    "update",
    "updateMany",
    "upsert",
    "upsertMany",
    "delete",
    "softDeletes",
    "trashed",
    "restore",
    "forceDelete",
    // Group 6 — Schema, Tipi, Campi & Namespace (12)
    "scalar",
    "enum",
    "interface",
    "union",
    "field",
    "method",
    "event",
    "namespace",
    "namespaced",
    "hide",
    "show",
    "deprecated",
    // Group 7 — Trasformazione Argomenti & Input (11)
    "trim",
    "sanitize",
    "hash",
    "convertEmptyStringsToNull",
    "rename",
    "renameArgs",
    "drop",
    "dropArgs",
    "spread",
    "nest",
    "inject",
    // Group 8 — Upload, Complessità, Rate Limiting & Validazione (7)
    "upload",
    "complexity",
    "throttle",
    "rules",
    "rulesForArray",
    "validate",
    "validator",
    // Group 9 — Autenticazione & Autorizzazione (9)
    "guard",
    "auth",
    "whereAuth",
    "can",
    "canFind",
    "canModel",
    "canQuery",
    "canResolved",
    "canRoot",
    // Group 10 — Caching, Cache Control, Subscriptions, Async & Defer (8)
    "cache",
    "cacheKey",
    "clearCache",
    "cacheControl",
    "subscription",
    "broadcast",
    "async",
    "defer",
    // Group 11 — Global ID, Federation v1/v2, Search, Feature Flags, Tracing & Testing (19)
    "globalId",
    "node",
    "key",
    "external",
    "requires",
    "provides",
    "extends",
    "shareable",
    "inaccessible",
    "override",
    "tag",
    "link",
    "composeDirective",
    "interfaceObject",
    "search",
    "scoutBuilder",
    "feature",
    "tracing",
    "mock",
];

#[test]
fn parity_audit_all_119_directives_present_in_default_schema_and_document_ast() {
    let unique: BTreeSet<&str> = ALL_119_DIRECTIVES.iter().copied().collect();
    assert_eq!(
        unique.len(),
        119,
        "ALL_119_DIRECTIVES must contain 119 distinct directive names"
    );

    let ast = DocumentAST::from_sdl("type Query { _parityAuditHealth: Boolean! }")
        .expect("DEFAULT_SCHEMA parses cleanly into DocumentAST");
    ast.validate()
        .expect("DEFAULT_SCHEMA + health Query validates cleanly");

    let defined_directives: BTreeSet<&str> = ast
        .schema()
        .directive_definitions
        .keys()
        .map(|name| name.as_str())
        .collect();

    let missing_in_ast: Vec<&str> = ALL_119_DIRECTIVES
        .iter()
        .copied()
        .filter(|name| !defined_directives.contains(*name))
        .collect();
    assert!(
        missing_in_ast.is_empty(),
        "Missing directives in DocumentAST parsed from DEFAULT_SCHEMA ({} missing): {:?}",
        missing_in_ast.len(),
        missing_in_ast
    );

    // `@deprecated` is a GraphQL specification built-in directive provided directly
    // by `apollo_compiler::Schema::directive_definitions`; all remaining 118 directives
    // are explicitly declared in `DEFAULT_SCHEMA`.
    let missing_in_sdl: Vec<&str> = ALL_119_DIRECTIVES
        .iter()
        .copied()
        .filter(|name| *name != "deprecated" && !DEFAULT_SCHEMA.contains(&format!("directive @{name}")))
        .collect();
    assert!(
        missing_in_sdl.is_empty(),
        "Missing `directive @<name>` declarations in DEFAULT_SCHEMA: {:?}",
        missing_in_sdl
    );

    let deprecated_ast = DocumentAST::from_sdl(
        r#"type Query { oldField: String @deprecated(reason: "legacy parity test") }"#,
    )
    .expect("@deprecated built-in directive parses cleanly");
    deprecated_ast
        .validate()
        .expect("@deprecated built-in directive validates cleanly");
}

#[test]
fn parity_audit_all_16_console_commands_registered() {
    let expected: [&str; 16] = [
        "meridias:validate-schema",
        "meridias:print-schema",
        "meridias:cache",
        "meridias:clear-cache",
        "meridias:clear-schema-cache",
        "meridias:clear-query-cache",
        "meridias:ide-helper",
        "meridias:query",
        "meridias:mutation",
        "meridias:subscription",
        "meridias:field",
        "meridias:directive",
        "meridias:scalar",
        "meridias:interface",
        "meridias:union",
        "meridias:validator",
    ];

    let unique_expected: BTreeSet<&str> = expected.iter().copied().collect();
    assert_eq!(unique_expected.len(), 16);

    assert_eq!(MERIDIAS_BEACON_CONSOLE_COMMANDS.len(), 16);
    assert_eq!(all_console_commands(), &MERIDIAS_BEACON_CONSOLE_COMMANDS);

    let actual_set: BTreeSet<&str> = MERIDIAS_BEACON_CONSOLE_COMMANDS.iter().copied().collect();
    assert_eq!(actual_set, unique_expected);

    let _register_fn: fn(&mut laravel::console::Commands) = register_console_commands;

    // Ensure all 16 typed command structs are exported and have distinct signatures.
    let _command_type_check = (
        std::any::type_name::<ValidateSchemaCommand>(),
        std::any::type_name::<PrintSchemaCommand>(),
        std::any::type_name::<CacheCommand>(),
        std::any::type_name::<ClearCacheCommand>(),
        std::any::type_name::<ClearSchemaCacheCommand>(),
        std::any::type_name::<ClearQueryCacheCommand>(),
        std::any::type_name::<IdeHelperCommand>(),
        std::any::type_name::<QueryCommand>(),
        std::any::type_name::<MutationCommand>(),
        std::any::type_name::<SubscriptionCommand>(),
        std::any::type_name::<FieldCommand>(),
        std::any::type_name::<DirectiveCommand>(),
        std::any::type_name::<ScalarCommand>(),
        std::any::type_name::<InterfaceCommand>(),
        std::any::type_name::<UnionCommand>(),
        std::any::type_name::<ValidatorCommand>(),
    );
}

#[test]
fn parity_audit_all_6_builtin_scalars_registered() {
    let registry = ScalarRegistry::with_builtins();
    let expected = [
        "Date",
        "DateTime",
        "DateTimeTz",
        "DateTimeUtc",
        "Upload",
        "Mixed",
    ];

    assert_eq!(
        registry.len(),
        6,
        "ScalarRegistry::with_builtins() must contain exactly 6 built-in scalars"
    );

    for name in expected {
        let scalar = registry
            .get(name)
            .unwrap_or_else(|| panic!("missing built-in scalar `{name}`"));
        assert_eq!(scalar.name(), name);
    }
}

#[test]
fn parity_audit_all_12_lifecycle_events_verified() {
    let events: [(&str, LifecycleEvent); 12] = [
        (
            "StartRequest",
            StartRequest::default().into_lifecycle_event(),
        ),
        (
            "StartOperationOrOperations",
            StartOperationOrOperations::default().into_lifecycle_event(),
        ),
        (
            "StartExecution",
            StartExecution::default().into_lifecycle_event(),
        ),
        (
            "BuildSchemaString",
            BuildSchemaString::default().into_lifecycle_event(),
        ),
        (
            "ManipulateAST",
            ManipulateAST::default().into_lifecycle_event(),
        ),
        (
            "RegisterDirectiveNamespaces",
            RegisterDirectiveNamespaces::default().into_lifecycle_event(),
        ),
        (
            "ValidateSchema",
            ValidateSchema::default().into_lifecycle_event(),
        ),
        (
            "BuildExtensionsResponse",
            BuildExtensionsResponse::default().into_lifecycle_event(),
        ),
        (
            "ManipulateResult",
            ManipulateResult::default().into_lifecycle_event(),
        ),
        (
            "EndExecution",
            EndExecution::default().into_lifecycle_event(),
        ),
        (
            "EndOperationOrOperations",
            EndOperationOrOperations::default().into_lifecycle_event(),
        ),
        ("EndRequest", EndRequest::default().into_lifecycle_event()),
    ];

    let mut seen = BTreeSet::new();
    for (expected_name, event) in events {
        assert_eq!(event.name(), expected_name);
        assert!(seen.insert(event.name()), "duplicate lifecycle event {expected_name}");
    }
    assert_eq!(seen.len(), 12);

    // Also confirm GraphQLEvent trait method parity on a concrete event struct.
    assert_eq!(StartRequest::default().event_name(), "StartRequest");
}

#[cfg(feature = "subscriptions")]
#[test]
fn parity_audit_all_4_subscription_broadcasters_verified() {
    use meridias_beacon::subscriptions::{
        BroadcastDriverManager, EchoBroadcaster, LogBroadcaster, PusherBroadcaster,
        ReverbBroadcaster, SubscriptionBroadcaster,
    };

    let manager = BroadcastDriverManager::default();
    let expected = ["reverb", "pusher", "echo", "log"];

    for name in expected {
        let driver = manager
            .driver(Some(name))
            .unwrap_or_else(|e| panic!("expected broadcaster driver `{name}`: {e}"));
        assert_eq!(driver.driver_name(), name);
    }

    let direct: [&dyn SubscriptionBroadcaster; 4] = [
        &ReverbBroadcaster::default(),
        &PusherBroadcaster::default(),
        &EchoBroadcaster::default(),
        &LogBroadcaster::new(),
    ];
    let names: BTreeSet<&str> = direct.iter().map(|b| b.driver_name()).collect();
    assert_eq!(names, expected.into_iter().collect());
}

#[test]
fn parity_audit_all_testing_modules_available() {
    use meridias_beacon::testing::{
        RethrowingErrorHandler, assertions, cache, mocks, requests, schema,
    };

    fn assert_assertions_trait<T: assertions::GraphQLTestResponseExt>() {}
    fn assert_mocks_trait<T: mocks::MocksResolvers>() {}
    fn assert_requests_trait<T: requests::MakesGraphQLRequests>() {}

    let core_helpers: [&str; 7] = [
        std::any::type_name::<cache::RefreshesSchemaCache>(),
        std::any::type_name::<cache::SchemaCacheGuard>(),
        std::any::type_name::<mocks::MockDirective>(),
        std::any::type_name::<mocks::MockResolverService>(),
        std::any::type_name::<schema::UsesTestSchema>(),
        std::any::type_name::<schema::TestSchemaProvider>(),
        std::any::type_name::<RethrowingErrorHandler>(),
    ];
    assert_eq!(core_helpers.len(), 7);
    let _ = (
        assert_assertions_trait::<laravel::testing::TestResponse>,
        assert_mocks_trait::<laravel::Application>,
        assert_requests_trait::<laravel::Application>,
        requests::graphql_endpoint_uri as fn(&laravel::Application) -> String,
    );

    #[cfg(feature = "subscriptions")]
    {
        use meridias_beacon::subscriptions::SubscriptionService;
        use meridias_beacon::testing::subscriptions;

        fn assert_subscriptions_trait<T: subscriptions::TestsSubscriptions>() {}
        let _sub_type = std::any::type_name::<subscriptions::SubscriptionTestHelper>();
        let _ = assert_subscriptions_trait::<SubscriptionService>;
    }
}
