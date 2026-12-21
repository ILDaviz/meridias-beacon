//! Fase 11 ecosystem tests: GlobalId, Search (Scout), Feature Flags, Tracing & OpenTelemetry.

use meridias_beacon::ast::DocumentAST;

#[test]
fn default_schema_declares_all_phase11_directives_and_types() {
    let doc = DocumentAST::from_sdl(
        r#"
        extend schema @link(url: "https://specs.apollo.dev/federation/v2.3", import: ["@key", "@shareable"])
                      @composeDirective(name: "@custom")

        type Query {
            article(id: ID! @globalId(decode: "ID")): Article
            articles(
                q: String! @search(within: "articles_idx")
                published: Boolean @scoutBuilder(method: "onlyPublished")
            ): [Article!]! @feature(name: "search_v2") @tracing
        }

        type Article @node @key(fields: "id") @shareable @tag(name: "public") {
            id: ID! @globalId
            title: String! @override(from: "legacy", label: "percent(50)")
            legacyScore: Int @external
            summary: String @requires(fields: "legacyScore") @inaccessible
            author: Author @provides(fields: "name")
        }

        type Author @extends @interfaceObject {
            id: ID!
            name: String! @external
        }
        "#,
    )
    .expect("schema using all 18 Fase 11 directives must parse");

    let validated = doc
        .validate()
        .expect("schema using all 18 Fase 11 directives must validate");

    let expected_directives = [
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
    ];
    for name in expected_directives {
        assert!(
            validated.directive_definitions.contains_key(name),
            "default-schema.graphql missing Fase 11 directive @{name}"
        );
    }
    assert!(validated.types.contains_key("link__Import"));
    assert!(validated.types.contains_key("link__Purpose"));
}

#[cfg(feature = "global-id")]
mod global_id_tests {
    use std::collections::BTreeMap;
    use std::sync::Arc;

    use serde_json::{Value as JsonValue, json};

    use meridias_beacon::ast::{ASTHelper, DocumentAST, TypeManipulator};
    use meridias_beacon::execution::{GraphQLContext, ResolvedValue, UserGraphQLContext};
    use meridias_beacon::global_id::{
        Base64GlobalId, GlobalId, GlobalIdDecodeMode, GlobalIdDirective, NodeDirective,
        NodeManipulator, NodeRegistry,
    };
    use meridias_beacon::provider::MeridiasBeaconServiceProvider;

    #[test]
    fn base64_global_id_roundtrip_and_errors() {
        let codec = Base64GlobalId::new();
        let encoded = codec.encode("User", "42");
        assert_eq!(encoded, "VXNlcjo0Mg==");
        assert_eq!(codec.decode(&encoded).unwrap(), ("User".to_owned(), "42".to_owned()));
        assert_eq!(codec.decode_type(&encoded).unwrap(), "User");
        assert_eq!(codec.decode_id(&encoded).unwrap(), "42");
        assert_eq!(codec.decode_for_type(&encoded, "User").unwrap(), "42");
        assert!(codec.decode_for_type(&encoded, "Post").is_err());

        // Malformed inputs
        assert!(codec.decode("").is_err());
        assert!(codec.decode("!!!not-base64!!!").is_err());
        // base64("NoColon")
        assert!(codec.decode("Tm9Db2xvbg==").is_err());
        // base64(":42")
        assert!(codec.decode("OjQy").is_err());
        // base64("User:")
        assert!(codec.decode("VXNlcjo=").is_err());
    }

    #[test]
    fn global_id_directive_encodes_fields_and_decodes_args() {
        let codec = Base64GlobalId::new();
        let dir = GlobalIdDirective::default();

        let encoded = dir.encode_field_value(&codec, "Post", &json!(99)).unwrap();
        assert_eq!(encoded, json!(codec.encode("Post", "99")));

        let encoded_list = dir
            .encode_field_value(&codec, "Post", &json!(["1", "2"]))
            .unwrap();
        assert_eq!(
            encoded_list,
            json!([codec.encode("Post", "1"), codec.encode("Post", "2")])
        );

        let id_mode = GlobalIdDirective {
            decode: GlobalIdDecodeMode::Id,
        };
        assert_eq!(id_mode.decode_arg_value(&codec, &encoded).unwrap(), json!("99"));

        let type_mode = GlobalIdDirective {
            decode: GlobalIdDecodeMode::Type,
        };
        assert_eq!(
            type_mode.decode_arg_value(&codec, &encoded).unwrap(),
            json!("Post")
        );

        let array_mode = GlobalIdDirective {
            decode: GlobalIdDecodeMode::Array,
        };
        assert_eq!(
            array_mode.decode_arg_value(&codec, &encoded).unwrap(),
            json!(["Post", "99"])
        );
    }

    #[test]
    fn node_manipulator_adds_node_interface_and_query_field_idempotently() {
        let mut plain = DocumentAST::from_sdl("type Query { ping: String! }").unwrap();
        assert!(!NodeManipulator::new().manipulate_document(&mut plain).unwrap());
        assert!(!plain.schema().types.contains_key("Node"));

        let mut doc = DocumentAST::from_sdl(
            r#"
            type Query {
                ping: String!
            }
            type User @node {
                id: ID!
                name: String!
            }
            type Article @node(resolver: "ArticleNodeResolver") {
                id: ID!
                title: String!
            }
            "#,
        )
        .unwrap();

        assert!(NodeManipulator::new().manipulate_document(&mut doc).unwrap());
        // Idempotent second pass
        NodeManipulator::new().manipulate_type(&mut doc, "User").unwrap();

        let schema = doc.validate().expect("manipulated Relay schema must validate");
        assert!(schema.types.contains_key("Node"));

        let user = schema.get_object("User").unwrap();
        assert!(user.implements_interfaces.iter().any(|i| i.as_str() == "Node"));
        let article = schema.get_object("Article").unwrap();
        assert!(article.implements_interfaces.iter().any(|i| i.as_str() == "Node"));

        let query = schema.get_object("Query").unwrap();
        assert!(query.fields.contains_key("node"));

        // Verify @node(resolver: "...") parses cleanly
        let node_dir = ASTHelper::find_schema_directive(&article.directives, "node").unwrap();
        let parsed = NodeDirective::from_directive(node_dir);
        assert_eq!(parsed.resolver.as_deref(), Some("ArticleNodeResolver"));
    }

    #[test]
    fn node_manipulator_rejects_node_without_id_field() {
        let mut doc = DocumentAST::from_sdl(
            r#"
            type Query { ping: String! }
            type Broken @node { title: String! }
            "#,
        )
        .unwrap();
        assert!(NodeManipulator::new().manipulate_document(&mut doc).is_err());
    }

    #[tokio::test]
    async fn node_registry_and_provider_resolve_custom_nodes() {
        let provider = MeridiasBeaconServiceProvider::new()
            .with_global_id(Base64GlobalId::new())
            .register_node_resolver("User", |id, _ctx| async move {
                let mut map = BTreeMap::new();
                map.insert("id".to_owned(), ResolvedValue::Scalar(JsonValue::String(id)));
                map.insert("name".to_owned(), ResolvedValue::Scalar(json!("Ada")));
                Ok(Some(ResolvedValue::Map(map)))
            })
            .register_node_resolver("CustomArticleResolver", |id, _ctx| async move {
                let mut map = BTreeMap::new();
                map.insert("id".to_owned(), ResolvedValue::Scalar(JsonValue::String(id)));
                map.insert("title".to_owned(), ResolvedValue::Scalar(json!("Hello Relay")));
                Ok(Some(ResolvedValue::Map(map)))
            });

        let registry = provider.build_registry();
        let doc = DocumentAST::from_sdl(
            r#"
            type Query { ping: String! }
            type User @node { id: ID! name: String! }
            type Article @node(resolver: "CustomArticleResolver") { id: ID! title: String! }
            "#,
        )
        .unwrap();
        let ctx: Arc<dyn GraphQLContext> = Arc::new(UserGraphQLContext::new());

        let user_gid = registry.global_id.encode("User", "7");
        let resolved_user = registry
            .node_registry
            .resolve_global_id(
                registry.global_id.as_ref(),
                &user_gid,
                Arc::clone(&ctx),
                Some(doc.schema()),
            )
            .await
            .unwrap()
            .expect("User node must resolve");
        let ResolvedValue::Map(user_map) = resolved_user else {
            panic!("expected ResolvedValue::Map");
        };
        assert_eq!(
            user_map.get("__typename").unwrap().into_scalar_json(),
            json!("User")
        );
        assert_eq!(user_map.get("id").unwrap().into_scalar_json(), json!("7"));

        let article_gid = registry.global_id.encode("Article", "11");
        let resolved_article = registry
            .node_registry
            .resolve_global_id(
                registry.global_id.as_ref(),
                &article_gid,
                ctx,
                Some(doc.schema()),
            )
            .await
            .unwrap()
            .expect("Article node must resolve via custom resolver");
        let ResolvedValue::Map(article_map) = resolved_article else {
            panic!("expected ResolvedValue::Map");
        };
        assert_eq!(
            article_map.get("__typename").unwrap().into_scalar_json(),
            json!("Article")
        );
        assert_eq!(
            article_map.get("title").unwrap().into_scalar_json(),
            json!("Hello Relay")
        );

        let empty = NodeRegistry::new();
        assert!(!empty.has_resolver("Missing"));
    }
}

#[cfg(feature = "search")]
mod search_tests {
    use serde_json::json;

    use meridias_beacon::execution::{ResolvedValue, UserGraphQLContext};
    use meridias_beacon::pagination::{PaginationArgs, PaginationType};
    use meridias_beacon::provider::MeridiasBeaconServiceProvider;
    use meridias_beacon::search::{
        InMemorySearchEngine, SearchFilter, SearchQuery, SearchSort,
    };

    #[tokio::test]
    async fn search_registry_filters_sorts_enhances_and_paginates() {
        let engine = InMemorySearchEngine::new();
        engine.index_documents(
            "articles_idx",
            [
                json!({ "id": 1, "title": "Rust GraphQL Guide", "published": true, "score": 90 }),
                json!({ "id": 2, "title": "Draft Rust Notes", "published": false, "score": 100 }),
                json!({ "id": 3, "title": "Rust Performance Tips", "published": true, "score": 95 }),
                json!({ "id": 4, "title": "Cooking Recipes", "published": true, "score": 80 }),
            ],
        );

        let provider = MeridiasBeaconServiceProvider::new()
            .register_search_engine("articles_idx", engine)
            .register_scout_builder_fn("onlyPublished", |query, arg, _ctx| {
                if arg == Some(&json!(true)) {
                    query.add_filter(SearchFilter::eq("published", true));
                }
                Ok(())
            });
        let registry = provider.build_registry();
        let ctx = UserGraphQLContext::new();

        let mut query = SearchQuery::new("Article", "rust").within("articles_idx");
        query.add_sort(SearchSort::desc("score"));
        registry
            .search_registry
            .apply_scout_builder("onlyPublished", &mut query, Some(&json!(true)), &ctx)
            .unwrap();

        let hits = registry.search_registry.search(&query, None).await.unwrap();
        assert_eq!(hits.total, 2);
        assert_eq!(hits.items[0]["id"], json!(3));
        assert_eq!(hits.items[1]["id"], json!(1));

        // Paginator mode
        let paginator_args = PaginationArgs {
            pagination_type: PaginationType::Paginator,
            first: Some(1),
            page: 1,
            after: None,
            last: None,
            before: None,
            default_count: None,
            max_count: None,
            needs_total: true,
            cursor_mode: Default::default(),
            allow_unlimited: false,
        };
        let paginator_val = registry
            .search_registry
            .search_paginated(&query, &paginator_args, None)
            .await
            .unwrap();
        let ResolvedValue::Map(page_map) = paginator_val else {
            panic!("expected paginator map");
        };
        assert!(page_map.contains_key("paginatorInfo"));
        assert!(page_map.contains_key("data"));

        // Simple paginator mode
        let simple_args = PaginationArgs {
            pagination_type: PaginationType::Simple,
            first: Some(1),
            page: 1,
            after: None,
            last: None,
            before: None,
            default_count: None,
            max_count: None,
            needs_total: false,
            cursor_mode: Default::default(),
            allow_unlimited: false,
        };
        let simple_val = registry
            .search_registry
            .search_paginated(&query, &simple_args, None)
            .await
            .unwrap();
        let ResolvedValue::Map(simple_map) = simple_val else {
            panic!("expected simple paginator map");
        };
        assert!(simple_map.contains_key("paginatorInfo"));

        // Relay Connection mode
        let conn_args = PaginationArgs {
            pagination_type: PaginationType::Connection,
            first: Some(1),
            page: 1,
            after: None,
            last: None,
            before: None,
            default_count: None,
            max_count: None,
            needs_total: true,
            cursor_mode: Default::default(),
            allow_unlimited: false,
        };
        let conn_val = registry
            .search_registry
            .search_paginated(&query, &conn_args, None)
            .await
            .unwrap();
        let ResolvedValue::Map(conn_map) = conn_val else {
            panic!("expected connection map");
        };
        assert!(conn_map.contains_key("pageInfo"));
        assert!(conn_map.contains_key("edges"));
    }
}

#[cfg(feature = "feature-flags")]
mod feature_flag_tests {
    use std::sync::Arc;

    use meridias_beacon::ast::DocumentAST;
    use meridias_beacon::execution::{GraphQLContext, UserGraphQLContext};
    use meridias_beacon::feature_flags::{FeatureDirective, FeatureFlagRegistry};
    use meridias_beacon::provider::MeridiasBeaconServiceProvider;

    #[laravel::feature::flag(name = "pennant_global_beta")]
    fn pennant_global_beta() -> bool {
        true
    }

    #[tokio::test]
    async fn feature_flags_static_dynamic_and_schema_visibility() {
        let provider = MeridiasBeaconServiceProvider::new()
            .register_feature_flag("billing_v2", true)
            .register_feature_flag("legacy_checkout", false)
            .register_feature_flag_fn("staff_only", |ctx| async move {
                Ok(ctx.user_id() == Some("admin"))
            });
        let registry = provider.build_registry();

        let doc = DocumentAST::from_sdl(
            r#"
            type Query {
                billing: String! @feature(name: "billing_v2")
                legacy: String! @feature(name: "legacy_checkout", enabled: false)
                adminPanel(debug: Boolean @feature(name: "staff_only")): String! @feature(name: "staff_only")
            }

            type BetaWidget @feature(name: "unreleased_widget") {
                id: ID!
            }
            "#,
        )
        .unwrap();

        let guest_ctx: Arc<dyn GraphQLContext> = Arc::new(UserGraphQLContext::new());
        let guest_vis = registry
            .feature_flags
            .compute_visibility(doc.schema(), Arc::clone(&guest_ctx))
            .await
            .unwrap();
        assert!(guest_vis.is_field_visible("Query", "billing"));
        assert!(guest_vis.is_field_visible("Query", "legacy"));
        assert!(!guest_vis.is_field_visible("Query", "adminPanel"));
        assert!(!guest_vis.is_type_visible("BetaWidget"));

        let admin_ctx: Arc<dyn GraphQLContext> =
            Arc::new(UserGraphQLContext::new().with_user_id("admin"));
        let admin_vis = registry
            .feature_flags
            .compute_visibility(doc.schema(), Arc::clone(&admin_ctx))
            .await
            .unwrap();
        assert!(admin_vis.is_field_visible("Query", "adminPanel"));
        assert!(admin_vis.is_argument_visible("Query", "adminPanel", "debug"));

        let dir = FeatureDirective {
            name: "billing_v2".to_owned(),
            enabled: true,
        };
        assert!(
            registry
                .feature_flags
                .is_allowed(&dir, guest_ctx)
                .await
                .unwrap()
        );
    }

    fn feature_flags_app() -> laravel::Application {
        laravel::Application::configure()
            .with_config(|cfg, _env| {
                cfg.features.store = laravel::config::features::Store::Memory;
            })
            .create()
    }

    #[laravel::test(app = feature_flags_app)]
    async fn feature_flags_bridge_to_laravel_feature(_app: laravel::Application) {
        let registry = FeatureFlagRegistry::new();
        assert!(registry.has("pennant_global_beta"));
        let ctx: Arc<dyn GraphQLContext> = Arc::new(UserGraphQLContext::new());
        let active = registry
            .is_active("pennant_global_beta", ctx)
            .await
            .unwrap();
        assert!(active);
    }
}

#[cfg(feature = "tracing")]
mod tracing_tests {
    use http::{HeaderMap, HeaderValue};
    use serde_json::json;

    use meridias_beacon::config::TracingConfig;
    use meridias_beacon::tracing::{
        ApolloTracing, FEDERATED_TRACING_HEADER, FEDERATED_TRACING_HEADER_VALUE, FederatedTracing,
        TraceCollector, TracingDriver, TracingUtilities, build_span_attributes, decode_ftv1_trace,
        field_span, operation_span, record_span_error, tracing_driver_from_config,
    };

    #[test]
    fn apollo_and_federated_tracing_roundtrip() {
        let collector = TraceCollector::start();
        collector.record_parsing(100, 250);
        collector.record_validation(400, 150);

        {
            let guard = collector.start_resolver(vec![json!("users")], "Query", "users", "[User!]!");
            guard.finish();
        }
        {
            let guard = collector.start_resolver(
                vec![json!("users"), json!(0), json!("displayName")],
                "User",
                "name",
                "String!",
            );
            guard.finish_with_error("resolver warning");
        }

        let snapshot = collector.finish();
        let start_str = TracingUtilities::format_rfc3339_utc(snapshot.start_time);
        assert!(start_str.ends_with('Z'));
        assert!(start_str.contains('T'));

        // ApolloTracing v1
        let apollo = ApolloTracing::new();
        assert_eq!(apollo.extension_key(), "tracing");
        assert!(apollo.should_attach(None));
        let apollo_ext = apollo.format_extension(&snapshot).unwrap();
        assert_eq!(apollo_ext["version"], json!(1));
        assert_eq!(apollo_ext["parsing"]["startOffset"], json!(100));
        assert_eq!(apollo_ext["validation"]["duration"], json!(150));
        assert_eq!(apollo_ext["execution"]["resolvers"].as_array().unwrap().len(), 2);

        // FederatedTracing (ftv1 protobuf wire format)
        let fed = FederatedTracing::new();
        assert_eq!(fed.extension_key(), "ftv1");
        assert!(!fed.should_attach(None));
        let mut headers = HeaderMap::new();
        headers.insert(
            FEDERATED_TRACING_HEADER,
            HeaderValue::from_static(FEDERATED_TRACING_HEADER_VALUE),
        );
        assert!(fed.should_attach(Some(&headers)));

        let ftv1_ext = fed.format_extension(&snapshot).unwrap();
        let ftv1_b64 = ftv1_ext.as_str().expect("ftv1 must be base64 string");
        let decoded = decode_ftv1_trace(ftv1_b64).expect("ftv1 protobuf must decode");
        assert_eq!(decoded.duration_ns, snapshot.duration_ns);
        assert_eq!(decoded.root.children.len(), 1);
        let users_node = &decoded.root.children[0];
        assert_eq!(users_node.response_name.as_deref(), Some("users"));
        assert_eq!(users_node.parent_type.as_deref(), Some("Query"));
        assert_eq!(users_node.children.len(), 1);
        let idx_node = &users_node.children[0];
        assert_eq!(idx_node.index, Some(0));
        assert_eq!(idx_node.children.len(), 1);
        let field_node = &idx_node.children[0];
        assert_eq!(field_node.response_name.as_deref(), Some("displayName"));
        assert_eq!(field_node.original_field_name.as_deref(), Some("name"));
        assert_eq!(field_node.errors, vec!["resolver warning".to_owned()]);

        // Config factory
        let apollo_cfg = TracingConfig {
            driver: "apollo".to_owned(),
            enabled: true,
            ..Default::default()
        };
        assert_eq!(tracing_driver_from_config(&apollo_cfg).unwrap().name(), "apollo");
        let fed_cfg = TracingConfig {
            driver: "federated".to_owned(),
            enabled: true,
            ..Default::default()
        };
        assert_eq!(tracing_driver_from_config(&fed_cfg).unwrap().name(), "federated");
        let bad_cfg = TracingConfig {
            driver: "unknown".to_owned(),
            enabled: true,
            ..Default::default()
        };
        assert!(tracing_driver_from_config(&bad_cfg).is_err());

        // Native ::tracing spans & attributes
        let op = operation_span("query", Some("GetUsers"), Some("abc123"));
        let fld = field_span("Query", "users", "[User!]!");
        record_span_error(&fld, "resolver_error", "boom");
        drop((op, fld));

        let attrs = build_span_attributes(&snapshot, "query", Some("GetUsers"));
        assert_eq!(attrs.get("graphql.operation.type").map(String::as_str), Some("query"));
        assert_eq!(attrs.get("graphql.operation.name").map(String::as_str), Some("GetUsers"));
        assert_eq!(attrs.get("otel.status_code").map(String::as_str), Some("ERROR"));
    }
}

#[cfg(feature = "opentelemetry")]
mod opentelemetry_tests {
    use laravel::config::Env;
    use laravel::config::opentelemetry::Sampler;
    use serde_json::json;

    use meridias_beacon::tracing::{
        OpenTelemetryBridge, OpenTelemetryGraphQLConfig, TraceCollector,
    };

    #[test]
    fn opentelemetry_config_and_bridge_emit_spans() {
        let env = Env::from_iter([
            ("OTEL_EXPORTER_OTLP_ENDPOINT", "http://localhost:4318"),
            ("OTEL_SERVICE_NAME", "lighthouse-graphql"),
            ("OTEL_TRACES_SAMPLER", "parentbased_traceidratio"),
            ("OTEL_TRACES_SAMPLER_ARG", "0.5"),
        ]);
        let cfg = OpenTelemetryGraphQLConfig::from_env(&env);
        assert!(cfg.is_export_enabled());
        assert_eq!(cfg.endpoint(), Some("http://localhost:4318/v1/traces"));
        assert_eq!(cfg.service_name(), Some("lighthouse-graphql"));
        assert_eq!(cfg.sampler(), Sampler::ParentBasedTraceIdRatio(0.5));

        let disabled = OpenTelemetryGraphQLConfig::from_env(&Env::from_iter([
            ("OTEL_EXPORTER_OTLP_ENDPOINT", "http://localhost:4318"),
            ("OTEL_SDK_DISABLED", "true"),
        ]));
        assert!(!disabled.is_export_enabled());

        let collector = TraceCollector::start();
        collector
            .start_resolver(vec![json!("ping")], "Query", "ping", "String!")
            .finish();
        let snapshot = collector.finish();

        let bridge = OpenTelemetryBridge::new(cfg);
        bridge.emit_snapshot(&snapshot, "query", Some("Ping"));
    }
}
