//! Fase 11 end-to-end HTTP, schema, ORM, and feature-gate integration tests:
//! - Apollo Federation v1/v2 (`POST /graphql` `_service { sdl }`, `_entities` batched with
//!   exact order preservation & union inline fragments, all 12 directives, SQLite ORM fallback)
//! - Relay GlobalId & Node (`@globalId` argument decoding & output encoding, `Query.node(id:)`,
//!   and SQLite ORM `@node` lookup)
//! - Full-text Search (`@search` + `@scoutBuilder` composed with `@paginate` & `@all`, plus
//!   `InMemorySearchEngine` and SQLite ORM fallback)
//! - Feature Flags (`@feature` hiding types/fields/args in introspection and blocking execution)
//! - Execution Tracing (`ApolloTracing` `extensions.tracing`, selective `@tracing`, and
//!   `FederatedTracing` `extensions.ftv1` via `apollo-federation-include-trace: ftv1`)
//! - `SchemaValidator` Fase 11 directive rules & `--no-default-features` feature-gate safety.

use meridias_beacon::ast::DocumentAST;
use meridias_beacon::error::MeridiasBeaconError;
use meridias_beacon::schema::SchemaValidator;

#[test]
fn schema_validator_validates_and_rejects_phase11_directives() {
    let valid_sdl = r#"
        type Query {
            article(id: ID! @globalId(decode: "ID")): Article
            articles(
                q: String! @search(within: "articles")
                published: Boolean @scoutBuilder(method: "onlyPublished")
            ): [Article!]! @feature(name: "search_v2") @tracing
        }

        type Article @node(resolver: "ArticleNode") @tracing {
            id: ID! @globalId
            title: String! @feature(name: "titles", enabled: true)
        }
    "#;

    let valid_doc = DocumentAST::from_sdl(valid_sdl).expect("valid Fase 11 SDL parses");
    SchemaValidator::new()
        .validate(&valid_doc)
        .expect("valid Fase 11 SDL validates cleanly");

    let invalid_cases = [
        (
            "invalid @globalId(decode: \"BAD\")",
            r#"type Query { ping(id: ID! @globalId(decode: "BAD")): String }"#,
        ),
        (
            "empty @node(resolver: \"\")",
            r#"type Query { ping: String } type Item @node(resolver: "") { id: ID! }"#,
        ),
        (
            "empty @search(within: \"\")",
            r#"type Query { ping(q: String! @search(within: "")): String }"#,
        ),
        (
            "empty @scoutBuilder(method: \"\")",
            r#"type Query { ping(b: Boolean @scoutBuilder(method: "")): String }"#,
        ),
        (
            "empty @feature(name: \"\")",
            r#"type Query { ping: String @feature(name: "") }"#,
        ),
    ];

    for (label, bad_sdl) in invalid_cases {
        let doc = DocumentAST::from_sdl(bad_sdl).expect("SDL parses before custom validation");
        let err = SchemaValidator::new()
            .validate(&doc)
            .expect_err(&format!("expected validation failure for {label}"));
        assert!(
            matches!(
                err,
                MeridiasBeaconError::Validation { .. } | MeridiasBeaconError::Directive(_)
            ),
            "unexpected error type for {label}: {err:?}"
        );
    }
}

#[cfg(not(feature = "global-id"))]
#[tokio::test]
async fn feature_gate_global_id_disabled_returns_clean_error() {
    use std::sync::Arc;

    use meridias_beacon::execution::{
        ExecutableSchema, ExecutionRequest, UserGraphQLContext, execute_query_with_context,
    };
    use serde_json::json;

    let sdl = r#"
        interface Node {
            id: ID!
        }

        type Item implements Node {
            id: ID! @globalId
            name: String!
        }

        type Query {
            item(id: ID! @globalId(decode: "ID")): Item
            plainItem: Item
            node(id: ID!): Node
        }
    "#;

    let mut schema = ExecutableSchema::parse(sdl).expect("schema parses");
    schema.register_resolver("Query.item", |_, _| async {
        Ok(meridias_beacon::execution::ResolvedValue::from_json(json!({
            "id": "1",
            "name": "Widget"
        })))
    });
    schema.register_resolver("Query.plainItem", |_, _| async {
        Ok(meridias_beacon::execution::ResolvedValue::from_json(json!({
            "id": "1",
            "name": "Widget"
        })))
    });

    let ctx = Arc::new(UserGraphQLContext::new());
    let arg_resp = execute_query_with_context(
        &schema,
        &ExecutionRequest::new(r#"query { item(id: "SXRlbTox") { name } }"#),
        ctx.clone(),
        true,
    )
    .await
    .to_json();
    let arg_msg = arg_resp["errors"][0]["message"].as_str().unwrap_or("");
    assert!(
        arg_msg.contains("global-id"),
        "expected global-id feature error for arg decode, got: {arg_resp}"
    );

    let out_resp = execute_query_with_context(
        &schema,
        &ExecutionRequest::new(r#"query { plainItem { id name } }"#),
        ctx.clone(),
        true,
    )
    .await
    .to_json();
    let out_msg = out_resp["errors"][0]["message"].as_str().unwrap_or("");
    assert!(
        out_msg.contains("global-id"),
        "expected global-id feature error for output encode, got: {out_resp}"
    );

    let node_resp = execute_query_with_context(
        &schema,
        &ExecutionRequest::new(r#"query { node(id: "SXRlbTox") { id } }"#),
        ctx,
        true,
    )
    .await
    .to_json();
    let node_msg = node_resp["errors"][0]["message"].as_str().unwrap_or("");
    assert!(
        node_msg.contains("global-id"),
        "expected global-id feature error for Query.node, got: {node_resp}"
    );
}

#[cfg(not(feature = "federation"))]
#[tokio::test]
async fn feature_gate_federation_disabled_returns_clean_error() {
    use std::sync::Arc;

    use meridias_beacon::execution::{
        ExecutableSchema, ExecutionRequest, UserGraphQLContext, execute_query_with_context,
    };

    let sdl = r#"
        scalar _Any
        type _Service { sdl: String! }
        type Query {
            _service: _Service!
        }
    "#;

    let schema = ExecutableSchema::parse(sdl).expect("schema parses");
    let resp = execute_query_with_context(
        &schema,
        &ExecutionRequest::new("query { _service { sdl } }"),
        Arc::new(UserGraphQLContext::new()),
        true,
    )
    .await
    .to_json();

    let msg = resp["errors"][0]["message"].as_str().unwrap_or("");
    assert!(
        msg.contains("federation"),
        "expected federation feature error, got: {resp}"
    );
}

#[cfg(not(feature = "search"))]
#[tokio::test]
async fn feature_gate_search_disabled_returns_clean_error() {
    use std::sync::Arc;

    use meridias_beacon::execution::{
        ExecutableSchema, ExecutionRequest, UserGraphQLContext, execute_query_with_context,
    };

    let sdl = r#"
        type Article {
            id: ID!
            title: String!
        }

        type Query {
            articles(q: String! @search): [Article!]!
        }
    "#;

    let schema = ExecutableSchema::parse(sdl).expect("schema parses");
    let resp = execute_query_with_context(
        &schema,
        &ExecutionRequest::new(r#"query { articles(q: "rust") { id } }"#),
        Arc::new(UserGraphQLContext::new()),
        true,
    )
    .await
    .to_json();

    let msg = resp["errors"][0]["message"].as_str().unwrap_or("");
    assert!(
        msg.contains("search"),
        "expected search feature error, got: {resp}"
    );
}

#[cfg(not(feature = "feature-flags"))]
#[tokio::test]
async fn feature_gate_feature_flags_disabled_returns_clean_error() {
    use std::sync::Arc;

    use meridias_beacon::execution::{
        ExecutableSchema, ExecutionRequest, UserGraphQLContext, execute_query_with_context,
    };

    let sdl = r#"
        type Query {
            betaThing: String! @feature(name: "beta")
        }
    "#;

    let schema = ExecutableSchema::parse(sdl).expect("schema parses");
    let resp = execute_query_with_context(
        &schema,
        &ExecutionRequest::new("query { betaThing }"),
        Arc::new(UserGraphQLContext::new()),
        true,
    )
    .await
    .to_json();

    let msg = resp["errors"][0]["message"].as_str().unwrap_or("");
    assert!(
        msg.contains("feature-flags"),
        "expected feature-flags feature error, got: {resp}"
    );
}

#[cfg(feature = "federation")]
mod end_to_end_federation {
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };

    use laravel::Application;
    use meridias_beacon::execution::ResolvedValue;
    use meridias_beacon::provider::MeridiasBeaconServiceProvider;
    use meridias_beacon::testing::{GraphQLTestResponseExt, MakesGraphQLRequests};
    use serde_json::{Value as JsonValue, json};

    fn federated_v2_app(batch_calls: Arc<AtomicUsize>) -> Application {
        let sdl = r#"
            extend schema
                @link(
                    url: "https://specs.apollo.dev/federation/v2.3",
                    for: EXECUTION,
                    import: ["@key", "@shareable", "@override", "@inaccessible", "@tag"]
                )
                @composeDirective(name: "@customTag")

            directive @customTag on FIELD_DEFINITION

            type Product @key(fields: "id") @shareable @tag(name: "catalog") {
                id: ID!
                sku: String! @customTag
                price: Int! @override(from: "legacy-catalog", label: "percent(100)")
                secretMargin: Int @inaccessible
                vendor: Vendor! @provides(fields: "name")
            }

            type Vendor @extends @key(fields: "id") {
                id: ID! @external
                name: String! @external
                score: Int @requires(fields: "name")
            }

            type Review @key(fields: "id") {
                id: ID!
                body: String!
            }

            type InternalMetrics @interfaceObject @key(fields: "id") {
                id: ID!
                views: Int!
            }

            type Query {
                catalogCount: Int! @mock(key: "catalogCount")
            }
        "#;

        let calls = Arc::clone(&batch_calls);
        Application::configure()
            .for_testing(env!("CARGO_MANIFEST_DIR"))
            .with_providers(move |providers| {
                let provider = MeridiasBeaconServiceProvider::new()
                    .schema_sdl(sdl)
                    .register_batched_entity_resolver_fn("Product", move |reps, _ctx| {
                        let calls = Arc::clone(&calls);
                        Box::pin(async move {
                            calls.fetch_add(1, Ordering::SeqCst);
                            let out = reps
                                .into_iter()
                                .map(|rep| {
                                    let id = rep
                                        .get("id")
                                        .and_then(JsonValue::as_str)
                                        .unwrap_or("missing");
                                    if id == "404" {
                                        ResolvedValue::Null
                                    } else {
                                        ResolvedValue::from_json(json!({
                                            "__typename": "Product",
                                            "id": id,
                                            "sku": format!("SKU-{id}"),
                                            "price": if id == "1" { 100 } else { 250 }
                                        }))
                                    }
                                })
                                .collect();
                            Ok(out)
                        })
                    })
                    .register_entity_resolver_fn("Review", |rep, _ctx| Box::pin(async move {
                        let id = rep.get("id").and_then(JsonValue::as_str).unwrap_or("0");
                        Ok(ResolvedValue::from_json(json!({
                            "__typename": "Review",
                            "id": id,
                            "body": format!("Review #{id}")
                        })))
                    }));
                provider.mocks().register("catalogCount", |_| async { Ok(42i64.into()) });
                providers.add(provider);
            })
            .create()
    }

    #[tokio::test]
    async fn http_federation_v2_service_sdl_and_batched_entities_preserve_order() {
        let batch_calls = Arc::new(AtomicUsize::new(0));
        let app = federated_v2_app(Arc::clone(&batch_calls));

        // 1. Query _service { sdl }
        let service_resp = app.graphql("query { _service { sdl } }").await;
        service_resp.assert_graphql_ok();
        let sdl = service_resp.graphql_data()["_service"]["sdl"]
            .as_str()
            .expect("_service.sdl string")
            .to_owned();

        assert!(sdl.contains("@link("), "missing @link in SDL: {sdl}");
        assert!(sdl.contains("@composeDirective"), "missing @composeDirective: {sdl}");
        assert!(sdl.contains("@key(fields: \"id\")"), "missing @key: {sdl}");
        assert!(sdl.contains("@shareable"), "missing @shareable: {sdl}");
        assert!(sdl.contains("@override("), "missing @override: {sdl}");
        assert!(sdl.contains("@inaccessible"), "missing @inaccessible: {sdl}");
        assert!(sdl.contains("@tag(name: \"catalog\")"), "missing @tag: {sdl}");
        assert!(sdl.contains("@provides("), "missing @provides: {sdl}");
        assert!(sdl.contains("@requires("), "missing @requires: {sdl}");
        assert!(sdl.contains("@external"), "missing @external: {sdl}");
        assert!(sdl.contains("@extends"), "missing @extends: {sdl}");
        assert!(sdl.contains("@interfaceObject"), "missing @interfaceObject: {sdl}");
        // FederationPrinter strips internal directives & Federation boilerplate
        assert!(!sdl.contains("@mock("), "internal @mock leaked in SDL: {sdl}");
        assert!(!sdl.contains("type _Service"), "_Service leaked in SDL: {sdl}");
        assert!(!sdl.contains("scalar _Any"), "_Any leaked in SDL: {sdl}");
        assert!(!sdl.contains("union _Entity"), "_Entity leaked in SDL: {sdl}");
        assert!(!sdl.contains("_entities("), "_entities leaked in SDL: {sdl}");

        // 2. Query _entities with interleaved types & missing entity: Product(1), Review(9), Product(404), Product(2)
        let entities_query = r#"
            query($reps: [_Any!]!) {
                _entities(representations: $reps) {
                    __typename
                    ... on Product {
                        id
                        sku
                        price
                    }
                    ... on Review {
                        id
                        body
                    }
                }
            }
        "#;
        let reps = json!([
            { "__typename": "Product", "id": "1" },
            { "__typename": "Review", "id": "9" },
            { "__typename": "Product", "id": "404" },
            { "__typename": "Product", "id": "2" }
        ]);
        let ent_resp = app
            .graphql_with_variables(entities_query, json!({ "reps": reps }))
            .await;
        ent_resp.assert_graphql_ok();

        assert_eq!(
            ent_resp.graphql_data()["_entities"],
            json!([
                { "__typename": "Product", "id": "1", "sku": "SKU-1", "price": 100 },
                { "__typename": "Review", "id": "9", "body": "Review #9" },
                null,
                { "__typename": "Product", "id": "2", "sku": "SKU-2", "price": 250 }
            ])
        );
        // Grouped all 3 Product representations into a SINGLE batch call!
        assert_eq!(batch_calls.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn http_federation_v2_12_service_sdl_and_import_enforcement() {
        use meridias_beacon::schema::{InMemorySchemaSourceProvider, SchemaBuilder};

        // 1. Building a schema with an unimported Federation v2 directive fails clearly.
        let unimported_sdl = r#"
            extend schema @link(url: "https://specs.apollo.dev/federation/v2.3", import: ["@key"])
            type User @key(fields: "id") {
                id: ID!
                secret: String! @authenticated
            }
            type Query {
                user: User
            }
        "#;
        let err = SchemaBuilder::new(Arc::new(InMemorySchemaSourceProvider::new(
            "schema.graphql",
            unimported_sdl,
        )))
        .build_sync()
        .expect_err("unimported @authenticated must fail schema build");
        assert!(
            err.to_string().contains("@authenticated") && err.to_string().contains("@link"),
            "unexpected error: {err}"
        );

        // 2. Full Federation v2.12 subgraph prints all router directives across SDL locations
        //    and strips subgraph-only @guard (defense in depth).
        let sdl = r#"
            extend schema
                @link(
                    url: "https://specs.apollo.dev/federation/v2.12",
                    import: [
                        "@key",
                        "@tag",
                        "@authenticated",
                        "@requiresScopes",
                        "@policy",
                        "@context",
                        "@fromContext",
                        "@cost",
                        "@listSize",
                        "@cacheTag"
                    ]
                )
                @tag(name: "billing")

            scalar Money @authenticated @cost(weight: 1)

            enum Currency @cost(weight: 1) {
                EUR @tag(name: "default")
                USD
            }

            type Invoice
                @key(fields: "id")
                @authenticated
                @context(name: "invoiceCtx")
                @cacheTag(format: "invoice-{$key.id}") {
                id: ID!
                amount: Money! @policy(policies: [["billing:read"]]) @guard(with: ["web"])
                notes(ref: String @fromContext(field: "$invoiceCtx { id }")): [String!]!
                    @requiresScopes(scopes: [["read:invoices"], ["admin"]])
                    @listSize(assumedSize: 10)
            }

            type Query {
                invoice: Invoice
            }
        "#;

        let app = Application::configure()
            .for_testing(env!("CARGO_MANIFEST_DIR"))
            .with_providers(move |providers| {
                providers.add(MeridiasBeaconServiceProvider::new().schema_sdl(sdl));
            })
            .create();

        let resp = app.graphql("query { _service { sdl } }").await;
        resp.assert_graphql_ok();
        let printed = resp.graphql_data()["_service"]["sdl"]
            .as_str()
            .expect("_service.sdl string")
            .to_owned();

        for expected in [
            "@tag(name: \"billing\")",
            "scalar Money @authenticated @cost(weight: 1)",
            "enum Currency @cost(weight: 1)",
            "EUR @tag(name: \"default\")",
            "@cacheTag(format: \"invoice-{$key.id}\")",
            "@context(name: \"invoiceCtx\")",
            "@policy(policies: [[\"billing:read\"]])",
            "@fromContext(field: \"$invoiceCtx { id }\")",
            "@requiresScopes(scopes: [[\"read:invoices\"], [\"admin\"]])",
            "@listSize(assumedSize: 10)",
        ] {
            assert!(
                printed.contains(expected),
                "expected `{expected}` in _service.sdl:\n{printed}"
            );
        }
        assert!(!printed.contains("@guard"), "@guard leaked in _service.sdl:\n{printed}");
        assert!(
            !printed.contains("federation__"),
            "federation__* helper scalar leaked in _service.sdl:\n{printed}"
        );

        // 3. App-defined directive sharing a name with a Federation v2 directive works end-to-end.
        let app_defined_sdl = r#"
            extend schema @link(url: "https://specs.apollo.dev/federation/v2.3", import: ["@key"])
            directive @policy(role: String!) on FIELD_DEFINITION

            type Account @key(fields: "id") {
                id: ID!
                balance: Int! @policy(role: "finance")
            }

            type Query {
                account: Account
            }
        "#;
        let app2 = Application::configure()
            .for_testing(env!("CARGO_MANIFEST_DIR"))
            .with_providers(move |providers| {
                providers.add(MeridiasBeaconServiceProvider::new().schema_sdl(app_defined_sdl));
            })
            .create();
        let resp2 = app2.graphql("query { _service { sdl } }").await;
        resp2.assert_graphql_ok();
        let printed2 = resp2.graphql_data()["_service"]["sdl"]
            .as_str()
            .expect("_service.sdl string")
            .to_owned();
        assert!(printed2.contains("directive @policy(role: String!) on FIELD_DEFINITION"));
        assert!(printed2.contains("@policy(role: \"finance\")"));
    }

    #[cfg(feature = "database")]
    mod orm_entities {
        use laravel::Application;
        use laravel::db::DatabaseManager;
        use laravel::model::model;
        use meridias_beacon::provider::MeridiasBeaconServiceProvider;
        use meridias_beacon::testing::{GraphQLTestResponseExt, MakesGraphQLRequests};
        use serde_json::json;

        #[meridias_beacon::model]
        #[model(table = "fed_items")]
        pub struct FedItem {
            pub id: i64,
            pub name: String,
        }

        fn orm_fed_app() -> Application {
            let sdl = r#"
                input CreateFedItemInput {
                    name: String!
                }

                type FedItem @model(class: "FedItem") @key(fields: "id") {
                    id: ID!
                    name: String!
                }

                type Query {
                    items: [FedItem!]! @all(model: "FedItem")
                }

                type Mutation {
                    createFedItem(input: CreateFedItemInput! @spread): FedItem! @create(model: "FedItem")
                }
            "#;

            Application::configure()
                .for_testing(env!("CARGO_MANIFEST_DIR"))
                .with_envs([
                    ("DB_CONNECTION", "sqlite"),
                    ("DATABASE_URL", "sqlite::memory:"),
                ])
                .with_providers(move |providers| {
                    providers.add(
                        MeridiasBeaconServiceProvider::new()
                            .schema_sdl(sdl)
                            .register_model::<FedItem>(),
                    );
                })
                .create()
        }

        #[laravel::test(app = orm_fed_app)]
        async fn http_federation_entities_resolves_orm_models_from_sqlite(app: Application) {
            let db = app.resolve::<DatabaseManager>().await;
            let conn = db.default_connection().expect("sqlite connection");
            conn.schema()
                .create("fed_items", |t| {
                    t.id();
                    t.string("name");
                })
                .await
                .expect("create fed_items");

            let r1 = app
                .graphql(r#"mutation { createFedItem(input: { name: "Alpha" }) { id } }"#)
                .await;
            let id1 = r1.assert_graphql_ok().graphql_data()["createFedItem"]["id"].clone();
            let r2 = app
                .graphql(r#"mutation { createFedItem(input: { name: "Beta" }) { id } }"#)
                .await;
            let id2 = r2.assert_graphql_ok().graphql_data()["createFedItem"]["id"].clone();

            let resp = app
                .graphql_with_variables(
                    r#"
                    query($reps: [_Any!]!) {
                        _entities(representations: $reps) {
                            __typename
                            ... on FedItem {
                                id
                                name
                            }
                        }
                    }
                    "#,
                    json!({
                        "reps": [
                            { "__typename": "FedItem", "id": id2 },
                            { "__typename": "FedItem", "id": id1 }
                        ]
                    }),
                )
                .await;
            resp.assert_graphql_ok();
            assert_eq!(
                resp.graphql_data()["_entities"],
                json!([
                    { "__typename": "FedItem", "id": id2, "name": "Beta" },
                    { "__typename": "FedItem", "id": id1, "name": "Alpha" }
                ])
            );
        }
    }
}

#[cfg(feature = "global-id")]
mod end_to_end_global_id {
    use laravel::Application;
    use meridias_beacon::execution::ResolvedValue;
    use meridias_beacon::global_id::{Base64GlobalId, GlobalId};
    use meridias_beacon::provider::MeridiasBeaconServiceProvider;
    use meridias_beacon::testing::{GraphQLTestResponseExt, MakesGraphQLRequests};
    use serde_json::{Value as JsonValue, json};

    fn relay_app() -> Application {
        let sdl = r#"
            input TransferInput {
                targetId: ID! @globalId(decode: "ID")
                note: String!
            }

            type Account @node {
                id: ID! @globalId
                name: String!
            }

            type Query {
                account(id: ID! @globalId(decode: "ID")): Account
                inspectId(
                    asArray: ID! @globalId(decode: "ARRAY")
                    asType: ID! @globalId(decode: "TYPE")
                ): String!
            }

            type Mutation {
                transfer(input: TransferInput! @spread): String!
            }
        "#;

        Application::configure()
            .for_testing(env!("CARGO_MANIFEST_DIR"))
            .with_providers(move |providers| {
                providers.add(
                    MeridiasBeaconServiceProvider::new()
                        .schema_sdl(sdl)
                        .register_node_resolver("Account", |id, _ctx| async move {
                            if id == "7" {
                                Ok(Some(ResolvedValue::from_json(json!({
                                    "id": "7",
                                    "name": "Ada Lovelace"
                                }))))
                            } else {
                                Ok(None)
                            }
                        })
                        .register_resolver("Query.account", |args| async move {
                            let id = args.get("id").and_then(JsonValue::as_str).unwrap_or("");
                            Ok(json!({
                                "id": id,
                                "name": format!("Account #{id}")
                            }))
                        })
                        .register_resolver("Query.inspectId", |args| async move {
                            let arr = &args["asArray"];
                            let ty = args["asType"].as_str().unwrap_or("");
                            Ok(JsonValue::String(format!("{ty}:{}:{}", arr[0], arr[1])))
                        })
                        .register_resolver("Mutation.transfer", |args| async move {
                            let target = args["targetId"].as_str().unwrap_or("");
                            let note = args["note"].as_str().unwrap_or("");
                            Ok(JsonValue::String(format!("to={target} note={note}")))
                        }),
                );
            })
            .create()
    }

    #[laravel::test(app = relay_app)]
    async fn http_global_id_encode_decode_and_relay_node_query(app: Application) {
        let codec = Base64GlobalId::new();
        let encoded_7 = codec.encode("Account", "7");
        assert_eq!(encoded_7, "QWNjb3VudDo3");

        // 1. Argument decode ("ID") + output field encode (`Account.id @globalId`)
        let acct_resp = app
            .graphql_with_variables(
                "query($id: ID!) { account(id: $id) { id name } }",
                json!({ "id": encoded_7 }),
            )
            .await;
        acct_resp.assert_graphql_ok();
        assert_eq!(
            acct_resp.graphql_data()["account"],
            json!({
                "id": encoded_7,
                "name": "Account #7"
            })
        );

        // 2. Decode modes ARRAY and TYPE
        let inspect_resp = app
            .graphql_with_variables(
                "query($id: ID!) { inspectId(asArray: $id, asType: $id) }",
                json!({ "id": encoded_7 }),
            )
            .await;
        inspect_resp.assert_graphql_ok();
        assert_eq!(
            inspect_resp.graphql_data()["inspectId"],
            json!("Account:\"Account\":\"7\"")
        );

        // 3. Input field @globalId via @spread
        let mut_resp = app
            .graphql_with_variables(
                r#"mutation($input: TransferInput!) { transfer(input: $input) }"#,
                json!({ "input": { "targetId": encoded_7, "note": "payout" } }),
            )
            .await;
        mut_resp.assert_graphql_ok();
        assert_eq!(
            mut_resp.graphql_data()["transfer"],
            json!("to=7 note=payout")
        );

        // 4. Relay `Query.node(id: ID!): Node` auto-resolution with inline fragment & encoded id
        let node_resp = app
            .graphql_with_variables(
                r#"query($id: ID!) {
                    node(id: $id) {
                        __typename
                        id
                        ... on Account {
                            name
                        }
                    }
                }"#,
                json!({ "id": encoded_7 }),
            )
            .await;
        node_resp.assert_graphql_ok();
        assert_eq!(
            node_resp.graphql_data()["node"],
            json!({
                "__typename": "Account",
                "id": encoded_7,
                "name": "Ada Lovelace"
            })
        );
    }

    #[cfg(feature = "database")]
    mod orm_node {
        use laravel::Application;
        use laravel::db::DatabaseManager;
        use laravel::model::model;
        use meridias_beacon::global_id::{Base64GlobalId, GlobalId};
        use meridias_beacon::provider::MeridiasBeaconServiceProvider;
        use meridias_beacon::testing::{GraphQLTestResponseExt, MakesGraphQLRequests};
        use serde_json::json;

        #[meridias_beacon::model]
        #[model(table = "relay_users")]
        pub struct RelayUser {
            pub id: i64,
            pub email: String,
        }

        fn orm_node_app() -> Application {
            let sdl = r#"
                input CreateRelayUserInput {
                    email: String!
                }

                type RelayUser @model(class: "RelayUser") @node {
                    id: ID! @globalId
                    email: String!
                }

                type Query {
                    users: [RelayUser!]! @all(model: "RelayUser")
                }

                type Mutation {
                    createRelayUser(input: CreateRelayUserInput! @spread): RelayUser! @create(model: "RelayUser")
                }
            "#;

            Application::configure()
                .for_testing(env!("CARGO_MANIFEST_DIR"))
                .with_envs([
                    ("DB_CONNECTION", "sqlite"),
                    ("DATABASE_URL", "sqlite::memory:"),
                ])
                .with_providers(move |providers| {
                    providers.add(
                        MeridiasBeaconServiceProvider::new()
                            .schema_sdl(sdl)
                            .register_model::<RelayUser>(),
                    );
                })
                .create()
        }

        #[laravel::test(app = orm_node_app)]
        async fn http_relay_node_resolves_orm_model_from_sqlite(app: Application) {
            let db = app.resolve::<DatabaseManager>().await;
            let conn = db.default_connection().expect("sqlite connection");
            conn.schema()
                .create("relay_users", |t| {
                    t.id();
                    t.string("email");
                })
                .await
                .expect("create relay_users");
            let created = app
                .graphql(
                    r#"mutation { createRelayUser(input: { email: "grace@hopper.org" }) { id email } }"#,
                )
                .await;
            let encoded = created.assert_graphql_ok().graphql_data()["createRelayUser"]["id"]
                .as_str()
                .expect("encoded global id")
                .to_owned();
            assert_eq!(
                Base64GlobalId::new().decode(&encoded).unwrap().0,
                "RelayUser"
            );

            let resp = app
                .graphql_with_variables(
                    r#"query($id: ID!) {
                        node(id: $id) {
                            __typename
                            id
                            ... on RelayUser {
                                email
                            }
                        }
                    }"#,
                    json!({ "id": encoded }),
                )
                .await;
            resp.assert_graphql_ok();
            assert_eq!(
                resp.graphql_data()["node"],
                json!({
                    "__typename": "RelayUser",
                    "id": encoded,
                    "email": "grace@hopper.org"
                })
            );
        }
    }
}

#[cfg(feature = "search")]
mod end_to_end_search {
    use laravel::Application;
    use laravel::db::DatabaseManager;
    use laravel::model::model;
    use meridias_beacon::provider::MeridiasBeaconServiceProvider;
    use meridias_beacon::search::{InMemorySearchEngine, SearchFilter};
    use meridias_beacon::testing::{GraphQLTestResponseExt, MakesGraphQLRequests};
    use serde_json::{Value as JsonValue, json};

    #[meridias_beacon::model]
    #[model(table = "search_articles")]
    pub struct SearchArticle {
        pub id: i64,
        pub title: String,
        pub category: String,
    }

    fn search_app() -> Application {
        let engine = InMemorySearchEngine::new();
        engine.index_documents(
            "articles_idx",
            vec![
                json!({ "id": "1", "title": "Rust GraphQL Guide", "body": "Apollo", "category": "rust" }),
                json!({ "id": "2", "title": "Rust Async Patterns", "body": "Tokio", "category": "rust" }),
                json!({ "id": "3", "title": "Rust CSS Tricks", "body": "Style", "category": "css" }),
            ],
        );

        let sdl = r#"
            input CreateSearchArticleInput {
                title: String!
                category: String!
            }

            type EngineArticle {
                id: ID!
                title: String!
                category: String!
            }

            type SearchArticle @model(class: "SearchArticle") {
                id: ID!
                title: String!
                category: String!
            }

            type Query {
                searchEnginePaginated(
                    q: String! @search(within: "articles_idx")
                    category: String @scoutBuilder(method: "filterCategory")
                ): [EngineArticle!]! @paginate(type: PAGINATOR, defaultCount: 2)

                searchEngineConnection(
                    q: String! @search(within: "articles_idx")
                ): [EngineArticle!]! @paginate(type: CONNECTION, defaultCount: 2)

                searchDbPosts(
                    q: String! @search
                    category: String @scoutBuilder(method: "filterCategory")
                ): [SearchArticle!]! @all(model: "SearchArticle")
            }

            type Mutation {
                createSearchArticle(input: CreateSearchArticleInput! @spread): SearchArticle!
                    @create(model: "SearchArticle")
            }
        "#;

        Application::configure()
            .for_testing(env!("CARGO_MANIFEST_DIR"))
            .with_envs([
                ("DB_CONNECTION", "sqlite"),
                ("DATABASE_URL", "sqlite::memory:"),
            ])
            .with_providers(move |providers| {
                providers.add(
                    MeridiasBeaconServiceProvider::new()
                        .schema_sdl(sdl)
                        .register_model::<SearchArticle>()
                        .register_search_engine("articles_idx", engine.clone())
                        .register_scout_builder_fn("filterCategory", |query, val, _ctx| {
                            if let Some(cat) = val.and_then(JsonValue::as_str) {
                                query.add_filter(SearchFilter::eq("category", cat));
                            }
                            Ok(())
                        }),
                );
            })
            .create()
    }

    #[laravel::test(app = search_app)]
    async fn http_search_with_scout_builder_and_paginate_and_orm_all(app: Application) {
        let db = app.resolve::<DatabaseManager>().await;
        let conn = db.default_connection().expect("sqlite connection");
        conn.schema()
            .create("search_articles", |t| {
                t.id();
                t.string("title");
                t.string("category");
            })
            .await
            .expect("create search_articles");

        for (title, cat) in [
            ("Laravel Rust Search", "rust"),
            ("Laravel PHP Search", "php"),
            ("Advanced Rust Macros", "rust"),
        ] {
            app.graphql(format!(
                r#"mutation {{ createSearchArticle(input: {{ title: "{title}", category: "{cat}" }}) {{ id }} }}"#
            ))
            .await
            .assert_graphql_ok();
        }

        // 1. `@search` + `@scoutBuilder` + `@paginate(type: PAGINATOR)`
        let pag_resp = app
            .graphql(
                r#"query {
                    searchEnginePaginated(q: "Rust", category: "rust", first: 1, page: 1) {
                        paginatorInfo {
                            count
                            total
                            currentPage
                            hasMorePages
                        }
                        data {
                            id
                            title
                            category
                        }
                    }
                }"#,
            )
            .await;
        pag_resp.assert_graphql_ok();
        assert_eq!(
            pag_resp.graphql_data()["searchEnginePaginated"]["paginatorInfo"],
            json!({
                "count": 1,
                "total": 2,
                "currentPage": 1,
                "hasMorePages": true
            })
        );
        assert_eq!(
            pag_resp.graphql_data()["searchEnginePaginated"]["data"][0]["title"],
            json!("Rust GraphQL Guide")
        );

        // 2. `@search` + `@paginate(type: CONNECTION)`
        let conn_resp = app
            .graphql(
                r#"query {
                    searchEngineConnection(q: "Rust", first: 2) {
                        edges {
                            cursor
                            node {
                                id
                                title
                            }
                        }
                        pageInfo {
                            hasNextPage
                        }
                    }
                }"#,
            )
            .await;
        conn_resp.assert_graphql_ok();
        assert_eq!(
            conn_resp.graphql_data()["searchEngineConnection"]["edges"]
                .as_array()
                .map(Vec::len),
            Some(2)
        );
        assert_eq!(
            conn_resp.graphql_data()["searchEngineConnection"]["pageInfo"]["hasNextPage"],
            json!(true)
        );

        // 3. `@search` + `@scoutBuilder` + `@all` backed by real SQLite `ModelRegistry`
        let orm_resp = app
            .graphql(
                r#"query {
                    searchDbPosts(q: "Search", category: "rust") {
                        id
                        title
                        category
                    }
                }"#,
            )
            .await;
        orm_resp.assert_graphql_ok();
        assert_eq!(
            orm_resp.graphql_data()["searchDbPosts"],
            json!([
                {
                    "id": "1",
                    "title": "Laravel Rust Search",
                    "category": "rust"
                }
            ])
        );
    }
}

#[cfg(feature = "feature-flags")]
mod end_to_end_feature_flags {
    use laravel::Application;
    use meridias_beacon::provider::MeridiasBeaconServiceProvider;
    use meridias_beacon::testing::{GraphQLTestResponseExt, MakesGraphQLRequests};
    use serde_json::{Value as JsonValue, json};

    fn feature_flags_app() -> Application {
        let sdl = r#"
            type VipPanel @feature(name: "vip_tools") {
                banner: String!
            }

            type Query {
                publicPing: String!
                betaSearch: String! @feature(name: "beta_search")
                legacyNote: String! @feature(name: "legacy_mode", enabled: false)
                vipPanel: VipPanel!
                filteredPing(secretMode: Boolean @feature(name: "vip_tools")): String!
            }
        "#;

        Application::configure()
            .for_testing(env!("CARGO_MANIFEST_DIR"))
            .with_providers(move |providers| {
                providers.add(
                    MeridiasBeaconServiceProvider::new()
                        .schema_sdl(sdl)
                        .register_feature_flag("beta_search", false)
                        .register_feature_flag("legacy_mode", false)
                        .register_feature_flag_fn("vip_tools", |ctx| async move {
                            let is_vip = ctx
                                .request_headers()
                                .and_then(|h| h.get("x-vip"))
                                .and_then(|v| v.to_str().ok())
                                == Some("1");
                            Ok(is_vip)
                        })
                        .register_resolver("Query.publicPing", |_| async { Ok(json!("pong")) })
                        .register_resolver("Query.betaSearch", |_| async { Ok(json!("beta")) })
                        .register_resolver("Query.legacyNote", |_| async { Ok(json!("modern")) })
                        .register_resolver("Query.vipPanel", |_| async {
                            Ok(json!({ "banner": "VIP Only" }))
                        })
                        .register_resolver("Query.filteredPing", |args| async move {
                            let flag = args.get("secretMode").and_then(JsonValue::as_bool);
                            Ok(json!(format!("mode={flag:?}")))
                        }),
                );
            })
            .create()
    }

    #[laravel::test(app = feature_flags_app)]
    async fn http_feature_flags_gate_introspection_and_execution(app: Application) {
        let intro_query = r#"
            query {
                __schema {
                    types {
                        name
                    }
                }
                q: __type(name: "Query") {
                    fields {
                        name
                        args {
                            name
                        }
                    }
                }
            }
        "#;

        // 1. Guest introspection: hides betaSearch, vipPanel (and VipPanel type), and secretMode arg; keeps legacyNote (`enabled: false`)
        let guest_intro = app.graphql(intro_query).await;
        guest_intro.assert_graphql_ok();
        let guest_data = guest_intro.graphql_data();
        let type_names: Vec<&str> = guest_data["__schema"]["types"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|t| t["name"].as_str())
            .collect();
        assert!(!type_names.contains(&"VipPanel"), "VipPanel should be hidden");

        let query_fields = guest_data["q"]["fields"].as_array().unwrap();
        let field_names: Vec<&str> = query_fields
            .iter()
            .filter_map(|f| f["name"].as_str())
            .collect();
        assert!(field_names.contains(&"publicPing"));
        assert!(field_names.contains(&"legacyNote"));
        assert!(!field_names.contains(&"betaSearch"));
        assert!(!field_names.contains(&"vipPanel"));

        let filtered_ping = query_fields
            .iter()
            .find(|f| f["name"] == "filteredPing")
            .unwrap();
        assert!(filtered_ping["args"].as_array().unwrap().is_empty());

        // 2. VIP introspection (`x-vip: 1`): exposes VipPanel, vipPanel, and secretMode arg
        let vip_intro = app.graphql(intro_query).header("x-vip", "1").await;
        vip_intro.assert_graphql_ok();
        let vip_data = vip_intro.graphql_data();
        let vip_types: Vec<&str> = vip_data["__schema"]["types"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|t| t["name"].as_str())
            .collect();
        assert!(vip_types.contains(&"VipPanel"));
        let vip_fp = vip_data["q"]["fields"]
            .as_array()
            .unwrap()
            .iter()
            .find(|f| f["name"] == "filteredPing")
            .unwrap();
        assert_eq!(vip_fp["args"][0]["name"], json!("secretMode"));

        // 3. Runtime execution gating
        let disabled_field = app.graphql("query { betaSearch }").await;
        disabled_field.assert_graphql_error("beta_search");

        let disabled_type = app.graphql("query { vipPanel { banner } }").await;
        disabled_type.assert_graphql_error("vip_tools");

        let disabled_arg = app
            .graphql("query { filteredPing(secretMode: true) }")
            .await;
        disabled_arg.assert_graphql_error("vip_tools");

        let enabled_inverted = app.graphql("query { legacyNote }").await;
        enabled_inverted.assert_graphql_ok();
        enabled_inverted.assert_graphql_data(json!({ "legacyNote": "modern" }));

        let enabled_vip = app
            .graphql("query { vipPanel { banner } filteredPing(secretMode: true) }")
            .header("x-vip", "1")
            .await;
        enabled_vip.assert_graphql_ok();
        assert_eq!(
            enabled_vip.graphql_data(),
            json!({
                "vipPanel": { "banner": "VIP Only" },
                "filteredPing": "mode=Some(true)"
            })
        );
    }
}

#[cfg(feature = "tracing")]
mod end_to_end_tracing {
    use laravel::Application;
    use meridias_beacon::config::TracingConfig;
    use meridias_beacon::provider::MeridiasBeaconServiceProvider;
    use meridias_beacon::testing::{GraphQLTestResponseExt, MakesGraphQLRequests};
    use meridias_beacon::tracing::{FEDERATED_TRACING_HEADER, FEDERATED_TRACING_HEADER_VALUE, decode_ftv1_trace};
    use serde_json::json;

    fn apollo_tracing_app() -> Application {
        let sdl = r#"
            type NodeItem {
                label: String!
            }

            type Query {
                ping: String!
                nested: NodeItem!
            }
        "#;

        Application::configure()
            .for_testing(env!("CARGO_MANIFEST_DIR"))
            .with_providers(move |providers| {
                providers.add(
                    MeridiasBeaconServiceProvider::new()
                        .schema_sdl(sdl)
                        .tracing(TracingConfig {
                            driver: "apollo".to_owned(),
                            enabled: true,
                            ..Default::default()
                        })
                        .register_resolver("Query.ping", |_| async { Ok(json!("pong")) })
                        .register_resolver("Query.nested", |_| async {
                            Ok(json!({ "label": "leaf" }))
                        }),
                );
            })
            .create()
    }

    fn selective_tracing_app() -> Application {
        let sdl = r#"
            type Query {
                fast: String!
                tracked: String! @tracing
            }
        "#;

        Application::configure()
            .for_testing(env!("CARGO_MANIFEST_DIR"))
            .with_providers(move |providers| {
                providers.add(
                    MeridiasBeaconServiceProvider::new()
                        .schema_sdl(sdl)
                        .tracing(TracingConfig {
                            driver: "apollo".to_owned(),
                            enabled: false,
                            ..Default::default()
                        })
                        .register_resolver("Query.fast", |_| async { Ok(json!("fast")) })
                        .register_resolver("Query.tracked", |_| async { Ok(json!("tracked")) }),
                );
            })
            .create()
    }

    #[laravel::test(app = apollo_tracing_app)]
    async fn http_apollo_tracing_and_ftv1_header_emit_expected_extensions(app: Application) {
        // 1. Standard query emits `extensions.tracing`
        let apollo_resp = app.graphql("query PingOp { ping nested { label } }").await;
        apollo_resp.assert_graphql_ok();
        let body = apollo_resp.json();
        let tracing_ext = &body["extensions"]["tracing"];
        assert_eq!(tracing_ext["version"], json!(1));
        assert!(tracing_ext["startTime"].is_string());
        assert!(tracing_ext["endTime"].is_string());
        assert!(tracing_ext["duration"].is_u64());
        assert!(tracing_ext["parsing"]["duration"].is_u64());
        assert!(tracing_ext["validation"]["duration"].is_u64());
        let resolvers = tracing_ext["execution"]["resolvers"]
            .as_array()
            .expect("resolvers array");
        assert!(resolvers.len() >= 3, "expected 3 resolver entries: {resolvers:?}");

        // 2. Request with `apollo-federation-include-trace: ftv1` ALSO emits decoded `extensions.ftv1`
        let ftv1_resp = app
            .graphql("query { ping nested { label } }")
            .header(FEDERATED_TRACING_HEADER, FEDERATED_TRACING_HEADER_VALUE)
            .await;
        ftv1_resp.assert_graphql_ok();
        let ftv1_json = ftv1_resp.json();
        assert!(ftv1_json["extensions"]["tracing"].is_object());
        let ftv1_b64 = ftv1_json["extensions"]["ftv1"]
            .as_str()
            .expect("extensions.ftv1 base64 string");
        let decoded = decode_ftv1_trace(ftv1_b64).expect("valid ftv1 protobuf trace");
        assert!(decoded.start_time.0 > 0);
        assert!(decoded.end_time.0 >= decoded.start_time.0);
        assert!(
            decoded
                .root
                .children
                .iter()
                .any(|c| c.response_name.as_deref() == Some("ping")),
            "expected `ping` node in ftv1 trace: {:?}",
            decoded.root
        );
    }

    #[laravel::test(app = selective_tracing_app)]
    async fn http_selective_tracing_directive_and_on_demand_ftv1_header(app: Application) {
        // 1. Unannotated field with `enabled: false` emits NO tracing extension
        let quiet = app.graphql("query { fast }").await;
        quiet.assert_graphql_ok();
        assert!(quiet.json().get("extensions").is_none());

        // 2. `@tracing` annotated field emits `extensions.tracing`
        let tracked = app.graphql("query { tracked }").await;
        tracked.assert_graphql_ok();
        let tracked_json = tracked.json();
        assert_eq!(tracked_json["extensions"]["tracing"]["version"], json!(1));
        assert_eq!(
            tracked_json["extensions"]["tracing"]["execution"]["resolvers"][0]["fieldName"],
            json!("tracked")
        );

        // 3. `apollo-federation-include-trace: ftv1` still emits `ftv1` even when `enabled: false`
        let ftv1_only = app
            .graphql("query { fast }")
            .header(FEDERATED_TRACING_HEADER, FEDERATED_TRACING_HEADER_VALUE)
            .await;
        ftv1_only.assert_graphql_ok();
        let ftv1_only_json = ftv1_only.json();
        let ftv1_b64 = ftv1_only_json["extensions"]["ftv1"]
            .as_str()
            .expect("ftv1 emitted on demand");
        let decoded = decode_ftv1_trace(ftv1_b64).expect("valid ftv1 protobuf");
        assert!(
            decoded
                .root
                .children
                .iter()
                .any(|c| c.response_name.as_deref() == Some("fast")),
            "expected `fast` child in ftv1: {:?}",
            decoded.root
        );
    }
}
