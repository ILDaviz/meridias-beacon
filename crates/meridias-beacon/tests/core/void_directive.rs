//! Integration and unit tests for the `@void` directive and `enum Void { VOID }` unit type.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use apollo_compiler::schema::ExtendedType;
use meridias_beacon::DEFAULT_SCHEMA;
use meridias_beacon::ast::{ASTBuilder, DocumentAST};
use meridias_beacon::directives::{
    Directive, FieldMiddleware, FieldValue, MockResolverService, NextField, VOID_DIRECTIVE_SDL,
    VOID_ENUM_NAME, VOID_ENUM_SDL, VOID_ENUM_VALUE, VoidDirective, VoidManipulator,
};
use meridias_beacon::error::MeridiasBeaconError;
use meridias_beacon::execution::{ExecutableSchema, ResolvedValue, execute_query};
use meridias_beacon::provider::MeridiasBeaconRegistry;
use meridias_beacon::schema::SchemaBuilder;
use meridias_beacon::schema::source::InMemorySchemaSourceProvider;
use serde_json::{Value as JsonValue, json};

#[test]
fn default_schema_declares_void_enum_and_directive() {
    assert!(DEFAULT_SCHEMA.contains("enum Void"));
    assert!(DEFAULT_SCHEMA.contains("VOID"));
    assert!(DEFAULT_SCHEMA.contains("directive @void on FIELD_DEFINITION"));

    let doc = DocumentAST::from_sdl("type Query { ok: Boolean! }")
        .expect("DEFAULT_SCHEMA parses cleanly");
    let valid = doc.validate().expect("DEFAULT_SCHEMA validates cleanly");

    let void_ty = valid
        .types
        .get(VOID_ENUM_NAME)
        .expect("Void enum must be defined in default schema");
    let ExtendedType::Enum(enum_def) = void_ty else {
        panic!("expected `Void` to be an enum type");
    };
    assert_eq!(enum_def.values.len(), 1);
    assert!(enum_def.values.contains_key(VOID_ENUM_VALUE));
    assert!(valid.directive_definitions.contains_key("void"));
}

#[test]
fn void_manipulator_rewrites_return_types_on_objects_and_interfaces() {
    let sdl = r#"
        interface Command {
            run: _ @void
        }

        type Query implements Command {
            run: Boolean @void
            fromPlaceholder: _ @void
            fromNullableVoid: Void @void
            fromNonNullVoid: Void! @void
            fromString: String! @void
            untouched: String!
        }
    "#;

    let built = SchemaBuilder::new(Arc::new(InMemorySchemaSourceProvider::new(
        "schema.graphql",
        sdl,
    )))
        .build_document_sync()
        .expect("SchemaBuilder should rewrite @void return types to Void!");

    let schema = &built.valid_schema;

    let ExtendedType::Interface(iface) = schema.types.get("Command").unwrap() else {
        panic!("expected Command interface");
    };
    assert_eq!(iface.fields["run"].ty.to_string(), "Void!");

    let ExtendedType::Object(query) = schema.types.get("Query").unwrap() else {
        panic!("expected Query object");
    };
    for field_name in [
        "run",
        "fromPlaceholder",
        "fromNullableVoid",
        "fromNonNullVoid",
        "fromString",
    ] {
        assert_eq!(
            query.fields[field_name].ty.to_string(),
            "Void!",
            "field `{field_name}` should be rewritten to Void!"
        );
    }
    assert_eq!(query.fields["untouched"].ty.to_string(), "String!");
}

#[test]
fn void_manipulator_injects_void_enum_into_raw_sdl_without_default_schema() {
    let raw_sdl = format!("{VOID_DIRECTIVE_SDL}\ntype Query {{ ping: _ @void }}");
    let mut doc = DocumentAST::from_raw_sdl(&raw_sdl).expect("raw SDL should parse");
    assert!(!doc.schema().types.contains_key(VOID_ENUM_NAME));

    let mut builder = ASTBuilder::new();
    VoidManipulator::new().register_on_builder(&mut builder);
    builder
        .manipulate(&mut doc)
        .expect("VoidManipulator should inject enum Void");

    let valid = doc.validate().expect("manipulated raw SDL should validate");
    assert!(matches!(
        valid.types.get(VOID_ENUM_NAME),
        Some(ExtendedType::Enum(_))
    ));
    let ExtendedType::Object(query) = valid.types.get("Query").unwrap() else {
        panic!("expected Query");
    };
    assert_eq!(query.fields["ping"].ty.to_string(), "Void!");
    assert!(VOID_ENUM_SDL.contains("VOID"));
}

#[tokio::test]
async fn void_directive_returns_void_for_null_and_non_null_results_and_runs_resolver() {
    let mock_null_calls = Arc::new(AtomicUsize::new(0));
    let mock_null_calls_clone = Arc::clone(&mock_null_calls);

    let mocks = MockResolverService::new();
    mocks.register("nullMock", move |_field| {
        let calls = Arc::clone(&mock_null_calls_clone);
        async move {
            calls.fetch_add(1, Ordering::SeqCst);
            Ok(ResolvedValue::Null)
        }
    });
    mocks.register_value("valueMock", ResolvedValue::from("ignored"));

    let registry = MeridiasBeaconRegistry::default();
    let mut schema = ExecutableSchema::from_sdl(
        r#"
        type Query {
            returnsNull: _ @mock(key: "nullMock") @void
            returnsValue: _ @mock(key: "valueMock") @void
            customVoid: _ @field(resolver: "Query.customVoid") @void
            objVoid: String @field(resolver: "Query.objVoid") @void
        }
        "#,
        &registry,
    )
    .expect("schema with @void should compile");

    let resolver_ran = Arc::new(AtomicBool::new(false));
    let resolver_ran_clone = Arc::clone(&resolver_ran);
    schema.set_mocks(mocks);
    schema.register_resolver("Query.customVoid", move |_parent, _info| {
        let flag = Arc::clone(&resolver_ran_clone);
        async move {
            flag.store(true, Ordering::SeqCst);
            Ok(ResolvedValue::from(42_i64))
        }
    });
    schema.register_resolver("Query.objVoid", |_parent, _info| async move {
        Ok(ResolvedValue::Scalar(json!({ "id": 7, "ok": true })))
    });

    let resp = execute_query(
        &schema,
        "{ returnsNull returnsValue customVoid objVoid }",
        None,
        None,
        false,
    )
    .await;

    assert!(resp.errors.is_empty(), "unexpected errors: {:?}", resp.errors);
    assert_eq!(mock_null_calls.load(Ordering::SeqCst), 1);
    assert!(resolver_ran.load(Ordering::SeqCst));
    assert_eq!(
        resp.data,
        Some(json!({
            "returnsNull": "VOID",
            "returnsValue": "VOID",
            "customVoid": "VOID",
            "objVoid": "VOID"
        }))
    );
}

#[tokio::test]
async fn void_directive_propagates_resolver_errors_and_runs_post_hooks() {
    let seen_event_payload = Arc::new(std::sync::Mutex::new(None::<JsonValue>));
    let seen_event_payload_clone = Arc::clone(&seen_event_payload);

    let registry = MeridiasBeaconRegistry::default();
    let mut schema = ExecutableSchema::from_sdl(
        r#"
        type Mutation {
            fireAndForget: _ @event(dispatch: "fired") @void
            failing: _ @void
        }
        type Query {
            _empty: Boolean
        }
        "#,
        &registry,
    )
    .expect("schema with @void mutation should compile");

    schema.register_resolver("Mutation.fireAndForget", |_parent, _info| async move {
        Ok(ResolvedValue::Scalar(json!({ "jobId": "job-9" })))
    });
    schema.register_event_dispatcher("fired", move |payload, _args| {
        let slot = Arc::clone(&seen_event_payload_clone);
        async move {
            *slot.lock().unwrap() = Some(payload.into_scalar_json());
            Ok(())
        }
    });
    schema.register_resolver("Mutation.failing", |_parent, _info| async move {
        Err(MeridiasBeaconError::Execution("boom".to_owned()))
    });

    let ok_resp = execute_query(&schema, "mutation { fireAndForget }", None, None, false).await;
    assert!(
        ok_resp.errors.is_empty(),
        "unexpected errors: {:?}",
        ok_resp.errors
    );
    assert_eq!(ok_resp.data, Some(json!({ "fireAndForget": "VOID" })));
    assert_eq!(
        *seen_event_payload.lock().unwrap(),
        Some(json!({ "jobId": "job-9" })),
        "@event should receive the original resolved payload before @void replaces it"
    );

    let err_resp = execute_query(&schema, "mutation { failing }", None, None, false).await;
    assert_eq!(err_resp.errors.len(), 1);
    assert_eq!(err_resp.data, Some(JsonValue::Null));
}

#[tokio::test]
async fn user_declared_void_scalar_without_void_directive_is_not_broken() {
    let mut schema = SchemaBuilder::new(Arc::new(InMemorySchemaSourceProvider::new(
        "schema.graphql",
        r#"
        scalar Void
        type Query {
            custom: Void
        }
        "#,
    )))
    .build_sync()
    .expect("existing schema declaring `scalar Void` must continue to work");

    schema.register_scalar(Arc::new(CustomVoidScalar));

    schema.register_resolver("Query.custom", |_parent, _info| async move {
        Ok(ResolvedValue::Null)
    });

    let resp = execute_query(&schema, "{ custom }", None, None, false).await;
    assert!(resp.errors.is_empty(), "unexpected errors: {:?}", resp.errors);
    assert_eq!(resp.data, Some(json!({ "custom": null })));
    assert!(matches!(
        schema.schema().types.get("Void"),
        Some(ExtendedType::Scalar(_))
    ));
}

#[derive(Debug)]
struct CustomVoidScalar;

impl meridias_beacon::scalars::GraphQLScalar for CustomVoidScalar {
    fn name(&self) -> &str {
        "Void"
    }

    fn serialize(&self, _value: &ResolvedValue) -> meridias_beacon::Result<JsonValue> {
        Ok(JsonValue::Null)
    }

    fn parse_value(&self, _value: &JsonValue) -> meridias_beacon::Result<JsonValue> {
        Ok(JsonValue::Null)
    }
}

#[tokio::test]
async fn void_directive_middleware_replaces_result_with_void_enum_value() {
    let dir = VoidDirective;
    assert_eq!(dir.name(), "void");
    assert!(dir.definition().contains("directive @void"));

    let field_val = FieldValue::new(ResolvedValue::Null, "Mutation", "fire", Default::default());
    let out = dir
        .handle_field(
            field_val,
            NextField::new(|_f| Box::pin(async { Ok(ResolvedValue::from("anything")) })),
        )
        .await
        .expect("VoidDirective middleware should succeed");
    assert_eq!(out.into_scalar_json(), json!("VOID"));
}

#[cfg(feature = "federation")]
#[test]
fn federation_printer_strips_void_directive_and_keeps_void_enum() {
    let built = SchemaBuilder::new(Arc::new(InMemorySchemaSourceProvider::new(
        "schema.graphql",
        r#"
        extend schema @link(url: "https://specs.apollo.dev/federation/v2.0", import: ["@key"])
        type Query {
            ping: _ @void
        }
        "#,
    )))
    .build_document_sync()
    .expect("federated schema with @void should compile");

    let printed = meridias_beacon::federation::FederationPrinter::print(&built.valid_schema);
    assert!(
        !printed.contains("@void"),
        "printed SDL should strip @void: {printed}"
    );
    assert!(
        printed.contains("enum Void"),
        "printed SDL should retain referenced enum Void: {printed}"
    );
    assert!(
        printed.contains("ping: Void!"),
        "printed SDL should keep rewritten return type: {printed}"
    );
}

#[tokio::test]
async fn introspection_reports_void_enum_and_non_null_return_type() {
    let registry = MeridiasBeaconRegistry::default();
    let schema = ExecutableSchema::from_sdl(
        r#"
        type Query {
            noop: _ @void
        }
        "#,
        &registry,
    )
    .expect("schema should compile");

    let resp = execute_query(
        &schema,
        r#"{
            __type(name: "Void") {
                kind
                name
                enumValues { name }
            }
            __schema {
                queryType {
                    fields {
                        name
                        type {
                            kind
                            ofType { kind name }
                        }
                    }
                }
            }
        }"#,
        None,
        None,
        false,
    )
    .await;

    assert!(resp.errors.is_empty(), "unexpected errors: {:?}", resp.errors);
    let data = resp.data.unwrap();
    assert_eq!(data["__type"]["kind"], json!("ENUM"));
    assert_eq!(data["__type"]["name"], json!("Void"));
    assert_eq!(data["__type"]["enumValues"], json!([{ "name": "VOID" }]));
    assert_eq!(
        data["__schema"]["queryType"]["fields"][0]["type"],
        json!({ "kind": "NON_NULL", "ofType": { "kind": "ENUM", "name": "Void" } })
    );
}
