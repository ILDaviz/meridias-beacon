//! Fase 11 unit & integration tests for Apollo Federation v1 & v2 (`federation` feature):
//! - All 12 Federation directives (`@key`, `@external`, `@requires`, `@provides`, `@extends`,
//!   `@shareable`, `@inaccessible`, `@override`, `@tag`, `@link`, `@composeDirective`, `@interfaceObject`)
//! - `ASTManipulator` (idempotent `_Any`, `_Service`, `_Entity`, `_service`, `_entities`, empty/missing `Query`)
//! - `FederationHelper` (v1 vs v2 detection, `FieldSet` parsing including nested selections, entity keys)
//! - `FederationPrinter` (`_service { sdl }` preserving `@link` & Federation directives, stripping internal directives & boilerplate)
//! - `FederationSchemaValidator` (`@key`, `@requires`, `@provides`, `@override`, `@external`, `@extends`, `@inaccessible`, `@interfaceObject`)
//! - `EntityResolverProvider` & `BatchedEntityResolver` (single & batched resolvers, exact order preservation, ORM fallback).

#[cfg(not(feature = "federation"))]
#[test]
fn phase11_federation_compiles_without_federation_feature() {
    let schema_sdl = meridias_beacon::DEFAULT_SCHEMA;
    assert!(schema_sdl.contains("directive @key"));
    assert!(schema_sdl.contains("directive @link"));
}

#[cfg(feature = "federation")]
mod federation_tests {
    use std::collections::BTreeMap;
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };

    use apollo_compiler::schema::ExtendedType;
    use async_trait::async_trait;
    use meridias_beacon::ast::DocumentAST;
    use meridias_beacon::directives::Directive;
    use meridias_beacon::error::{MeridiasBeaconError, Result};
    use meridias_beacon::execution::{GraphQLContext, ResolvedValue, UserGraphQLContext};
    use meridias_beacon::federation::{
        ASTManipulator, AuthenticatedDirective, BatchedEntityResolver, CacheTagDirective,
        ComposeDirective, ContextDirective, CostDirective, EntityResolver, EntityResolverProvider,
        ExtendsDirective, ExternalDirective, FEDERATION_DIRECTIVE_NAMES,
        FEDERATION_V2_DIRECTIVE_NAMES, FederationHelper, FederationPrintOptions,
        FederationPrinter, FederationSchemaValidator, FederationVersion, FieldSet,
        FromContextDirective, InaccessibleDirective, InterfaceObjectDirective, KeyDirective,
        LinkDirective, LinkImport, LinkPurpose, ListSizeDirective, OverrideDirective,
        PolicyDirective, ProvidesDirective, RequiresDirective, RequiresScopesDirective,
        ShareableDirective, TagDirective, all_federation_directives, all_federation_v2_directives,
        is_federation_v2_directive,
    };
    use serde_json::{Map as JsonMap, Value as JsonValue, json};

    #[test]
    fn all_12_federation_directives_have_descriptors_and_parse_arguments() {
        assert_eq!(FEDERATION_DIRECTIVE_NAMES.len(), 12);
        let descriptors = all_federation_directives();
        assert_eq!(descriptors.len(), 12);

        let names: Vec<&str> = descriptors.iter().map(|d| d.name()).collect();
        for expected in [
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
        ] {
            assert!(names.contains(&expected), "missing directive @{expected}");
        }

        // Verify descriptor types implement Directive cleanly.
        assert_eq!(ExternalDirective.name(), "external");
        assert_eq!(ExtendsDirective.name(), "extends");
        assert_eq!(ShareableDirective.name(), "shareable");
        assert_eq!(InaccessibleDirective.name(), "inaccessible");
        assert_eq!(InterfaceObjectDirective.name(), "interfaceObject");
        assert_eq!(LinkDirective::default().name(), "link");

        let doc = DocumentAST::from_sdl(
            r#"
            extend schema
                @link(
                    url: "https://specs.apollo.dev/federation/v2.3",
                    for: EXECUTION,
                    import: ["@key", { name: "@shareable", as: "@myShareable" }]
                )
                @composeDirective(name: "@customTag")

            directive @customTag on FIELD_DEFINITION

            type Product @key(fields: "id") @key(fields: "sku", resolvable: false) @shareable @tag(name: "catalog") {
                id: ID!
                sku: String!
                weight: Int @external
                shippingCost: Int! @requires(fields: "weight")
                vendor: Vendor! @provides(fields: "name")
                legacyTitle: String @override(from: "legacy-products", label: "percent(50)")
                internalNote: String @inaccessible
                customField: String @customTag
            }

            type Vendor @extends @key(fields: "id") {
                id: ID! @external
                name: String! @external
            }

            type Media @interfaceObject @key(fields: "id") {
                id: ID!
            }

            type Query {
                product: Product
            }
            "#,
        )
        .expect("all 12 federation directives should parse with DEFAULT_SCHEMA");

        let schema = doc.validate().expect("federation v2 schema should validate");

        // Verify @link parsing with both string and object import entries.
        let links = FederationHelper::link_directives(&schema);
        assert_eq!(links.len(), 1);
        assert_eq!(links[0].url, "https://specs.apollo.dev/federation/v2.3");
        assert_eq!(links[0].purpose, Some(LinkPurpose::Execution));
        assert_eq!(
            links[0].import,
            vec![
                LinkImport::new("@key"),
                LinkImport::with_alias("@shareable", "@myShareable"),
            ]
        );

        let comp_dir = schema
            .schema_definition
            .directives
            .get("composeDirective")
            .expect("@composeDirective present");
        let comp = ComposeDirective::from_ast(&comp_dir.node).expect("valid @composeDirective");
        assert_eq!(comp.name, "@customTag");

        let ExtendedType::Object(product) = schema.types.get("Product").unwrap() else {
            panic!("Product must be object");
        };
        let keys: Vec<KeyDirective> = product
            .directives
            .get_all("key")
            .map(|d| KeyDirective::from_ast(&d.node).expect("valid @key"))
            .collect();
        assert_eq!(keys.len(), 2);
        assert_eq!(keys[0].fields, "id");
        assert!(keys[0].resolvable);
        assert_eq!(keys[1].fields, "sku");
        assert!(!keys[1].resolvable);

        let tag = TagDirective::from_ast(
            &product
                .directives
                .get("tag")
                .expect("@tag present")
                .node,
        )
        .expect("valid @tag");
        assert_eq!(tag.name, "catalog");

        let req = RequiresDirective::from_ast(
            product.fields["shippingCost"]
                .directives
                .get("requires")
                .expect("@requires present"),
        )
        .expect("valid @requires");
        assert_eq!(req.fields, "weight");

        let prov = ProvidesDirective::from_ast(
            product.fields["vendor"]
                .directives
                .get("provides")
                .expect("@provides present"),
        )
        .expect("valid @provides");
        assert_eq!(prov.fields, "name");

        let ovr = OverrideDirective::from_ast(
            product.fields["legacyTitle"]
                .directives
                .get("override")
                .expect("@override present"),
        )
        .expect("valid @override");
        assert_eq!(ovr.from, "legacy-products");
        assert_eq!(ovr.label.as_deref(), Some("percent(50)"));
    }

    #[test]
    fn ast_manipulator_injects_service_and_entities_idempotently() {
        let mut doc = DocumentAST::from_sdl(
            r#"
            type Product @key(fields: "id") {
                id: ID!
                name: String!
            }

            type Review @extends @key(fields: "id") {
                id: ID! @external
                body: String!
            }

            type StubOnly @key(fields: "code", resolvable: false) {
                code: String!
            }

            type Query {
                products: [Product!]!
            }
            "#,
        )
        .expect("parses");

        assert!(ASTManipulator::is_federated(doc.schema()));

        let manipulator = ASTManipulator::new();
        manipulator.manipulate(&mut doc).expect("first manipulate");
        let after_first = doc.to_sdl();

        // Idempotent second run.
        manipulator.manipulate(&mut doc).expect("second manipulate");
        let after_second = doc.to_sdl();
        assert_eq!(after_first, after_second);

        let valid = doc.validate().expect("manipulated schema validates");
        assert!(valid.types.contains_key("_Any"));
        assert!(valid.types.contains_key("_Service"));

        let ExtendedType::Object(service) = valid.types.get("_Service").unwrap() else {
            panic!("_Service must be Object");
        };
        assert_eq!(service.fields["sdl"].ty.to_string(), "String!");

        let ExtendedType::Union(entity) = valid.types.get("_Entity").unwrap() else {
            panic!("_Entity must be Union");
        };
        let members: Vec<&str> = entity.members.iter().map(|m| m.name.as_str()).collect();
        assert!(members.contains(&"Product"));
        assert!(members.contains(&"Review"));
        assert!(!members.contains(&"StubOnly"));

        let ExtendedType::Object(query) = valid.types.get("Query").unwrap() else {
            panic!("Query must be Object");
        };
        assert_eq!(query.fields["_service"].ty.to_string(), "_Service!");
        assert_eq!(query.fields["_entities"].ty.to_string(), "[_Entity]!");
        assert_eq!(
            query.fields["_entities"].arguments[0].name.as_str(),
            "representations"
        );
        assert_eq!(
            query.fields["_entities"].arguments[0].ty.to_string(),
            "[_Any!]!"
        );
    }

    #[test]
    fn ast_manipulator_handles_missing_and_empty_query_and_zero_entities() {
        // Case A: Subgraph with NO Query type at all and 0 resolvable entities.
        let mut doc = DocumentAST::from_sdl(
            r#"
            type Position @shareable {
                x: Int!
                y: Int!
            }
            "#,
        )
        .expect("parses without Query");

        assert!(ASTManipulator::is_federated(doc.schema()));
        ASTManipulator::new()
            .manipulate(&mut doc)
            .expect("manipulate creates Query");

        let valid = doc.validate().expect("validates");
        assert!(valid.types.contains_key("_Any"));
        assert!(valid.types.contains_key("_Service"));
        assert!(!valid.types.contains_key("_Entity"));

        let ExtendedType::Object(query) = valid.types.get("Query").unwrap() else {
            panic!("Query must be created as Object");
        };
        assert!(query.fields.contains_key("_service"));
        assert!(!query.fields.contains_key("_entities"));

        // Case B: Empty `type Query` + `extend schema @link(...)` + 0 entities.
        let mut empty_q = DocumentAST::from_sdl(
            r#"
            extend schema @link(url: "https://specs.apollo.dev/federation/v2.0", import: ["@shareable"])

            type Query

            type Position @shareable {
                x: Int!
                y: Int!
            }
            "#,
        )
        .expect("parses empty Query");
        ASTManipulator::new()
            .manipulate(&mut empty_q)
            .expect("manipulate handles empty Query");
        let valid_empty = empty_q.validate().expect("validates empty Query");
        let ExtendedType::Object(q_obj) = valid_empty.types.get("Query").unwrap() else {
            panic!("Query must be Object");
        };
        assert!(q_obj.fields.contains_key("_service"));
        assert!(!q_obj.fields.contains_key("_entities"));

        // Case C: Empty `type Query` extended via `extend type Query { ... }` with entity.
        let mut ext_q = DocumentAST::from_sdl(
            r#"
            type Query
            extend type Query {
                ping: String!
            }
            type Item @key(fields: "id") {
                id: ID!
            }
            "#,
        )
        .expect("parses extended Query");
        ASTManipulator::new()
            .manipulate(&mut ext_q)
            .expect("manipulate handles extended Query");
        let valid_ext = ext_q.validate().expect("validates extended Query");
        let ExtendedType::Object(q_ext) = valid_ext.types.get("Query").unwrap() else {
            panic!("Query must be Object");
        };
        assert!(q_ext.fields.contains_key("ping"));
        assert!(q_ext.fields.contains_key("_service"));
        assert!(q_ext.fields.contains_key("_entities"));

        // Case D: Non-federated schema is untouched by manipulate_if_federated.
        let mut non_fed = DocumentAST::from_sdl(
            r#"
            type Query {
                ping: String!
            }
            "#,
        )
        .expect("parses");
        assert!(!ASTManipulator::is_federated(non_fed.schema()));
        let changed = ASTManipulator::new()
            .manipulate_if_federated(&mut non_fed)
            .expect("no error");
        assert!(!changed);
        assert!(!non_fed.schema().types.contains_key("_Service"));
    }

    #[test]
    fn federation_helper_detects_v1_vs_v2_and_parses_nested_field_sets() {
        let v1_doc = DocumentAST::from_sdl(
            r#"
            type User @key(fields: "id") @key(fields: "id org { id }") {
                id: ID!
                org: Org!
            }
            type Org {
                id: ID!
            }
            type Query {
                users: [User!]!
            }
            "#,
        )
        .expect("parses v1");
        let v1_schema = v1_doc.validate().expect("valid v1");
        assert_eq!(
            FederationHelper::detect_version(&v1_schema),
            FederationVersion::V1
        );
        assert!(!FederationHelper::is_federation_v2(&v1_schema));

        let keys = FederationHelper::keys_for_type(&v1_schema, "User").expect("keys");
        assert_eq!(keys.len(), 2);
        assert_eq!(keys[0].fields.top_level_names(), vec!["id"]);
        assert_eq!(keys[1].fields.top_level_names(), vec!["id", "org"]);
        assert_eq!(
            keys[1].fields.fields[1]
                .subfields
                .as_ref()
                .expect("nested org")
                .top_level_names(),
            vec!["id"]
        );

        let v2_doc = DocumentAST::from_sdl(
            r#"
            extend schema @link(url: "https://specs.apollo.dev/federation/v2.0", import: ["@key", "@shareable"])

            type Item @key(fields: "id") @shareable {
                id: ID!
            }
            type Query {
                item: Item
            }
            "#,
        )
        .expect("parses v2");
        let v2_schema = v2_doc.validate().expect("valid v2");
        assert_eq!(
            FederationHelper::detect_version(&v2_schema),
            FederationVersion::V2
        );
        assert!(FederationHelper::is_federation_v2(&v2_schema));

        // Nested FieldSet parsing & representation matching.
        let fs = FieldSet::parse("id org { id tenant { code } }").expect("parses nested");
        let rep: JsonMap<String, JsonValue> = serde_json::from_value(json!({
            "__typename": "User",
            "id": "u1",
            "org": { "id": "o1", "tenant": { "code": "acme" } }
        }))
        .unwrap();
        assert!(fs.matches_representation(&rep));

        let bad_rep: JsonMap<String, JsonValue> = serde_json::from_value(json!({
            "__typename": "User",
            "id": "u1",
            "org": { "id": "o1" }
        }))
        .unwrap();
        assert!(!fs.matches_representation(&bad_rep));

        // Invalid FieldSets must fail cleanly.
        assert!(FieldSet::parse("").is_err());
        assert!(FieldSet::parse("alias: id").is_err());
        assert!(FieldSet::parse("field(arg: 1)").is_err());
        assert!(FieldSet::parse("...SomeFrag").is_err());
    }

    #[test]
    fn federation_printer_outputs_clean_subgraph_sdl_for_service_sdl() {
        let mut doc = DocumentAST::from_sdl(
            r#"
            extend schema
                @link(url: "https://specs.apollo.dev/federation/v2.3", import: ["@key", "@shareable", "@external", "@requires", "@provides", "@tag", "@inaccessible", "@override", "@interfaceObject"])
                @composeDirective(name: "@customMeta")

            directive @customMeta(label: String!) on FIELD_DEFINITION

            type User @model(class: "User") @key(fields: "id") @tag(name: "core") {
                id: ID! @rename(attribute: "id")
                email: String! @shareable
                secret: String @inaccessible
                posts: [Post!]! @hasMany
            }

            type Post @key(fields: "id") {
                id: ID!
                title: String! @customMeta(label: "headline")
                author: User! @provides(fields: "email")
                legacyBody: String @override(from: "monolith")
                externalWeight: Int @external
                shippingScore: Int @requires(fields: "externalWeight")
            }

            type Query {
                users: [User!]! @all @guard(with: ["web"])
                paginatedPosts: [Post!]! @paginate
            }
            "#,
        )
        .expect("parses");

        ASTManipulator::new()
            .manipulate(&mut doc)
            .expect("manipulates");
        let valid = doc.validate().expect("validates");

        let sdl = FederationPrinter::print(&valid);

        // Preserves @link, @composeDirective, custom directive definition, and Federation directives.
        assert!(sdl.contains("@link"), "expected @link in:\n{sdl}");
        assert!(
            sdl.contains("https://specs.apollo.dev/federation/v2.3"),
            "expected federation v2.3 URL in:\n{sdl}"
        );
        assert!(sdl.contains("@composeDirective"), "expected @composeDirective in:\n{sdl}");
        assert!(sdl.contains("directive @customMeta"), "expected custom directive def in:\n{sdl}");
        assert!(sdl.contains("@customMeta"), "expected @customMeta application in:\n{sdl}");
        assert!(sdl.contains("@key(fields: \"id\")"), "expected @key in:\n{sdl}");
        assert!(sdl.contains("@tag(name: \"core\")"));
        assert!(sdl.contains("@shareable"));
        assert!(sdl.contains("@inaccessible"));
        assert!(sdl.contains("@provides(fields: \"email\")"));
        assert!(sdl.contains("@override(from: \"monolith\")"));
        assert!(sdl.contains("@external"));
        assert!(sdl.contains("@requires(fields: \"externalWeight\")"));

        // Strips Lighthouse-internal directives & types and _Service/_Entity/_Any/_service/_entities.
        for stripped in [
            "@model",
            "@rename",
            "@hasMany",
            "@all",
            "@guard",
            "@paginate",
            "directive @all",
            "directive @key",
            "type _Service",
            "union _Entity",
            "scalar _Any",
            "_service:",
            "_entities(",
            "link__Import",
            "link__Purpose",
        ] {
            assert!(
                !sdl.contains(stripped),
                "unexpected `{stripped}` in printed Federation SDL:\n{sdl}"
            );
        }

        // Printed SDL re-parses cleanly with DEFAULT_SCHEMA.
        DocumentAST::from_sdl(&sdl)
            .expect("printed Federation SDL must re-parse")
            .validate()
            .expect("printed Federation SDL must validate");
    }

    #[test]
    fn federation_schema_validator_accepts_valid_and_rejects_invalid_rules() {
        let valid_doc = DocumentAST::from_sdl(
            r#"
            extend schema @link(url: "https://specs.apollo.dev/federation/v2.0", import: ["@key"])

            type Org {
                id: ID!
            }

            type Dimensions {
                width: Int!
            }

            type Product @key(fields: "id org { id }") {
                id: ID!
                org: Org!
                dimensions: Dimensions! @external
                shipping: Int! @requires(fields: "dimensions { width }")
                supplier: Supplier! @provides(fields: "name")
                price: Int! @override(from: "legacy")
            }

            type Supplier @extends @key(fields: "id") {
                id: ID! @external
                name: String! @external
            }

            type Media @interfaceObject @key(fields: "id") {
                id: ID!
            }

            type Query {
                product(id: ID!, debug: Boolean = false @inaccessible): Product
            }
            "#,
        )
        .expect("parses");
        let valid_schema = valid_doc.validate().expect("validates");
        FederationSchemaValidator::new()
            .validate(&valid_schema)
            .expect("valid federation schema must pass");

        let invalid_cases = [
            // Unknown field in @key
            r#"
            type Product @key(fields: "missing") { id: ID! }
            type Query { p: Product }
            "#,
            // Unknown nested field in @key
            r#"
            type Org { id: ID! }
            type Product @key(fields: "id org { nope }") { id: ID! org: Org! }
            type Query { p: Product }
            "#,
            // Empty @key
            r#"
            type Product @key(fields: "   ") { id: ID! }
            type Query { p: Product }
            "#,
            // @requires referencing non-@external field
            r#"
            type Product @key(fields: "id") {
                id: ID!
                weight: Int!
                cost: Int! @requires(fields: "weight")
            }
            type Query { p: Product }
            "#,
            // @provides on scalar field
            r#"
            type Product @key(fields: "id") {
                id: ID!
                title: String! @provides(fields: "x")
            }
            type Query { p: Product }
            "#,
            // @provides referencing unknown field on return type
            r#"
            type Supplier { id: ID! }
            type Product @key(fields: "id") {
                id: ID!
                supplier: Supplier! @provides(fields: "missing")
            }
            type Query { p: Product }
            "#,
            // Empty @override(from:)
            r#"
            type Product @key(fields: "id") {
                id: ID!
                title: String! @override(from: "")
            }
            type Query { p: Product }
            "#,
            // @external combined with @override
            r#"
            type Product @key(fields: "id") {
                id: ID!
                title: String! @external @override(from: "other")
            }
            type Query { p: Product }
            "#,
            // @interfaceObject without @key
            r#"
            type Media @interfaceObject { id: ID! }
            type Query { m: Media }
            "#,
            // @interfaceObject combined with @extends
            r#"
            type Media @interfaceObject @extends @key(fields: "id") { id: ID! }
            type Query { m: Media }
            "#,
            // Required @inaccessible argument on non-@inaccessible field without default
            r#"
            type Query {
                secret(token: String! @inaccessible): String!
            }
            "#,
            // @composeDirective referencing undefined directive
            r#"
            extend schema @composeDirective(name: "@doesNotExist")
            type Query { ping: String! }
            "#,
        ];

        let validator = FederationSchemaValidator::new();
        for (idx, sdl) in invalid_cases.iter().enumerate() {
            let schema = DocumentAST::from_sdl(sdl)
                .expect("parses for validator test")
                .validate()
                .expect("apollo validates");
            let err = validator
                .validate(&schema)
                .expect_err(&format!("invalid case #{idx} should fail FederationSchemaValidator"));
            assert!(
                matches!(err, MeridiasBeaconError::Directive(_)),
                "case #{idx} returned unexpected error variant: {err:?}"
            );
        }
    }

    #[derive(Debug)]
    struct CountingProductBatchResolver {
        invocations: Arc<AtomicUsize>,
        seen_batch_sizes: Arc<std::sync::Mutex<Vec<usize>>>,
    }

    #[async_trait]
    impl BatchedEntityResolver for CountingProductBatchResolver {
        async fn resolve_entities(
            &self,
            representations: &[JsonMap<String, JsonValue>],
            _context: &dyn GraphQLContext,
        ) -> Result<Vec<ResolvedValue>> {
            self.invocations.fetch_add(1, Ordering::SeqCst);
            self.seen_batch_sizes
                .lock()
                .expect("lock")
                .push(representations.len());

            Ok(representations
                .iter()
                .map(|rep| {
                    let id = rep.get("id").and_then(JsonValue::as_str).unwrap_or("");
                    match id {
                        "p1" | "p2" | "p3" => {
                            let mut map = BTreeMap::new();
                            map.insert("id".to_owned(), ResolvedValue::from(id));
                            map.insert("name".to_owned(), ResolvedValue::from(format!("Product {id}")));
                            ResolvedValue::Map(map)
                        }
                        _ => ResolvedValue::Null,
                    }
                })
                .collect())
        }
    }

    #[derive(Debug)]
    struct SingleUserResolver;

    #[async_trait]
    impl EntityResolver for SingleUserResolver {
        async fn resolve_entity(
            &self,
            representation: &JsonMap<String, JsonValue>,
            _context: &dyn GraphQLContext,
        ) -> Result<ResolvedValue> {
            let id = representation
                .get("id")
                .and_then(JsonValue::as_str)
                .unwrap_or("");
            if id == "u-missing" {
                return Ok(ResolvedValue::Null);
            }
            let mut map = BTreeMap::new();
            map.insert("id".to_owned(), ResolvedValue::from(id));
            map.insert("email".to_owned(), ResolvedValue::from(format!("{id}@example.com")));
            Ok(ResolvedValue::Map(map))
        }
    }

    #[tokio::test]
    async fn entity_resolver_provider_batches_by_typename_and_preserves_order() {
        let invocations = Arc::new(AtomicUsize::new(0));
        let seen_batch_sizes = Arc::new(std::sync::Mutex::new(Vec::new()));

        let mut provider = EntityResolverProvider::new();
        provider.register_batched(
            "Product",
            Arc::new(CountingProductBatchResolver {
                invocations: Arc::clone(&invocations),
                seen_batch_sizes: Arc::clone(&seen_batch_sizes),
            }),
        );
        provider.register_single("User", Arc::new(SingleUserResolver));

        // Interleaved representations across Product and User, including missing ones.
        let reps = vec![
            json!({ "__typename": "Product", "id": "p1" }),
            json!({ "__typename": "User", "id": "u10" }),
            json!({ "__typename": "Product", "id": "p-missing" }),
            json!({ "__typename": "Product", "id": "p2" }),
            json!({ "__typename": "User", "id": "u-missing" }),
            json!({ "__typename": "Product", "id": "p3" }),
        ];

        let ctx: Arc<dyn GraphQLContext> = Arc::new(UserGraphQLContext::new());
        let resolved = provider
            .resolve_entities(None, &reps, &ctx)
            .await
            .expect("resolve_entities succeeds");

        // Batched resolver for Product MUST have been invoked exactly ONCE with all 4 items.
        assert_eq!(invocations.load(Ordering::SeqCst), 1);
        assert_eq!(*seen_batch_sizes.lock().unwrap(), vec![4]);

        assert_eq!(resolved.len(), 6);

        let expect_map = |val: &ResolvedValue, expected_typename: &str, key: &str, expected: &str| {
            let ResolvedValue::Map(map) = val else {
                panic!("expected Map, got {val:?}");
            };
            assert_eq!(
                map.get("__typename").map(ResolvedValue::into_scalar_json),
                Some(json!(expected_typename))
            );
            assert_eq!(
                map.get(key).map(ResolvedValue::into_scalar_json),
                Some(json!(expected))
            );
        };

        expect_map(&resolved[0], "Product", "name", "Product p1");
        expect_map(&resolved[1], "User", "email", "u10@example.com");
        assert!(resolved[2].is_null(), "missing Product should be Null");
        expect_map(&resolved[3], "Product", "name", "Product p2");
        assert!(resolved[4].is_null(), "missing User should be Null");
        expect_map(&resolved[5], "Product", "name", "Product p3");
    }

    #[tokio::test]
    async fn entity_resolver_provider_validates_representations_and_batch_lengths() {
        let mut provider = EntityResolverProvider::new();
        provider.register_batched_fn("Broken", |_reps, _ctx| async { Ok(vec![ResolvedValue::Null]) });

        let ctx: Arc<dyn GraphQLContext> = Arc::new(UserGraphQLContext::new());

        let missing_typename = vec![json!({ "id": "1" })];
        assert!(
            provider
                .resolve_entities(None, &missing_typename, &ctx)
                .await
                .is_err()
        );

        let unknown_type = vec![json!({ "__typename": "Unknown", "id": "1" })];
        assert!(
            provider
                .resolve_entities(None, &unknown_type, &ctx)
                .await
                .is_err()
        );

        let mismatched = vec![
            json!({ "__typename": "Broken", "id": "1" }),
            json!({ "__typename": "Broken", "id": "2" }),
        ];
        assert!(
            provider
                .resolve_entities(None, &mismatched, &ctx)
                .await
                .is_err()
        );
    }

    #[test]
    fn all_8_federation_v2_directives_have_descriptors_and_parse_arguments() {
        assert_eq!(FEDERATION_V2_DIRECTIVE_NAMES.len(), 8);
        let descriptors = all_federation_v2_directives();
        assert_eq!(descriptors.len(), 8);

        let names: Vec<&str> = descriptors.iter().map(|d| d.name()).collect();
        for expected in [
            "authenticated",
            "requiresScopes",
            "policy",
            "context",
            "fromContext",
            "cost",
            "listSize",
            "cacheTag",
        ] {
            assert!(names.contains(&expected), "missing v2 directive @{expected}");
            assert!(is_federation_v2_directive(expected));
        }

        assert_eq!(AuthenticatedDirective.name(), "authenticated");
        assert_eq!(RequiresScopesDirective::default().name(), "requiresScopes");
        assert_eq!(PolicyDirective::default().name(), "policy");
        assert_eq!(ContextDirective::default().name(), "context");
        assert_eq!(FromContextDirective::default().name(), "fromContext");
        assert_eq!(CostDirective::default().name(), "cost");
        assert_eq!(ListSizeDirective::default().name(), "listSize");
        assert_eq!(CacheTagDirective::default().name(), "cacheTag");

        let doc = DocumentAST::from_sdl(
            r#"
            extend schema
                @link(
                    url: "https://specs.apollo.dev/federation/v2.12",
                    import: [
                        "@authenticated",
                        "@requiresScopes",
                        "@policy",
                        "@context",
                        "@fromContext",
                        "@cost",
                        "@listSize",
                        "@cacheTag",
                        "@key",
                        "@tag"
                    ]
                )
                @tag(name: "subgraph-v2")

            scalar DateTime @authenticated @cost(weight: 1)

            enum Role @requiresScopes(scopes: [["read:roles"]]) @cost(weight: 2) {
                ADMIN @tag(name: "privileged")
                MEMBER
            }

            interface Node @authenticated @context(name: "nodeCtx") {
                id: ID!
            }

            union SearchResult @context(name: "searchCtx") = Product
            extend union SearchResult @tag(name: "search")

            input ProductFilter @tag(name: "filter") {
                sku: String @cost(weight: 3)
            }

            type Product
                @key(fields: "id")
                @authenticated
                @requiresScopes(scopes: [["read:products"], ["admin"]])
                @policy(policies: [["catalog:view"]])
                @context(name: "productCtx")
                @context(name: "tenantCtx")
                @cost(weight: 5)
                @cacheTag(format: "product-{$key.id}")
                @cacheTag(format: "catalog") {
                id: ID!
                name(ctx: String @fromContext(field: "$productCtx { id }")): String!
                items(first: Int): [String!]!
                    @listSize(assumedSize: 10, slicingArguments: ["first"], sizedFields: ["name"], requireOneSlicingArgument: false)
            }

            type Query {
                products(filter: ProductFilter): [Product!]!
                search: SearchResult
            }
            "#,
        )
        .expect("federation v2.12 schema with all 8 directives should parse");

        let schema = doc.validate().expect("federation v2.12 schema should validate");
        FederationSchemaValidator::new()
            .validate_with_metadata(&schema, Some(&doc.metadata))
            .expect("validator should accept all imported v2 directives");

        let imported = FederationHelper::imported_v2_directives(&schema);
        assert_eq!(imported.len(), 8);

        let ExtendedType::Object(product) = schema.types.get("Product").unwrap() else {
            panic!("Product must be object");
        };
        let req_scopes = RequiresScopesDirective::from_ast(
            &product.directives.get("requiresScopes").unwrap().node,
        )
        .expect("valid @requiresScopes");
        assert_eq!(
            req_scopes.scopes,
            vec![vec!["read:products".to_owned()], vec!["admin".to_owned()]]
        );
        let policy =
            PolicyDirective::from_ast(&product.directives.get("policy").unwrap().node)
                .expect("valid @policy");
        assert_eq!(policy.policies, vec![vec!["catalog:view".to_owned()]]);
        let contexts: Vec<String> = product
            .directives
            .get_all("context")
            .map(|d| ContextDirective::from_ast(&d.node).unwrap().name)
            .collect();
        assert_eq!(contexts, vec!["productCtx", "tenantCtx"]);
        let cost = CostDirective::from_ast(&product.directives.get("cost").unwrap().node)
            .expect("valid @cost");
        assert_eq!(cost.weight, 5);
        let cache_tags: Vec<String> = product
            .directives
            .get_all("cacheTag")
            .map(|d| CacheTagDirective::from_ast(&d.node).unwrap().format)
            .collect();
        assert_eq!(cache_tags, vec!["product-{$key.id}", "catalog"]);

        let from_ctx = FromContextDirective::from_ast(
            product.fields["name"].arguments[0]
                .directives
                .get("fromContext")
                .unwrap(),
        )
        .expect("valid @fromContext");
        assert_eq!(from_ctx.field.as_deref(), Some("$productCtx { id }"));

        let list_size = ListSizeDirective::from_ast(
            product.fields["items"].directives.get("listSize").unwrap(),
        )
        .expect("valid @listSize");
        assert_eq!(list_size.assumed_size, Some(10));
        assert_eq!(list_size.slicing_arguments, vec!["first"]);
        assert_eq!(list_size.sized_fields, vec!["name"]);
        assert!(!list_size.require_one_slicing_argument);
    }

    #[test]
    fn federation_v2_directives_require_link_import_unless_app_defined() {
        let unimported_cases = [
            ("authenticated", r#"type Query { secret: String @authenticated }"#),
            (
                "requiresScopes",
                r#"type Query { secret: String @requiresScopes(scopes: [["read"]]) }"#,
            ),
            (
                "policy",
                r#"type Query { secret: String @policy(policies: [["admin"]]) }"#,
            ),
            (
                "context",
                r#"type User @context(name: "u") { id: ID! } type Query { u: User }"#,
            ),
            (
                "fromContext",
                r#"type Query { f(x: String @fromContext(field: "$u { id }")): String }"#,
            ),
            ("cost", r#"type Query { f: String @cost(weight: 3) }"#),
            (
                "listSize",
                r#"type Query { f: [String!]! @listSize(assumedSize: 5) }"#,
            ),
            (
                "cacheTag",
                r#"type Query { f: String @cacheTag(format: "items") }"#,
            ),
            // v2.3 @link importing only @key must still reject unimported @authenticated
            (
                "authenticated",
                r#"
                extend schema @link(url: "https://specs.apollo.dev/federation/v2.3", import: ["@key"])
                type User @key(fields: "id") { id: ID! secret: String @authenticated }
                type Query { user: User }
                "#,
            ),
            // Renamed import does not import the original directive name
            (
                "policy",
                r#"
                extend schema @link(url: "https://specs.apollo.dev/federation/v2.6", import: [{ name: "@policy", as: "@otherPolicy" }])
                type Query { secret: String @policy(policies: [["admin"]]) }
                "#,
            ),
            // Non-Apollo URL does not count as a Federation v2 import
            (
                "authenticated",
                r#"
                extend schema @link(url: "https://example.com/custom/v2.0", import: ["@authenticated"])
                type Query { secret: String @authenticated }
                "#,
            ),
            // Custom directive argument carrying unimported @cost
            (
                "cost",
                r#"
                directive @myCustom(arg: String @cost(weight: 1)) on FIELD_DEFINITION
                type Query { ping: String @myCustom(arg: "a") }
                "#,
            ),
        ];

        for (expected_name, sdl) in unimported_cases {
            let doc = DocumentAST::from_sdl(sdl).expect("parses");
            let schema = doc.validate().expect("apollo validates");
            let err = FederationSchemaValidator::new()
                .validate_with_metadata(&schema, Some(&doc.metadata))
                .expect_err(&format!("expected missing import error for @{expected_name}"));
            let msg = err.to_string();
            assert!(
                msg.contains(&format!("@{expected_name}")) && msg.contains("@link"),
                "unexpected error for @{expected_name}: {msg}"
            );
        }

        // Singleton @link import syntax works.
        for sdl in [
            r#"
            extend schema @link(url: "https://specs.apollo.dev/federation/v2.5", import: "@authenticated")
            type User @key(fields: "id") { id: ID! secret: String @authenticated }
            type Query { user: User }
            "#,
            r#"
            extend schema @link(url: "https://specs.apollo.dev/federation/v2.6", import: { name: "@policy" })
            type User @key(fields: "id") { id: ID! secret: String @policy(policies: [["admin"]]) }
            type Query { user: User }
            "#,
        ] {
            let doc = DocumentAST::from_sdl(sdl).expect("parses singleton import");
            let schema = doc.validate().expect("validates singleton import");
            FederationSchemaValidator::new()
                .validate_with_metadata(&schema, Some(&doc.metadata))
                .expect("singleton import passes validation");
        }

        // Invalid arguments on imported v2 directives fail validation cleanly.
        for bad_sdl in [
            r#"extend schema @link(url: "https://specs.apollo.dev/federation/v2.8", import: ["@context"])
               type User @context(name: "") { id: ID! } type Query { u: User }"#,
            r#"extend schema @link(url: "https://specs.apollo.dev/federation/v2.12", import: ["@cacheTag"])
               type Query { f: String @cacheTag(format: "  ") }"#,
            r#"extend schema @link(url: "https://specs.apollo.dev/federation/v2.5", import: ["@requiresScopes"])
               type Query { f: String @requiresScopes(scopes: [[""]]) }"#,
            r#"extend schema @link(url: "https://specs.apollo.dev/federation/v2.6", import: ["@policy"])
               type Query { f: String @policy(policies: [[" "]]) }"#,
            r#"extend schema @link(url: "https://specs.apollo.dev/federation/v2.8", import: ["@fromContext"])
               type Query { f(x: String @fromContext(field: "")): String }"#,
            r#"extend schema @link(url: "https://specs.apollo.dev/federation/v2.9", import: ["@listSize"])
               type Query { f: [String!]! @listSize(slicingArguments: [""]) }"#,
        ] {
            let doc = DocumentAST::from_sdl(bad_sdl).expect("parses");
            let schema = doc.validate().expect("apollo validates");
            assert!(
                FederationSchemaValidator::new()
                    .validate_with_metadata(&schema, Some(&doc.metadata))
                    .is_err(),
                "expected invalid v2 directive args error for:\n{bad_sdl}"
            );
        }

        // App-defined directive sharing a name with a Federation v2 directive is allowed & preserved.
        let app_doc = DocumentAST::from_sdl(
            r#"
            extend schema @link(url: "https://specs.apollo.dev/federation/v2.3", import: ["@key"])
            directive @policy(role: String!) on FIELD_DEFINITION

            type User @key(fields: "id") {
                id: ID!
                email: String! @policy(role: "admin")
            }

            type Query {
                user: User
            }
            "#,
        )
        .expect("app-defined @policy parses");
        let app_schema = app_doc.validate().expect("app-defined @policy validates");
        FederationSchemaValidator::new()
            .validate_with_metadata(&app_schema, Some(&app_doc.metadata))
            .expect("app-defined @policy must be allowed without @link import");

        let printed = FederationPrinter::print_with_metadata(
            &app_schema,
            FederationPrintOptions::default(),
            Some(&app_doc.metadata),
        );
        assert!(
            printed.contains("directive @policy(role: String!) on FIELD_DEFINITION"),
            "app-defined @policy definition must be preserved:\n{printed}"
        );
        assert!(
            printed.contains("@policy(role: \"admin\")"),
            "app-defined @policy application must be preserved:\n{printed}"
        );
    }

    #[test]
    fn federation_printer_prints_v2_directives_in_all_sdl_locations() {
        let mut doc = DocumentAST::from_sdl(
            r#"
            extend schema
                @link(
                    url: "https://specs.apollo.dev/federation/v2.12",
                    import: [
                        "@authenticated",
                        "@requiresScopes",
                        "@policy",
                        "@context",
                        "@fromContext",
                        "@cost",
                        "@listSize",
                        "@cacheTag",
                        "@key",
                        "@tag"
                    ]
                )
                @tag(name: "schema-tag")

            directive @customAttr(val: String @cost(weight: 4)) on FIELD_DEFINITION

            scalar Timestamp @authenticated @cost(weight: 1)

            enum AccessLevel @requiresScopes(scopes: [["read:access"]]) @cost(weight: 2) {
                HIGH @tag(name: "restricted")
                LOW
            }

            interface Entity @authenticated @context(name: "entityCtx") {
                id: ID!
            }

            type Item @key(fields: "id") @cacheTag(format: "item-{$key.id}") {
                id: ID!
                name(ctx: String @fromContext(field: "$entityCtx { id }")): String!
                    @customAttr(val: "ok")
                    @policy(policies: [["items:read"]])
                related(first: Int): [Item!]! @listSize(assumedSize: 5, slicingArguments: ["first"])
            }

            union Result @context(name: "resCtx") = Item
            extend union Result @tag(name: "union-ext-tag")

            input ItemInput @tag(name: "input-tag") {
                title: String @cost(weight: 3)
            }

            type Query {
                items(input: ItemInput): [Item!]! @guard
                result: Result
            }
            "#,
        )
        .expect("parses");

        ASTManipulator::new()
            .manipulate(&mut doc)
            .expect("manipulates");
        let valid = doc.validate().expect("validates");
        let sdl = FederationPrinter::print_with_metadata(
            &valid,
            FederationPrintOptions::default(),
            Some(&doc.metadata),
        );

        for expected in [
            "@tag(name: \"schema-tag\")",
            "directive @customAttr(",
            "val: String @cost(weight: 4)",
            "scalar Timestamp @authenticated @cost(weight: 1)",
            "enum AccessLevel @requiresScopes(scopes: [[\"read:access\"]]) @cost(weight: 2)",
            "HIGH @tag(name: \"restricted\")",
            "interface Entity @authenticated @context(name: \"entityCtx\")",
            "@cacheTag(format: \"item-{$key.id}\")",
            "@fromContext(field: \"$entityCtx { id }\")",
            "@policy(policies: [[\"items:read\"]])",
            "@listSize(assumedSize: 5, slicingArguments: [\"first\"])",
            "union Result",
            "@context(name: \"resCtx\")",
            "@tag(name: \"union-ext-tag\")",
            "input ItemInput @tag(name: \"input-tag\")",
            "title: String @cost(weight: 3)",
        ] {
            assert!(
                sdl.contains(expected),
                "expected `{expected}` in printed Federation SDL:\n{sdl}"
            );
        }

        for stripped in [
            "@guard",
            "federation__Scope",
            "federation__Policy",
            "federation__ContextFieldValue",
            "directive @authenticated",
            "directive @requiresScopes",
            "directive @policy",
            "directive @context",
            "directive @fromContext",
            "directive @cost",
            "directive @listSize",
            "directive @cacheTag",
        ] {
            assert!(
                !sdl.contains(stripped),
                "unexpected `{stripped}` in printed Federation SDL:\n{sdl}"
            );
        }

        DocumentAST::from_sdl(&sdl)
            .expect("printed v2 SDL re-parses")
            .validate()
            .expect("printed v2 SDL re-validates");
    }

    #[test]
    fn federation_v2_app_defined_directive_survives_ast_cache_roundtrip() {
        use std::sync::Arc;
        use meridias_beacon::ast::ASTCache;
        use meridias_beacon::schema::{InMemorySchemaSourceProvider, SchemaBuilder};

        let tmp = std::env::temp_dir().join(format!(
            "meridias_fed_v2_cache_{}.json",
            std::process::id()
        ));
        let _ = std::fs::remove_file(&tmp);

        let sdl = r#"
            extend schema @link(url: "https://specs.apollo.dev/federation/v2.3", import: ["@key"])
            directive @policy(role: String!) on FIELD_DEFINITION

            type User @key(fields: "id") {
                id: ID!
                email: String! @policy(role: "admin")
            }

            type Query {
                user: User
            }
        "#;

        let builder = SchemaBuilder::new(Arc::new(InMemorySchemaSourceProvider::new(
            "schema.graphql",
            sdl,
        )))
        .with_cache(ASTCache::file(tmp.clone()));

        let first = builder.build_document_sync().expect("cold build succeeds");
        assert!(!first.from_cache);
        let second = builder.build_document_sync().expect("cached build succeeds");
        assert!(second.from_cache);

        let printed = FederationPrinter::print_with_metadata(
            &second.valid_schema,
            FederationPrintOptions::default(),
            Some(&second.document.metadata),
        );
        assert!(printed.contains("directive @policy(role: String!) on FIELD_DEFINITION"));
        assert!(printed.contains("@policy(role: \"admin\")"));

        let _ = std::fs::remove_file(&tmp);
    }

    #[cfg(feature = "database")]
    mod orm_entity_tests {
        use super::*;
        use laravel::Application;
        use laravel::db::DatabaseManager;
        use laravel::model::{create, model};
        use meridias_beacon::orm::ModelRegistry;

        #[model(table = "fed_books")]
        #[meridias_beacon::model(name = "FedBook")]
        pub struct FedBook {
            pub id: i64,
            pub sku: String,
            pub title: String,
        }

        fn fed_orm_app() -> Application {
            Application::configure()
                .for_testing(env!("CARGO_MANIFEST_DIR"))
                .with_envs([
                    ("DB_CONNECTION", "sqlite"),
                    ("DATABASE_URL", "sqlite::memory:"),
                ])
                .create()
        }

        #[laravel::test(app = fed_orm_app)]
        async fn entity_resolver_falls_back_to_orm_model_registry_batched_and_preserves_order(
            app: Application,
        ) {
            let db = app.resolve::<DatabaseManager>().await;
            let conn = db.default_connection().expect("sqlite connection");
            conn.schema()
                .create("fed_books", |table| {
                    table.id();
                    table.string("sku");
                    table.string("title");
                })
                .await
                .expect("create fed_books");

            create!(FedBook {
                sku: "SKU-A",
                title: "Rust Book",
            })
            .await
            .expect("seed book 1");

            create!(FedBook {
                sku: "SKU-B",
                title: "GraphQL Book",
            })
            .await
            .expect("seed book 2");

            let doc = DocumentAST::from_sdl(
                r#"
                type FedBook @key(fields: "id") @key(fields: "sku") {
                    id: ID!
                    sku: String!
                    title: String!
                }
                type Query {
                    books: [FedBook!]!
                }
                "#,
            )
            .expect("parses");
            let schema = doc.validate().expect("validates");

            let mut models = ModelRegistry::new();
            models.register::<FedBook>();

            let provider = EntityResolverProvider::new();
            let ctx: Arc<dyn GraphQLContext> = Arc::new(UserGraphQLContext::new());

            // Reverse order + missing ID 999 to verify exact ordering & Null handling.
            let reps = vec![
                json!({ "__typename": "FedBook", "id": "2" }),
                json!({ "__typename": "FedBook", "id": "999" }),
                json!({ "__typename": "FedBook", "id": "1" }),
            ];
            let resolved = provider
                .resolve_entities_with_models(Some(&schema), &reps, &ctx, Some(&models))
                .await
                .expect("orm fallback resolves");

            assert_eq!(resolved.len(), 3);
            let ResolvedValue::Object(b2) = &resolved[0] else {
                panic!("expected Object at 0, got {:?}", resolved[0]);
            };
            assert_eq!(
                b2.resolve_field("title").unwrap().unwrap().into_scalar_json(),
                json!("GraphQL Book")
            );
            assert!(resolved[1].is_null(), "missing entity must be Null");
            let ResolvedValue::Object(b1) = &resolved[2] else {
                panic!("expected Object at 2, got {:?}", resolved[2]);
            };
            assert_eq!(
                b1.resolve_field("title").unwrap().unwrap().into_scalar_json(),
                json!("Rust Book")
            );
        }
    }
}
