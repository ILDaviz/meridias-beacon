//! Fase 3 end-to-end execution tests covering scalars, enums, `@interface`/`@union`,
//! `@field`/`@namespace`/`@namespaced`, `@method`, `@event`, `@hide`/`@show`,
//! `@deprecated` + `DetectDeprecatedUsage`, `ClientDirective`, all 11 arg directives,
//! HTTP multipart `@upload`, and Fase 3 `SchemaValidator` rules.

use std::any::Any;
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use laravel::Application;
use laravel::testing::MakesHttpRequests;
use meridias_beacon::ast::DocumentAST;
use meridias_beacon::config::NamespacesConfig;
use meridias_beacon::directives::contracts::{Directive, TypeResolver};
use meridias_beacon::directives::types::{ClientDirectiveLocation, DeprecatedKind};
use meridias_beacon::error::{MeridiasBeaconError, Result};
use meridias_beacon::execution::{
    ArgumentSet, ExecutableSchema, GraphQLContext, GraphQLObject, ResolvedValue,
    UserGraphQLContext, ExecutionRequest, execute_query, execute_query_with_context,
};
use meridias_beacon::provider::MeridiasBeaconServiceProvider;
use meridias_beacon::scalars::GraphQLScalar;
use meridias_beacon::schema::SchemaValidator;
use serde_json::{Map as JsonMap, Value as JsonValue, json};

fn temp_dir(label: &str) -> std::path::PathBuf {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let dir = std::env::temp_dir().join(format!("lighthouse_p3_{label}_{}_{nanos}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

#[derive(Debug)]
struct UpperCodeScalar;

impl GraphQLScalar for UpperCodeScalar {
    fn name(&self) -> &str {
        "UpperCode"
    }

    fn serialize(&self, value: &ResolvedValue) -> Result<JsonValue> {
        match value.into_scalar_json() {
            JsonValue::Null => Ok(JsonValue::Null),
            JsonValue::String(s) => Ok(JsonValue::String(s.to_uppercase())),
            other => Err(MeridiasBeaconError::Execution(format!(
                "UpperCode cannot serialize `{other}`"
            ))),
        }
    }

    fn parse_value(&self, value: &JsonValue) -> Result<JsonValue> {
        match value {
            JsonValue::String(s) if !s.trim().is_empty() => {
                Ok(JsonValue::String(s.trim().to_uppercase()))
            }
            other => Err(MeridiasBeaconError::Execution(format!(
                "UpperCode expects non-empty string, got `{other}`"
            ))),
        }
    }
}

#[derive(Debug)]
struct AccountObject {
    id: i64,
    handle: String,
}

impl GraphQLObject for AccountObject {
    fn type_name(&self) -> &str {
        "Account"
    }

    fn resolve_field(&self, field_name: &str) -> Result<Option<ResolvedValue>> {
        match field_name {
            "id" => Ok(Some(ResolvedValue::from(self.id))),
            "handle" => Ok(Some(ResolvedValue::from(self.handle.clone()))),
            _ => Ok(None),
        }
    }

    fn as_any(&self) -> &dyn Any {
        self
    }

    fn call_method(
        &self,
        method_name: &str,
        args: &ArgumentSet,
        ctx: &dyn GraphQLContext,
    ) -> Result<Option<ResolvedValue>> {
        match method_name {
            "display_label" => {
                let prefix = args
                    .get("prefix")
                    .and_then(|a| a.value.as_str())
                    .unwrap_or("@");
                let viewer = ctx.user_id().unwrap_or("anon");
                Ok(Some(ResolvedValue::from(format!(
                    "{prefix}{} (viewer:{viewer})",
                    self.handle
                ))))
            }
            _ => Ok(None),
        }
    }
}

#[derive(Debug)]
struct MediaTypeResolver;

impl Directive for MediaTypeResolver {
    fn name(&self) -> &str {
        "mediaResolver"
    }

    fn definition(&self) -> &str {
        ""
    }
}

#[async_trait]
impl TypeResolver for MediaTypeResolver {
    async fn resolve_type(
        &self,
        value: &ResolvedValue,
        _type_name: &str,
    ) -> Result<Option<String>> {
        if let ResolvedValue::Map(map) = value
            && let Some(ResolvedValue::Scalar(JsonValue::String(kind))) = map.get("kind")
        {
            return match kind.as_str() {
                "video" => Ok(Some("Video".to_owned())),
                "photo" => Ok(Some("Photo".to_owned())),
                _ => Ok(None),
            };
        }
        Ok(None)
    }
}

#[laravel::test]
async fn scalars_dates_and_enums_coerce_inputs_and_serialize_outputs() {
    let sdl = r#"
        scalar UpperCode @scalar(class: "UpperCodeScalar")

        enum PublishStatus {
            DRAFT @enum(value: "draft_state")
            PUBLISHED @enum(value: "published_state")
        }

        type EventItem {
            code: UpperCode!
            on_date: Date!
            at_dt: DateTime!
            at_tz: DateTimeTz!
            at_utc: DateTimeUtc!
            status: PublishStatus!
        }

        type Query {
            echoEvent(
                code: UpperCode!
                on_date: Date!
                at_dt: DateTime!
                at_tz: DateTimeTz!
                at_utc: DateTimeUtc!
                status: PublishStatus!
            ): EventItem!
        }
    "#;

    let mut schema = ExecutableSchema::parse(sdl).expect("valid SDL");
    schema.register_scalar_under("UpperCodeScalar", Arc::new(UpperCodeScalar));
    schema.register_resolver("Query.echoEvent", |_root, info| async move {
        // Confirm enum was mapped to internal `@enum(value: ...)` string and UpperCode was uppercased.
        assert_eq!(info.args["code"], json!("ABC-1"));
        assert_eq!(info.args["status"], json!("published_state"));
        Ok(ResolvedValue::from_json(json!({
            "code": "xyz-9",
            "on_date": info.args["on_date"],
            "at_dt": info.args["at_dt"],
            "at_tz": info.args["at_tz"],
            "at_utc": info.args["at_utc"],
            "status": "published_state"
        })))
    });

    let resp = execute_query(
        &schema,
        r#"{
            echoEvent(
                code: "  abc-1  "
                on_date: "2026-12-02"
                at_dt: "2026-12-02 14:30:00"
                at_tz: "2026-12-02T14:30:00+01:00"
                at_utc: "2026-12-02T13:30:00.000Z"
                status: PUBLISHED
            ) {
                code
                on_date
                at_dt
                at_tz
                at_utc
                status
            }
        }"#,
        None,
        None,
        true,
    )
    .await;

    assert!(resp.errors.is_empty(), "{:?}", resp.errors);
    assert_eq!(
        resp.data,
        Some(json!({
            "echoEvent": {
                "code": "XYZ-9",
                "on_date": "2026-12-02",
                "at_dt": "2026-12-02 14:30:00",
                "at_tz": "2026-12-02T14:30:00+01:00",
                "at_utc": "2026-12-02T13:30:00Z",
                "status": "PUBLISHED"
            }
        }))
    );

    let bad_date = execute_query(
        &schema,
        r#"{
            echoEvent(
                code: "a"
                on_date: "not-a-date"
                at_dt: "2026-12-02 14:30:00"
                at_tz: "2026-12-02T14:30:00+01:00"
                at_utc: "2026-12-02T13:30:00.000Z"
                status: DRAFT
            ) { code }
        }"#,
        None,
        None,
        false,
    )
    .await;
    assert_eq!(bad_date.errors.len(), 1);
}

#[laravel::test]
async fn interface_union_type_resolvers_method_event_and_namespaces_work_end_to_end() {
    let sdl = r#"
        interface Media @interface(resolveType: "resolveMedia") {
            id: ID!
        }

        type Video implements Media {
            id: ID!
            duration: Int!
        }

        type Photo implements Media {
            id: ID!
            width: Int!
        }

        union SearchItem @union(resolveType: "resolveMedia") = Video | Photo

        type Account {
            id: Int!
            handle: String!
            label(prefix: String): String! @method(name: "display_label")
        }

        type Query @namespace(field: "App::Queries") {
            mediaFeed: [Media!]! @field(resolver: "MediaFeed")
            searchUnion: [SearchItem!]! @namespaced @field(resolver: "SearchUnion")
            account: Account! @event(dispatch: "account.viewed")
        }
    "#;

    let mut schema = ExecutableSchema::parse(sdl).expect("valid SDL");
    schema.register_type_resolver("resolveMedia", Arc::new(MediaTypeResolver));

    let ns = NamespacesConfig {
        queries: vec!["Custom::Search".to_owned()],
        ..Default::default()
    };
    schema.set_namespaces(ns);

    schema.register_resolver("App::Queries::MediaFeed", |_root, _info| async {
        Ok(ResolvedValue::from_json(json!([
            { "kind": "video", "id": "v1", "duration": 90 },
            { "kind": "photo", "id": "p1", "width": 1920 }
        ])))
    });
    schema.register_resolver("Custom::Search::SearchUnion", |_root, _info| async {
        Ok(ResolvedValue::from_json(json!([
            { "kind": "photo", "id": "p2", "width": 800 }
        ])))
    });
    schema.register_resolver("Query.account", |_root, _info| async {
        Ok(ResolvedValue::Object(Arc::new(AccountObject {
            id: 7,
            handle: "taylor".to_owned(),
        })))
    });

    let events_fired = Arc::new(Mutex::new(Vec::<String>::new()));
    let events_clone = Arc::clone(&events_fired);
    schema.register_event_dispatcher("account.viewed", move |val, _args| {
        let log = Arc::clone(&events_clone);
        async move {
            if let ResolvedValue::Object(obj) = val {
                log.lock().expect("lock").push(obj.type_name().to_owned());
            }
            Ok(())
        }
    });

    let ctx = Arc::new(UserGraphQLContext::new().with_user_id("u-1"));
    let resp = execute_query_with_context(
        &schema,
        &ExecutionRequest::new(
            r#"{
                mediaFeed {
                    __typename
                    id
                    ... on Video { duration }
                    ... on Photo { width }
                }
                searchUnion {
                    __typename
                    ... on Photo { id width }
                }
                account {
                    id
                    label(prefix: "~")
                }
            }"#,
        ),
        ctx,
        true,
    )
    .await;

    assert!(resp.errors.is_empty(), "{:?}", resp.errors);
    assert_eq!(
        resp.data,
        Some(json!({
            "mediaFeed": [
                { "__typename": "Video", "id": "v1", "duration": 90 },
                { "__typename": "Photo", "id": "p1", "width": 1920 }
            ],
            "searchUnion": [
                { "__typename": "Photo", "id": "p2", "width": 800 }
            ],
            "account": {
                "id": 7,
                "label": "~taylor (viewer:u-1)"
            }
        }))
    );
    assert_eq!(*events_fired.lock().expect("lock"), vec!["Account"]);
}

#[laravel::test]
async fn hide_show_deprecated_tracking_and_client_directives_work() {
    let sdl = r#"
        directive @clientTag(label: String!) on FIELD

        enum LegacyMode {
            FAST
            SLOW @deprecated(reason: "Use FAST")
        }

        input SearchFilter {
            q: String
            oldFlag: Boolean @deprecated(reason: "Removed soon")
        }

        type Query {
            publicField: String!
            localOnly: String! @show(env: ["local"])
            prodHidden: String! @hide(env: ["production"])
            legacy(
                oldArg: String @deprecated(reason: "Use newArg")
                mode: LegacyMode
                filter: SearchFilter
            ): String! @deprecated(reason: "Use v2")
        }
    "#;

    let mut prod_schema = ExecutableSchema::parse(sdl).expect("valid SDL");
    prod_schema.set_app_env("production");
    prod_schema.register_resolver("Query.publicField", |_root, info| async move {
        assert_eq!(info.client_directives.len(), 1);
        assert_eq!(info.client_directives[0].name, "clientTag");
        assert_eq!(
            info.client_directives[0].location,
            ClientDirectiveLocation::Field
        );
        assert_eq!(
            info.client_directives[0].arguments.get("label"),
            Some(&json!("tracked"))
        );
        Ok(ResolvedValue::from("ok"))
    });
    prod_schema.register_resolver("Query.legacy", |_root, _info| async {
        Ok(ResolvedValue::from("legacy_ok"))
    });

    // Introspection in `production` hides both `localOnly` (`@show(env: ["local"])`) and `prodHidden` (`@hide(env: ["production"])`).
    let intro = execute_query(
        &prod_schema,
        r#"{ __type(name: "Query") { fields { name } } }"#,
        None,
        None,
        true,
    )
    .await;
    assert!(intro.errors.is_empty(), "{:?}", intro.errors);
    let intro_data = intro.data.expect("data");
    let names: Vec<&str> = intro_data["__type"]["fields"]
        .as_array()
        .expect("fields")
        .iter()
        .filter_map(|f| f["name"].as_str())
        .collect();
    assert!(names.contains(&"publicField"));
    assert!(!names.contains(&"localOnly"));
    assert!(!names.contains(&"prodHidden"));

    // Executing a hidden field in production returns an error.
    let hidden_exec = execute_query(&prod_schema, "{ localOnly }", None, None, true).await;
    assert_eq!(hidden_exec.errors.len(), 1);

    // Executing deprecated field/arg/inputField/enumValue records all 4 DeprecatedKind entries,
    // and `ClientDirective` on executable field is passed into `ResolveInfo`.
    let dep_exec = execute_query(
        &prod_schema,
        r#"{
            publicField @clientTag(label: "tracked")
            legacy(oldArg: "x", mode: SLOW, filter: { q: "hi", oldFlag: true })
        }"#,
        None,
        None,
        true,
    )
    .await;
    assert!(dep_exec.errors.is_empty(), "{:?}", dep_exec.errors);

    let usages = prod_schema.deprecated_usage().usages();
    assert!(usages.iter().any(|u| u.kind == DeprecatedKind::Field && u.coordinate == "Query.legacy"));
    assert!(usages.iter().any(|u| u.kind == DeprecatedKind::Argument && u.coordinate == "Query.legacy(oldArg:)"));
    assert!(usages.iter().any(|u| u.kind == DeprecatedKind::EnumValue && u.coordinate == "LegacyMode.SLOW"));
    assert!(usages.iter().any(|u| u.kind == DeprecatedKind::InputField && u.coordinate == "SearchFilter.oldFlag"));
}

fn app_with_all_11_arg_directives_and_upload() -> Application {
    let upload_root = temp_dir("http_upload");
    let sdl = r#"
        input AddressInput {
            city: String! @trim
            zip: String @drop
        }

        input RegisterInput {
            firstName: String! @trim @sanitize(mode: "lowercase")
            password: String! @hash
            nickname: String @convertEmptyStringsToNull
            bio: String @sanitize(mode: "strip_tags")
            emailAddress: String! @rename(attribute: "email")
            address: AddressInput! @spread
            secretToken: String @drop
            tag: String @nest(into: "meta")
        }

        type Mutation {
            register(
                input: RegisterInput! @spread
                extraDrop: String @drop
            ): String!
                @inject(context: "user_id", name: "actor_id")
                @renameArgs(map: "actor_id:created_by")
                @dropArgs(names: ["ignoredArg"])
            ignoredArgTest(keep: String!, ignoredArg: String): String!
                @dropArgs(names: ["ignoredArg"])
            uploadAvatar(file: Upload! @upload(path: "avatars")): String!
            inspectUpload(file: Upload!): String!
        }

        type Query {
            ping: String!
        }
    "#;

    let captured_args: Arc<Mutex<Option<BTreeMap<String, JsonValue>>>> =
        Arc::new(Mutex::new(None));
    let captured_clone = Arc::clone(&captured_args);

    Application::configure()
        .for_testing(env!("CARGO_MANIFEST_DIR"))
        .with_providers(|providers| {
            providers.add(
                MeridiasBeaconServiceProvider::new()
                    .schema_sdl(sdl)
                    .upload_local_root(upload_root)
                    .register_resolver("Mutation.register", move |args| {
                        let slot = Arc::clone(&captured_clone);
                        async move {
                            if let JsonValue::Object(map) = &args {
                                *slot.lock().expect("lock") =
                                    Some(map.iter().map(|(k, v)| (k.clone(), v.clone())).collect());
                            }
                            Ok(json!(args.to_string()))
                        }
                    })
                    .register_resolver("Mutation.ignoredArgTest", |args| async move {
                        Ok(json!(args.to_string()))
                    })
                    .register_resolver("Mutation.uploadAvatar", |args| async move {
                        Ok(json!(args["file"]))
                    })
                    .register_resolver("Mutation.inspectUpload", |args| async move {
                        let name = args["file"]["filename"].as_str().unwrap_or_default();
                        let size = args["file"]["size"].as_u64().unwrap_or(0);
                        Ok(json!(format!("{name}:{size}")))
                    }),
            );
        })
        .create()
}

#[laravel::test(app = app_with_all_11_arg_directives_and_upload)]
async fn all_11_arg_directives_and_http_multipart_upload_work_end_to_end(app: Application) {
    // 1. Test all 11 arg directives including @hash (via laravel::hash::make) and @inject
    let resp = app
        .post("/graphql")
        .json(json!({
            "query": r#"
                mutation {
                    register(
                        input: {
                            firstName: "  TAYLOR  "
                            password: "secret-password"
                            nickname: ""
                            bio: "<b>Rust</b> dev"
                            emailAddress: "taylor@laravel.com"
                            address: { city: "  Chicago  ", zip: "60601" }
                            secretToken: "must-be-dropped"
                            tag: "core"
                        }
                        extraDrop: "gone"
                    )
                    ignoredArgTest(keep: "yes", ignoredArg: "no")
                }
            "#
        }))
        .await;
    resp.assert_ok();
    let body = resp.json();
    assert!(body.get("errors").is_none(), "unexpected errors: {body:?}");

    let register_json: JsonMap<String, JsonValue> = serde_json::from_str(
        body["data"]["register"]
            .as_str()
            .expect("register JSON string"),
    )
    .expect("parse register json");

    assert_eq!(register_json["firstName"], json!("taylor"));
    assert_eq!(register_json["nickname"], JsonValue::Null);
    assert_eq!(register_json["bio"], json!("Rust dev"));
    assert_eq!(register_json["email"], json!("taylor@laravel.com"));
    assert!(!register_json.contains_key("emailAddress"));
    assert_eq!(register_json["city"], json!("Chicago"));
    assert!(!register_json.contains_key("zip"));
    assert!(!register_json.contains_key("secretToken"));
    assert!(!register_json.contains_key("extraDrop"));
    assert_eq!(register_json["meta"], json!({ "tag": "core" }));
    assert!(register_json.contains_key("created_by"));

    let hashed_pw = register_json["password"].as_str().expect("hashed pw");
    assert_ne!(hashed_pw, "secret-password");
    assert!(hashed_pw.starts_with("$2"), "expected bcrypt hash: {hashed_pw}");

    let ignored_json: JsonMap<String, JsonValue> = serde_json::from_str(
        body["data"]["ignoredArgTest"]
            .as_str()
            .expect("ignoredArgTest JSON string"),
    )
    .expect("parse ignored json");
    assert_eq!(ignored_json.get("keep"), Some(&json!("yes")));
    assert!(!ignored_json.contains_key("ignoredArg"));

    // 2. Test HTTP multipart/form-data `@upload` storing file to local root
    let form = reqwest_free_multipart_body(
        r#"{"query":"mutation($file: Upload!) { uploadAvatar(file: $file) }","variables":{"file":null}}"#,
        r#"{"0":["variables.file"]}"#,
        "0",
        "avatar.png",
        "image/png",
        b"PNGDATA",
    );
    let upload_resp = app
        .post("/graphql")
        .header("content-type", form.content_type)
        .body(form.body)
        .await;
    upload_resp.assert_ok();
    let upload_body = upload_resp.json();
    assert!(
        upload_body.get("errors").is_none(),
        "unexpected upload errors: {upload_body:?}"
    );
    let stored_path = upload_body["data"]["uploadAvatar"]
        .as_str()
        .expect("stored path");
    assert!(stored_path.starts_with("avatars/upload_"));
    assert!(stored_path.ends_with(".png"));

    // 3. Test HTTP multipart/form-data raw `Upload` scalar hydration without `@upload`
    let inspect_form = reqwest_free_multipart_body(
        r#"{"query":"mutation($file: Upload!) { inspectUpload(file: $file) }","variables":{"file":null}}"#,
        r#"{"0":["variables.file"]}"#,
        "0",
        "doc.txt",
        "text/plain",
        b"hello!",
    );
    let inspect_resp = app
        .post("/graphql")
        .header("content-type", inspect_form.content_type)
        .body(inspect_form.body)
        .await;
    inspect_resp.assert_ok();
    let inspect_body = inspect_resp.json();
    assert!(
        inspect_body.get("errors").is_none(),
        "unexpected inspect errors: {inspect_body:?}"
    );
    assert_eq!(inspect_body["data"]["inspectUpload"], json!("doc.txt:6"));
}

#[laravel::test]
fn schema_validator_validates_fase3_directive_arguments() {
    let validator = SchemaValidator::new();

    let bad_sanitize = DocumentAST::from_sdl(
        r#"
        type Query {
            search(q: String @sanitize(mode: "unknown_mode")): String
        }
    "#,
    )
    .expect("parses");
    assert!(matches!(
        validator.validate(&bad_sanitize),
        Err(MeridiasBeaconError::Directive(_))
    ));

    let bad_method = DocumentAST::from_sdl(
        r#"
        type Query {
            label: String @method(name: " ")
        }
    "#,
    )
    .expect("parses");
    assert!(matches!(
        validator.validate(&bad_method),
        Err(MeridiasBeaconError::Directive(_))
    ));
}

struct RawMultipart {
    content_type: String,
    body: Vec<u8>,
}

fn reqwest_free_multipart_body(
    operations: &str,
    map: &str,
    file_field: &str,
    filename: &str,
    mime: &str,
    bytes: &[u8],
) -> RawMultipart {
    let boundary = "----LighthousePhase3Boundary";
    let mut body = Vec::new();
    body.extend_from_slice(
        format!(
            "--{boundary}\r\nContent-Disposition: form-data; name=\"operations\"\r\n\r\n{operations}\r\n"
        )
        .as_bytes(),
    );
    body.extend_from_slice(
        format!(
            "--{boundary}\r\nContent-Disposition: form-data; name=\"map\"\r\n\r\n{map}\r\n"
        )
        .as_bytes(),
    );
    body.extend_from_slice(
        format!(
            "--{boundary}\r\nContent-Disposition: form-data; name=\"{file_field}\"; filename=\"{filename}\"\r\nContent-Type: {mime}\r\n\r\n"
        )
        .as_bytes(),
    );
    body.extend_from_slice(bytes);
    body.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());
    RawMultipart {
        content_type: format!("multipart/form-data; boundary={boundary}"),
        body,
    }
}
