//! Fase 2 unit and integration tests for `meridias_beacon::execution`.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use http::HeaderMap;
use serde_json::{Map as JsonMap, Value as JsonValue, json};

use meridias_beacon::directives::contracts::{Directive, FieldMiddleware, FieldValue, NextField};
use meridias_beacon::error::{ClientSafe, MeridiasBeaconError};
use meridias_beacon::events::LifecycleEvent;
use meridias_beacon::execution::{
    AlwaysReportingErrorHandler, ArgPartitioner, ArgumentSetFactory, ContextFactory,
    ContextRequest, ContextSerializer, CreatesContext, CreatesResponse, DefaultResponseCreator,
    ErrorHandler, ErrorPool, ExecutableSchema, ExecutionRequest, ExtensionsResponse,
    GraphQLContext, GraphQLLocation, ReportingErrorHandler, Resolved, ResolvedValue,
    SerializesContext, SingleResponse, UserGraphQLContext, execute_batch, execute_query,
    execute_query_with_context,
};
use meridias_beacon::provider::MeridiasBeaconRegistry;

#[derive(Debug)]
struct UpperCaseFieldMiddleware {
    calls: Arc<AtomicUsize>,
}

impl Directive for UpperCaseFieldMiddleware {
    fn name(&self) -> &str {
        "upper"
    }

    fn definition(&self) -> &str {
        "directive @upper on FIELD_DEFINITION"
    }
}

#[async_trait]
impl FieldMiddleware for UpperCaseFieldMiddleware {
    async fn handle_field(
        &self,
        field: FieldValue,
        next: NextField<'_>,
    ) -> meridias_beacon::Result<ResolvedValue> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        let value = next.run(field).await?;
        Ok(match value {
            ResolvedValue::Scalar(JsonValue::String(s)) => {
                ResolvedValue::Scalar(JsonValue::String(s.to_uppercase()))
            }
            other => other,
        })
    }
}

#[derive(Debug)]
struct TraceOrderMiddleware {
    label: &'static str,
    log: Arc<Mutex<Vec<String>>>,
}

impl Directive for TraceOrderMiddleware {
    fn name(&self) -> &str {
        self.label
    }

    fn definition(&self) -> &str {
        ""
    }
}

#[async_trait]
impl FieldMiddleware for TraceOrderMiddleware {
    async fn handle_field(
        &self,
        field: FieldValue,
        next: NextField<'_>,
    ) -> meridias_beacon::Result<ResolvedValue> {
        self.log
            .lock()
            .expect("lock")
            .push(format!("{}:before", self.label));
        let out = next.run(field).await?;
        self.log
            .lock()
            .expect("lock")
            .push(format!("{}:after", self.label));
        Ok(out)
    }
}

#[laravel::test]
async fn mutations_execute_sequentially_with_operation_name_and_variable_coercion() {
    let sdl = r#"
        input CreateNoteInput {
            title: String!
            pinned: Boolean = false
        }

        type Note {
            id: Int!
            title: String!
            pinned: Boolean!
        }

        type Query {
            notes: [Note!]!
        }

        type Mutation {
            pushStep(step: String!): String!
            createNote(input: CreateNoteInput!): Note!
        }
    "#;

    let steps = Arc::new(Mutex::new(Vec::<String>::new()));
    let mut schema = ExecutableSchema::parse(sdl).expect("valid SDL");

    let steps_mut = Arc::clone(&steps);
    schema.register_resolver("Mutation.pushStep", move |_root, info| {
        let steps = Arc::clone(&steps_mut);
        async move {
            let step = info
                .args
                .get("step")
                .and_then(|v| v.as_str())
                .unwrap_or_default()
                .to_owned();
            steps.lock().expect("lock").push(step.clone());
            Ok(ResolvedValue::from(step))
        }
    });

    schema.register_resolver("Mutation.createNote", |_root, info| async move {
        let title = info.args["input"]["title"]
            .as_str()
            .unwrap_or_default()
            .to_owned();
        let pinned = info.args["input"]["pinned"].as_bool().unwrap_or(false);
        Ok(ResolvedValue::from_json(json!({
            "id": 1,
            "title": title,
            "pinned": pinned
        })))
    });

    let query = r#"
        query ReadNotes {
            notes { id }
        }

        mutation RunSequence($input: CreateNoteInput!) {
            first: pushStep(step: "one")
            second: pushStep(step: "two")
            note: createNote(input: $input) {
                id
                title
                pinned
            }
        }
    "#;

    let mut vars = JsonMap::new();
    vars.insert("input".to_owned(), json!({ "title": "Spec Mutation" }));

    let resp = execute_query(&schema, query, Some("RunSequence"), Some(vars), true).await;
    assert!(resp.errors.is_empty(), "{:?}", resp.errors);
    assert_eq!(
        resp.data,
        Some(json!({
            "first": "one",
            "second": "two",
            "note": {
                "id": 1,
                "title": "Spec Mutation",
                "pinned": false
            }
        }))
    );
    assert_eq!(*steps.lock().expect("lock"), vec!["one", "two"]);

    // Missing required variable produces a request error with `data: None`.
    let bad_resp = execute_query(&schema, query, Some("RunSequence"), None, true).await;
    assert!(bad_resp.data.is_none());
    assert!(!bad_resp.errors.is_empty());
}

#[laravel::test]
async fn fragments_interfaces_unions_aliases_and_include_skip_directives() {
    let sdl = r#"
        interface Node {
            id: ID!
        }

        type Book implements Node {
            id: ID!
            title: String!
            pages: Int!
        }

        type Author implements Node {
            id: ID!
            name: String!
        }

        union SearchResult = Book | Author

        type Query {
            search: [SearchResult!]!
        }
    "#;

    let mut schema = ExecutableSchema::parse(sdl).expect("valid SDL");
    schema.register_resolver("Query.search", |_root, _info| async {
        Ok(ResolvedValue::from_json(json!([
            { "__typename": "Book", "id": "b1", "title": "Lighthouse", "pages": 320 },
            { "__typename": "Author", "id": "a1", "name": "Taylor" }
        ])))
    });

    let query = r#"
        fragment BookDetails on Book {
            bookTitle: title
            pages @skip(if: $hidePages)
        }

        query Search($withAuthor: Boolean!, $hidePages: Boolean!) {
            results: search {
                __typename
                ... on Node {
                    id
                }
                ...BookDetails
                ... on Author @include(if: $withAuthor) {
                    name
                }
            }
        }
    "#;

    let mut vars = JsonMap::new();
    vars.insert("withAuthor".to_owned(), json!(false));
    vars.insert("hidePages".to_owned(), json!(true));

    let resp = execute_query(&schema, query, Some("Search"), Some(vars), true).await;
    assert!(resp.errors.is_empty(), "{:?}", resp.errors);
    assert_eq!(
        resp.data,
        Some(json!({
            "results": [
                {
                    "__typename": "Book",
                    "id": "b1",
                    "bookTitle": "Lighthouse"
                },
                {
                    "__typename": "Author",
                    "id": "a1"
                }
            ]
        }))
    );
}

#[laravel::test]
async fn full_introspection_supports_schema_type_deprecated_and_hidden_items() {
    let sdl = r#"
        type Secret @hide(env: ["local"]) {
            token: String!
        }

        type Book {
            id: ID!
            title: String!
            oldTitle: String @deprecated(reason: "Use title instead")
            internalNote: String
        }

        type Query {
            books(limit: Int = 10): [Book!]!
            secret: Secret
        }

        type Mutation {
            ping: String!
        }
    "#;

    let mut schema = ExecutableSchema::parse(sdl).expect("valid SDL");
    schema.hide_field("Book", "internalNote");

    let query = r#"
        query Introspect {
            __typename
            __schema {
                queryType { name }
                mutationType { name }
                types { name }
                directives { name }
            }
            withDeprecated: __type(name: "Book") {
                name
                fields(includeDeprecated: true) {
                    name
                    isDeprecated
                    deprecationReason
                }
            }
            withoutDeprecated: __type(name: "Book") {
                fields(includeDeprecated: false) {
                    name
                }
            }
            hiddenType: __type(name: "Secret") {
                name
            }
            books(limit: 1) {
                id
            }
        }
    "#;

    schema.register_resolver("Query.books", |_root, info| async move {
        let limit = info.args.get("limit").and_then(|v| v.as_i64()).unwrap_or(0);
        assert_eq!(limit, 1);
        Ok(ResolvedValue::from_json(json!([{ "id": "b1" }])))
    });

    let resp = execute_query(&schema, query, Some("Introspect"), None, true).await;
    assert!(resp.errors.is_empty(), "{:?}", resp.errors);

    let data = resp.data.expect("data");
    assert_eq!(data["__typename"], json!("Query"));
    assert_eq!(data["__schema"]["queryType"]["name"], json!("Query"));
    assert_eq!(data["__schema"]["mutationType"]["name"], json!("Mutation"));
    assert!(data["hiddenType"].is_null());

    let type_names: Vec<&str> = data["__schema"]["types"]
        .as_array()
        .expect("types array")
        .iter()
        .filter_map(|t| t["name"].as_str())
        .collect();
    assert!(type_names.contains(&"Book"));
    assert!(!type_names.contains(&"Secret"));

    let fields_with_dep: Vec<&str> = data["withDeprecated"]["fields"]
        .as_array()
        .expect("fields")
        .iter()
        .filter_map(|f| f["name"].as_str())
        .collect();
    assert!(fields_with_dep.contains(&"oldTitle"));
    assert!(!fields_with_dep.contains(&"internalNote"));

    let old_field = data["withDeprecated"]["fields"]
        .as_array()
        .expect("fields")
        .iter()
        .find(|f| f["name"] == "oldTitle")
        .expect("oldTitle");
    assert_eq!(old_field["isDeprecated"], json!(true));
    assert_eq!(old_field["deprecationReason"], json!("Use title instead"));

    let fields_no_dep: Vec<&str> = data["withoutDeprecated"]["fields"]
        .as_array()
        .expect("fields")
        .iter()
        .filter_map(|f| f["name"].as_str())
        .collect();
    assert!(!fields_no_dep.contains(&"oldTitle"));
    assert_eq!(data["books"], json!([{ "id": "b1" }]));
}

#[laravel::test]
async fn execute_batch_runs_operations_with_shared_context_and_default_response_creator() {
    let sdl = r#"
        type Query {
            who: String!
            echo(msg: String!): String!
        }
    "#;
    let mut schema = ExecutableSchema::parse(sdl).expect("valid SDL");
    schema.register_resolver("Query.who", |_root, info| async move {
        Ok(ResolvedValue::from(
            info.context.user_id().unwrap_or("guest").to_owned(),
        ))
    });
    schema.register_resolver("Query.echo", |_root, info| async move {
        Ok(ResolvedValue::from(
            info.args["msg"].as_str().unwrap_or_default().to_owned(),
        ))
    });

    let ctx: Arc<dyn GraphQLContext> = Arc::new(UserGraphQLContext::new().with_user_id("user-42"));
    let requests = vec![
        ExecutionRequest::new("{ who }"),
        ExecutionRequest::new("query Echo($m: String!) { echo(msg: $m) }")
            .with_operation_name("Echo")
            .with_variables(
                [("m".to_owned(), json!("batch-ok"))]
                    .into_iter()
                    .collect(),
            ),
    ];

    let batch = execute_batch(&schema, &requests, ctx, true).await;
    assert_eq!(batch.responses.len(), 2);

    let creator = DefaultResponseCreator;
    let json_arr = creator.create_batch_response(batch);
    assert_eq!(
        json_arr,
        json!([
            { "data": { "who": "user-42" } },
            { "data": { "echo": "batch-ok" } }
        ])
    );
}

#[laravel::test]
fn argument_set_factory_and_partitioner_preserve_directives_and_nested_inputs() {
    let sdl = r#"
        directive @rules(apply: [String!]!) on ARGUMENT_DEFINITION | INPUT_FIELD_DEFINITION

        input ProfileInput {
            bio: String @rules(apply: ["max:500"])
            city: String
        }

        type Query {
            updateUser(
                id: ID! @eq
                email: String @rules(apply: ["email"])
                profile: ProfileInput @spread
            ): Boolean!
        }
    "#;

    let exec_schema = ExecutableSchema::parse(sdl).expect("valid SDL");
    let query = r#"
        query Update {
            updateUser(id: "7", email: "a@b.com", profile: { bio: "Rust dev", city: "Rome" })
        }
    "#;
    let doc = apollo_compiler::ExecutableDocument::parse_and_validate(
        exec_schema.schema(),
        query,
        "q.graphql",
    )
    .expect("valid query");
    let op = doc.operations.get(None).expect("op");
    let field = op.root_fields(&doc).next().expect("field");

    let vars = JsonMap::new();
    let mut arg_set =
        ArgumentSetFactory::from_field(exec_schema.schema(), field, &vars).expect("args");

    assert!(arg_set.get("id").expect("id").has_directive("eq"));
    assert!(arg_set.get("email").expect("email").has_directive("rules"));
    assert!(arg_set.get("id").expect("id").type_info.is_non_null());

    let nested_bio = arg_set
        .get("profile")
        .expect("profile")
        .nested
        .as_ref()
        .expect("nested")
        .get("bio")
        .expect("bio");
    assert!(nested_bio.has_directive("rules"));

    let partitioned = ArgPartitioner::partition_by_directives(&arg_set, &["eq"]);
    assert!(partitioned.matched.has("id"));
    assert!(!partitioned.matched.has("email"));
    assert!(partitioned.rest.has("email"));

    assert!(arg_set.spread("profile"));
    assert!(!arg_set.has("profile"));
    assert_eq!(arg_set.get("bio").expect("bio").value, json!("Rust dev"));
    assert_eq!(arg_set.get("city").expect("city").value, json!("Rome"));
}

#[laravel::test]
async fn context_factory_and_serializer_roundtrip_http_and_user_contexts() {
    let factory = ContextFactory;
    let mut headers = HeaderMap::new();
    headers.insert("x-tenant", "acme".parse().expect("header"));

    let req = ContextRequest {
        headers,
        method: "POST".to_owned(),
        uri: "/graphql".to_owned(),
        user_id: Some("u-99".to_owned()),
        user: None,
        uploads: BTreeMap::new(),
        attributes: [("locale".to_owned(), json!("it"))].into_iter().collect(),
    };

    let ctx = factory.generate(Some(&req)).await.expect("ctx");
    assert_eq!(ctx.user_id(), Some("u-99"));
    assert_eq!(ctx.request_method(), Some("POST"));
    assert_eq!(ctx.request_uri(), Some("/graphql"));
    assert_eq!(ctx.attribute("locale"), Some(&json!("it")));

    let serializer = ContextSerializer;
    let encoded = serializer.serialize(ctx.as_ref()).expect("serialize");
    let restored = serializer.unserialize(&encoded).expect("unserialize");
    assert_eq!(restored.user_id(), Some("u-99"));
    assert_eq!(restored.request_method(), Some("POST"));
    assert_eq!(
        restored
            .request_headers()
            .and_then(|h| h.get("x-tenant"))
            .and_then(|v| v.to_str().ok()),
        Some("acme")
    );
    assert_eq!(restored.attribute("locale"), Some(&json!("it")));
}

#[laravel::test]
async fn field_middleware_mocks_error_handlers_and_lifecycle_events_work_together() {
    let sdl = r#"
        directive @upper on FIELD_DEFINITION

        type Query {
            shout(text: String!): String! @upper
            mocked(x: Int!): String! @mock(key: "custom_mock")
            boom: String
        }
    "#;

    let registry = MeridiasBeaconRegistry::default();
    registry.mocks.register("custom_mock", |field| async move {
        let x = field.args.get("x").and_then(|v| v.as_i64()).unwrap_or(0);
        Ok(ResolvedValue::from(format!("mocked:{x}")))
    });

    let mut schema = ExecutableSchema::from_sdl(sdl, &registry).expect("valid SDL");

    let upper_hits = Arc::new(AtomicUsize::new(0));
    schema.register_directive_middleware(
        "upper",
        Arc::new(UpperCaseFieldMiddleware {
            calls: Arc::clone(&upper_hits),
        }),
    );

    let trace_log = Arc::new(Mutex::new(Vec::new()));
    schema.register_field_middleware(Arc::new(TraceOrderMiddleware {
        label: "mw1",
        log: Arc::clone(&trace_log),
    }));
    schema.register_field_middleware(Arc::new(TraceOrderMiddleware {
        label: "mw2",
        log: Arc::clone(&trace_log),
    }));

    let reported = Arc::new(Mutex::new(Vec::<String>::new()));
    let reported_clone = Arc::clone(&reported);
    schema.set_error_handlers(vec![Arc::new(AlwaysReportingErrorHandler::with_reporter(
        move |err| {
            reported_clone.lock().expect("lock").push(err.to_string());
        },
    ))]);

    schema.register_resolver("Query.shout", |_root, info| async move {
        let text = info.args["text"].as_str().unwrap_or_default().to_owned();
        Ok(ResolvedValue::from(text))
    });
    schema.register_resolver("Query.boom", |_root, _info| async {
        Err(MeridiasBeaconError::authorization("Forbidden field"))
    });

    let resp = execute_query_with_context(
        &schema,
        &ExecutionRequest::new(r#"{ shout(text: "hello") mocked(x: 5) boom }"#),
        Arc::new(UserGraphQLContext::new()),
        false,
    )
    .await;

    assert_eq!(
        resp.data,
        Some(json!({
            "shout": "HELLO",
            "mocked": "mocked:5",
            "boom": null
        }))
    );
    assert_eq!(upper_hits.load(Ordering::SeqCst), 1);
    assert_eq!(schema.mocks().calls_for("custom_mock").len(), 1);
    assert_eq!(resp.errors.len(), 1);
    assert_eq!(resp.errors[0].message, "Forbidden field");
    assert_eq!(resp.errors[0].extensions["category"], json!("authorization"));
    assert_eq!(*reported.lock().expect("lock"), vec!["Forbidden field"]);

    {
        let log = trace_log.lock().expect("lock");
        assert_eq!(&log[0..4], ["mw1:before", "mw2:before", "mw2:after", "mw1:after"]);
    }

    let event_names = schema.events().event_names();
    assert_eq!(
        event_names,
        vec![
            "StartExecution",
            "BuildExtensionsResponse",
            "ManipulateResult",
            "EndExecution",
        ]
    );
    assert!(matches!(
        schema.events().events()[0],
        LifecycleEvent::StartExecution(_)
    ));

    // Verify ReportingErrorHandler redacts non-client-safe errors when debug == false.
    let pool = ErrorPool::new();
    let internal_err = MeridiasBeaconError::definition("secret internal schema detail");
    assert!(!internal_err.is_client_safe());
    let handlers: Vec<Arc<dyn ErrorHandler>> = vec![Arc::new(ReportingErrorHandler::new())];
    pool.record(
        &internal_err,
        vec![json!("field")],
        vec![GraphQLLocation { line: 1, column: 3 }],
        &handlers,
        false,
    );
    let items = pool.take_all();
    assert_eq!(items.len(), 1);
    assert_eq!(items[0].message, "Internal server error");
    assert_eq!(items[0].extensions["category"], json!("definition"));

    // Verify Resolved sync/async wrapper and ExtensionsResponse.
    let sync_val = Resolved::value(ResolvedValue::from("sync")).resolve().await.expect("sync");
    assert_eq!(sync_val.into_scalar_json(), json!("sync"));
    let async_val = Resolved::async_fut(async { Ok(ResolvedValue::from("async")) })
        .resolve()
        .await
        .expect("async");
    assert_eq!(async_val.into_scalar_json(), json!("async"));

    let mut ext = ExtensionsResponse::new();
    ext.insert("traceId", json!("abc-123"));
    let mut single = SingleResponse::with_data(json!({ "ok": true }));
    ext.apply_to(&mut single);
    assert_eq!(single.extensions["traceId"], json!("abc-123"));
}

#[tokio::test]
async fn execute_mutation_with_void_directive() {
    let calls = Arc::new(AtomicUsize::new(0));
    let calls_clone = Arc::clone(&calls);

    let registry = MeridiasBeaconRegistry::default();
    let mut schema = ExecutableSchema::from_sdl(
        r#"
        type Query {
            _health: Boolean!
        }
        type Mutation {
            ping(message: String!): _ @void
        }
        "#,
        &registry,
    )
    .expect("schema with @void mutation should parse and validate");

    schema.register_resolver("Mutation.ping", move |_parent, info| {
        let calls = Arc::clone(&calls_clone);
        async move {
            calls.fetch_add(1, Ordering::SeqCst);
            Ok(ResolvedValue::from(format!(
                "echo:{}",
                info.args
                    .get("message")
                    .and_then(JsonValue::as_str)
                    .unwrap_or("")
            )))
        }
    });

    let resp = execute_query(
        &schema,
        r#"mutation { ping(message: "hi") }"#,
        None,
        None,
        false,
    )
    .await;
    assert!(resp.errors.is_empty(), "unexpected errors: {:?}", resp.errors);
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    assert_eq!(resp.data, Some(json!({ "ping": "VOID" })));
}

#[cfg(feature = "async-mutations")]
#[tokio::test]
async fn execute_async_mutation_with_void_directive_returns_void() {
    let queue = meridias_beacon::async_mutations::AsyncMutationQueue::new();
    let registry = MeridiasBeaconRegistry::default();
    let mut schema = ExecutableSchema::from_sdl(
        r#"
        type Query {
            _health: Boolean!
        }
        type Mutation {
            sendEmail: _ @async @void
        }
        "#,
        &registry,
    )
    .expect("schema with @async @void should compile");
    schema.set_async_mutation_queue(queue.clone());
    schema.register_resolver("Mutation.sendEmail", |_parent, _info| async move {
        Ok(ResolvedValue::from(true))
    });

    let resp = execute_query(&schema, "mutation { sendEmail }", None, None, false).await;
    assert!(resp.errors.is_empty(), "unexpected errors: {:?}", resp.errors);
    assert_eq!(resp.data, Some(json!({ "sendEmail": "VOID" })));
    assert_eq!(queue.len(), 1);
}
