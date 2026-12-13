//! Fase 9 end-to-end HTTP integration tests covering:
//! - `@guard` (type & field, custom guards, `AuthenticationErrorHandler` extensions)
//! - `@auth` (returning authenticated user or `null`)
//! - `@whereAuth` (direct `column = user_id` & `relation` HAS filter across `@all`, `@find`,
//!   `@first`, `@count`, `@aggregate`, `@paginate`)
//! - All 6 `@can*` directives (`@can`, `@canFind`, `@canModel`, `@canQuery`, `@canResolved`,
//!   `@canRoot`) backed by real `#[policy]` + `#[meridias_beacon::policy]` + `Access::allow`/`deny`
//! - `QueryCache` document caching + `@cache(maxAge, private, tags)` + `@cacheKey` + `@clearCache`
//! - Per-request HTTP `Cache-Control` headers on `POST /graphql` & `GET /graphql` (`@cacheControl`,
//!   `min maxAge`, `PUBLIC -> PRIVATE` narrowing on `@guard`/`@auth`/`@cache(private: true)`,
//!   `inheritMaxAge`, `maxAge: 0 -> no-cache`)
//! - `SchemaValidator` Fase 9 directive rules & `--no-default-features` compatibility.

use std::any::Any;
use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use laravel::Application;
use laravel::auth::{Access, policy as laravel_policy};
use meridias_beacon::ast::DocumentAST;
use meridias_beacon::auth::AuthenticatedUser;
use meridias_beacon::cache::QueryCache;
use meridias_beacon::config::QueryCacheConfig;
use meridias_beacon::error::MeridiasBeaconError;
use meridias_beacon::execution::{GraphQLObject, ResolvedValue};
use meridias_beacon::provider::MeridiasBeaconServiceProvider;
use meridias_beacon::schema::SchemaValidator;
use meridias_beacon::testing::{GraphQLTestResponseExt, MakesGraphQLRequests, MockResolverService};
use serde_json::{Value as JsonValue, json};

#[derive(Debug, Clone)]
struct NonDbUser {
    id: i64,
    name: String,
    is_admin: bool,
    is_editor: bool,
}

impl GraphQLObject for NonDbUser {
    fn type_name(&self) -> &str {
        "NonDbUser"
    }

    fn resolve_field(&self, field_name: &str) -> meridias_beacon::Result<Option<ResolvedValue>> {
        match field_name {
            "id" => Ok(Some(ResolvedValue::from_json(json!(self.id.to_string())))),
            "name" => Ok(Some(ResolvedValue::from_json(json!(self.name)))),
            "is_admin" => Ok(Some(ResolvedValue::from_json(json!(self.is_admin)))),
            "is_editor" => Ok(Some(ResolvedValue::from_json(json!(self.is_editor)))),
            _ => Ok(None),
        }
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}

#[derive(Debug, Clone)]
struct NonDbDoc {
    id: i64,
    owner_id: i64,
    title: String,
    secret_note: String,
    restricted: bool,
}

impl GraphQLObject for NonDbDoc {
    fn type_name(&self) -> &str {
        "NonDbDoc"
    }

    fn resolve_field(&self, field_name: &str) -> meridias_beacon::Result<Option<ResolvedValue>> {
        match field_name {
            "id" => Ok(Some(ResolvedValue::from_json(json!(self.id.to_string())))),
            "owner_id" => Ok(Some(ResolvedValue::from_json(json!(self.owner_id)))),
            "title" => Ok(Some(ResolvedValue::from_json(json!(self.title)))),
            "secret_note" => Ok(Some(ResolvedValue::from_json(json!(self.secret_note)))),
            "restricted" => Ok(Some(ResolvedValue::from_json(json!(self.restricted)))),
            _ => Ok(None),
        }
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}

struct NonDbDocPolicy;

#[meridias_beacon::policy]
#[laravel_policy]
impl NonDbDocPolicy {
    pub fn before(user: &NonDbUser) -> Option<bool> {
        user.is_admin.then_some(true)
    }

    pub fn create(user: &NonDbUser) -> Access {
        if user.is_editor {
            Access::allow()
        } else {
            Access::deny("Editors only.")
        }
    }

    pub fn view(user: &NonDbUser, doc: &NonDbDoc) -> Access {
        if !doc.restricted || doc.owner_id == user.id {
            Access::allow()
        } else {
            Access::deny("Restricted document.")
        }
    }

    pub fn read_secret(user: &NonDbUser, doc: &NonDbDoc) -> Access {
        if doc.owner_id == user.id {
            Access::allow()
        } else {
            Access::deny("Only the owner may view secret_note.")
        }
    }
}

#[test]
fn schema_validator_validates_fase9_directives_and_rejects_invalid_usages() {
    let valid_sdl = r#"
        type User @guard(with: ["web"]) @cacheControl(maxAge: 60, scope: PRIVATE) {
            id: ID! @cacheKey
            name: String! @cacheControl(inheritMaxAge: true)
            email: String @canRoot(ability: "viewEmail", model: "User")
        }

        type Post @cacheControl(maxAge: 120, scope: PUBLIC) {
            id: ID! @cacheKey
            title: String!
            comments: [String!]! @cache(maxAge: 30, private: true, tags: ["comments"])
        }

        type Query {
            me: User @auth
            publicFeed: [Post!]! @cache(maxAge: 60) @cacheControl(maxAge: 45, scope: PUBLIC)
            myPosts: [Post!]! @guard @whereAuth(column: "author_id") @canModel(ability: "viewAny", model: "Post")
            post(id: ID!): Post @canFind(ability: "view", find: "id", model: "Post") @canResolved(ability: "read", model: "Post")
            filtered: [Post!]! @canQuery(ability: "visible", model: "Post")
            checked: Boolean! @can(ability: "check", model: "Post", injectArgs: true)
        }

        type Mutation {
            updatePost(id: ID!, title: String!): Post
                @clearCache(type: "Post", idSource: { argument: "id" })
                @clearCache(type: "Query", field: "publicFeed", tags: ["feed"])
        }
    "#;

    let doc = DocumentAST::from_sdl(valid_sdl).expect("valid Fase 9 SDL");
    SchemaValidator::new()
        .validate(&doc)
        .expect("valid Fase 9 SDL passes SchemaValidator");

    let invalid_cases = [
        (
            "empty @guard(with: [])",
            r#"type Query { ping: String! @guard(with: []) }"#,
        ),
        (
            "empty @auth(guard: \"\")",
            r#"type Query { ping: String @auth(guard: "") }"#,
        ),
        (
            "empty @whereAuth(column: \"\")",
            r#"type Query { ping: String @whereAuth(column: "") }"#,
        ),
        (
            "empty @can(ability: \"\")",
            r#"type Query { ping: String @can(ability: "") }"#,
        ),
        (
            "empty @canModel(ability: \"\")",
            r#"type Query { ping: String @canModel(ability: "") }"#,
        ),
        (
            "negative @cache(maxAge: -1)",
            r#"type Query { ping: String @cache(maxAge: -1) }"#,
        ),
        (
            "@cacheKey on list field",
            r#"type Query { ids: [ID!]! @cacheKey }"#,
        ),
        (
            "@cacheKey on object field",
            r#"type User { id: ID! } type Query { user: User! @cacheKey }"#,
        ),
        (
            "empty @clearCache(type: \"\")",
            r#"type Query { ping: String } type Mutation { reset: Boolean! @clearCache(type: "") }"#,
        ),
        (
            "both argument and field in @clearCache(idSource)",
            r#"type Query { ping: String } type Mutation { reset(id: ID!): Boolean! @clearCache(type: "Post", idSource: { argument: "id", field: "id" }) }"#,
        ),
        (
            "negative @cacheControl(maxAge: -5)",
            r#"type Query { ping: String @cacheControl(maxAge: -5) }"#,
        ),
    ];

    for (label, bad_sdl) in invalid_cases {
        let doc = DocumentAST::from_sdl(bad_sdl).expect("parses as SDL before custom validation");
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

fn non_db_app(hits: Arc<AtomicUsize>) -> Application {
    let sdl = r#"
        type NonDbUser {
            id: ID! @cacheKey
            name: String!
            cachedTagline(prefix: String!): String! @cache(maxAge: 60)
        }

        type NonDbDoc @cacheControl(maxAge: 90, scope: PUBLIC) {
            id: ID! @cacheKey
            title: String!
            secret_note: String! @canRoot(ability: "read_secret", model: "NonDbDoc")
        }

        type SecretBox @guard {
            banner: String!
        }

        type Query {
            me: NonDbUser @auth @cacheControl(maxAge: 120, scope: PUBLIC)
            protectedPing: String! @guard
            apiPing: String! @guard(with: ["api"])
            secretBox: SecretBox!
            doc(id: ID!, restricted: Boolean = false): NonDbDoc @mock(key: "doc") @canResolved(ability: "view", model: "NonDbDoc")
            createAllowed: Boolean! @canModel(ability: "create", model: "NonDbDoc")
            publicInfo: String! @cache(maxAge: 60) @cacheControl(maxAge: 60, scope: PUBLIC)
            privateNote: String! @guard @cache(maxAge: 60, private: true)
            zeroAge: String! @cacheControl(maxAge: 0, scope: PUBLIC)
            whereAuthCheck: String @whereAuth
            canFindCheck(id: ID!): NonDbDoc @canFind(ability: "view", find: "id", model: "NonDbDoc")
        }

        type Mutation {
            bumpNote(userId: ID!): Boolean!
                @clearCache(type: "Query", field: "publicInfo")
                @clearCache(type: "NonDbUser", idSource: { argument: "userId" })
        }
    "#;

    let mut users: BTreeMap<String, NonDbUser> = BTreeMap::new();
    users.insert(
        "tok-admin".to_owned(),
        NonDbUser {
            id: 1,
            name: "Alice".to_owned(),
            is_admin: true,
            is_editor: false,
        },
    );
    users.insert(
        "tok-editor".to_owned(),
        NonDbUser {
            id: 2,
            name: "Bob".to_owned(),
            is_admin: false,
            is_editor: true,
        },
    );
    users.insert(
        "tok-viewer".to_owned(),
        NonDbUser {
            id: 3,
            name: "Carol".to_owned(),
            is_admin: false,
            is_editor: false,
        },
    );
    let users_for_bearer = Arc::new(users);
    let hits_pub = Arc::clone(&hits);
    let hits_priv = Arc::clone(&hits);
    let hits_tagline = Arc::clone(&hits);

    let mocks = MockResolverService::new();
    mocks.register("doc", |fv| async move {
        let id: i64 = fv
            .args
            .get("id")
            .and_then(JsonValue::as_str)
            .and_then(|s| s.parse().ok())
            .unwrap_or(1);
        let restricted = fv
            .args
            .get("restricted")
            .and_then(JsonValue::as_bool)
            .unwrap_or(false);
        let doc = NonDbDoc {
            id,
            owner_id: 2,
            title: format!("Doc #{id}"),
            secret_note: "Owner eyes only".to_owned(),
            restricted,
        };
        Ok(ResolvedValue::Object(Arc::new(doc)))
    });

    Application::configure()
        .for_testing(env!("CARGO_MANIFEST_DIR"))
        .with_envs([("BEACON_DEBUG", "1")])
        .with_providers(move |providers| {
            let users_g = Arc::clone(&users_for_bearer);
            let hits_pub = Arc::clone(&hits_pub);
            let hits_priv = Arc::clone(&hits_priv);
            let hits_tagline = Arc::clone(&hits_tagline);

            let provider = MeridiasBeaconServiceProvider::new()
                .schema_sdl(sdl)
                .guards(vec!["bearer".to_owned()])
                .with_mocks(mocks.clone())
                .with_query_cache(QueryCache::new(QueryCacheConfig {
                    enable: true,
                    store: None,
                    ttl: Some(120),
                    ..Default::default()
                }))
                .register_guard_fn("bearer", move |ctx| {
                    let users_g = Arc::clone(&users_g);
                    let token = ctx
                        .request_headers()
                        .and_then(|h| h.get("authorization"))
                        .and_then(|v| v.to_str().ok())
                        .and_then(|s| s.strip_prefix("Bearer "))
                        .map(str::to_owned);
                    Box::pin(async move {
                        Ok(token
                            .and_then(|t| users_g.get(&t).cloned())
                            .map(|u| AuthenticatedUser::from_object(u.id.to_string(), "bearer", u)))
                    })
                })
                .register_guard_fn("api", |ctx| {
                    let api_uid = ctx
                        .request_headers()
                        .and_then(|h| h.get("x-api-user"))
                        .and_then(|v| v.to_str().ok())
                        .map(str::to_owned);
                    Box::pin(async move {
                        Ok(api_uid.map(|uid| {
                            let u = NonDbUser {
                                id: uid.parse().unwrap_or(99),
                                name: format!("Api#{uid}"),
                                is_admin: false,
                                is_editor: false,
                            };
                            AuthenticatedUser::from_object(uid, "api", u)
                        }))
                    })
                })
                .register_resolver("Query.protectedPing", |_| async { Ok(json!("pong-protected")) })
                .register_resolver("Query.apiPing", |_| async { Ok(json!("pong-api")) })
                .register_resolver("Query.secretBox", |_| async {
                    Ok(json!({ "banner": "top-secret" }))
                })
                .register_resolver("Query.createAllowed", |_| async { Ok(json!(true)) })
                .register_resolver("Query.publicInfo", move |_| {
                    let c = hits_pub.fetch_add(1, Ordering::SeqCst) + 1;
                    async move { Ok(json!(format!("public-v{c}"))) }
                })
                .register_resolver("Query.privateNote", move |_| {
                    let c = hits_priv.fetch_add(1, Ordering::SeqCst) + 1;
                    async move { Ok(json!(format!("note-v{c}"))) }
                })
                .register_resolver("NonDbUser.cachedTagline", move |args| {
                    let c = hits_tagline.fetch_add(1, Ordering::SeqCst) + 1;
                    let prefix = args
                        .get("prefix")
                        .and_then(JsonValue::as_str)
                        .unwrap_or("")
                        .to_owned();
                    async move { Ok(json!(format!("{prefix}-tag-{c}"))) }
                })
                .register_resolver("Query.zeroAge", |_| async { Ok(json!("fresh")) })
                .register_resolver("Mutation.bumpNote", |_| async { Ok(json!(true)) });

            providers.add(provider);
        })
        .create()
}

#[laravel::test]
async fn no_db_http_guard_auth_can_model_root_resolved_cache_and_cache_control() {
    let hits = Arc::new(AtomicUsize::new(0));
    let app = non_db_app(Arc::clone(&hits));

    // 1. Guest `@auth` -> null AND narrows `@cacheControl(maxAge: 120, scope: PUBLIC)` -> private!
    let res = app.graphql("{ me { id name } }").await;
    res.assert_graphql_ok()
        .assert_graphql_data_path("me", JsonValue::Null)
        .assert_header("cache-control", "private, max-age=120");

    // 2. Guest `@guard` fails with `authentication` error + `guards` extension & `no-cache, private`
    let unauth = app.graphql("{ protectedPing }").await;
    unauth
        .assert_graphql_error_category("authentication")
        .assert_graphql_error("Unauthenticated")
        .assert_header("cache-control", "no-cache, private");
    let errs = unauth.graphql_errors();
    assert_eq!(errs[0]["extensions"]["guards"], json!(["bearer"]));

    // 3. Object-level `@guard` (`type SecretBox @guard`) blocks guests on fields of SecretBox
    app.graphql("{ secretBox { banner } }")
        .await
        .assert_graphql_error_category("authentication");

    // 4. Bearer auth works on `@guard` & `@auth`, and fails explicit `@guard(with: ["api"])`
    app.graphql("{ me { id name } protectedPing secretBox { banner } }")
        .header("authorization", "Bearer tok-editor")
        .await
        .assert_graphql_ok()
        .assert_graphql_data_path("me.id", "2")
        .assert_graphql_data_path("me.name", "Bob")
        .assert_graphql_data_path("protectedPing", "pong-protected")
        .assert_graphql_data_path("secretBox.banner", "top-secret");

    app.graphql("{ apiPing }")
        .header("authorization", "Bearer tok-editor")
        .await
        .assert_graphql_error_category("authentication");

    app.graphql("{ apiPing }")
        .header("x-api-user", "55")
        .await
        .assert_graphql_ok()
        .assert_graphql_data_path("apiPing", "pong-api");

    // 5. `@canModel`, `@canResolved`, `@canRoot`
    app.graphql("{ createAllowed }")
        .header("authorization", "Bearer tok-viewer")
        .await
        .assert_graphql_error_category("authorization")
        .assert_graphql_error("Editors only.");
    app.graphql("{ createAllowed }")
        .header("authorization", "Bearer tok-editor")
        .await
        .assert_graphql_ok()
        .assert_graphql_data_path("createAllowed", true);
    app.graphql("{ createAllowed }")
        .header("authorization", "Bearer tok-admin")
        .await
        .assert_graphql_ok()
        .assert_graphql_data_path("createAllowed", true);

    // `@canResolved`: viewer cannot read restricted doc owned by Bob (#2)
    app.graphql(r#"{ doc(id: "1", restricted: true) { id title } }"#)
        .header("authorization", "Bearer tok-viewer")
        .await
        .assert_graphql_error_category("authorization")
        .assert_graphql_error("Restricted document.");

    // `@canRoot`: viewer can read non-restricted doc's title, NOT secret_note; owner Bob can read both
    app.graphql(r#"{ doc(id: "1", restricted: false) { id title } }"#)
        .header("authorization", "Bearer tok-viewer")
        .await
        .assert_graphql_ok()
        .assert_graphql_data_path("doc.title", "Doc #1");
    app.graphql(r#"{ doc(id: "1", restricted: false) { id title secret_note } }"#)
        .header("authorization", "Bearer tok-viewer")
        .await
        .assert_graphql_error_category("authorization")
        .assert_graphql_error("Only the owner may view secret_note.");
    app.graphql(r#"{ doc(id: "1", restricted: true) { id title secret_note } }"#)
        .header("authorization", "Bearer tok-editor")
        .await
        .assert_graphql_ok()
        .assert_graphql_data_path("doc.secret_note", "Owner eyes only");

    // 6. `@cache`, `private: true` isolation, `@cacheKey` + `@clearCache`, HTTP Cache-Control
    let before = hits.load(Ordering::SeqCst);
    app.graphql("{ publicInfo }")
        .await
        .assert_graphql_ok()
        .assert_graphql_data_path("publicInfo", format!("public-v{}", before + 1))
        .assert_header("cache-control", "public, max-age=60");
    // Second call hits cache without incrementing resolver counter + keeps Cache-Control header
    app.graphql("{ publicInfo }")
        .await
        .assert_graphql_ok()
        .assert_graphql_data_path("publicInfo", format!("public-v{}", before + 1))
        .assert_header("cache-control", "public, max-age=60");
    assert_eq!(hits.load(Ordering::SeqCst), before + 1);

    // Private cache per user isolation (`tok-editor` vs `tok-viewer`)
    app.graphql("{ privateNote }")
        .header("authorization", "Bearer tok-editor")
        .await
        .assert_graphql_ok()
        .assert_graphql_data_path("privateNote", format!("note-v{}", before + 2))
        .assert_header("cache-control", "no-cache, private");
    app.graphql("{ privateNote }")
        .header("authorization", "Bearer tok-viewer")
        .await
        .assert_graphql_ok()
        .assert_graphql_data_path("privateNote", format!("note-v{}", before + 3));
    // Repeat for Bob hits Bob's isolated entry without incrementing counter
    app.graphql("{ privateNote }")
        .header("authorization", "Bearer tok-editor")
        .await
        .assert_graphql_ok()
        .assert_graphql_data_path("privateNote", format!("note-v{}", before + 2));
    assert_eq!(hits.load(Ordering::SeqCst), before + 3);

    // Nested field `@cache` with `@cacheKey` on `NonDbUser` (`id`)
    app.graphql(r#"{ me { id cachedTagline(prefix: "hi") } }"#)
        .header("authorization", "Bearer tok-editor")
        .await
        .assert_graphql_ok()
        .assert_graphql_data_path("me.cachedTagline", format!("hi-tag-{}", before + 4));
    app.graphql(r#"{ me { id cachedTagline(prefix: "hi") } }"#)
        .header("authorization", "Bearer tok-viewer")
        .await
        .assert_graphql_ok()
        .assert_graphql_data_path("me.cachedTagline", format!("hi-tag-{}", before + 5));

    // Clear ONLY Bob's (`userId: "2"`) `NonDbUser` cache + `Query.publicInfo`, leaving Carol's untouched!
    app.graphql(r#"mutation { bumpNote(userId: "2") }"#)
        .await
        .assert_graphql_ok()
        .assert_header_missing("cache-control");

    app.graphql("{ publicInfo }")
        .await
        .assert_graphql_ok()
        .assert_graphql_data_path("publicInfo", format!("public-v{}", before + 6));
    app.graphql(r#"{ me { id cachedTagline(prefix: "hi") } }"#)
        .header("authorization", "Bearer tok-editor")
        .await
        .assert_graphql_ok()
        .assert_graphql_data_path("me.cachedTagline", format!("hi-tag-{}", before + 7));
    // Carol still gets her cached value (`before + 5`)!
    app.graphql(r#"{ me { id cachedTagline(prefix: "hi") } }"#)
        .header("authorization", "Bearer tok-viewer")
        .await
        .assert_graphql_ok()
        .assert_graphql_data_path("me.cachedTagline", format!("hi-tag-{}", before + 5));

    // 7. `maxAge: 0` emits `no-cache`
    app.graphql("{ zeroAge }")
        .await
        .assert_graphql_ok()
        .assert_header("cache-control", "no-cache");

    // 8. Under `--no-default-features`, DB-only directives return clean feature error messages
    #[cfg(not(feature = "database"))]
    {
        app.graphql("{ whereAuthCheck }")
            .header("authorization", "Bearer tok-editor")
            .await
            .assert_graphql_error("requires the `database` feature");
        app.graphql(r#"{ canFindCheck(id: "1") { id } }"#)
            .header("authorization", "Bearer tok-editor")
            .await
            .assert_graphql_error("requires the `database` feature");
    }
}

#[cfg(feature = "database")]
mod db_tests {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use laravel::Application;
    use laravel::auth::{Access, policy as laravel_policy};
    use laravel::db::{DatabaseManager, col};
    use laravel::model::{BelongsTo, HasMany, create, model};
    use laravel::testing::MakesHttpRequests;
    use meridias_beacon::auth::{AuthenticatedUser, QueryAuthorization};
    use meridias_beacon::cache::QueryCache;
    use meridias_beacon::config::QueryCacheConfig;
    use meridias_beacon::execution::ResolvedValue;
    use meridias_beacon::provider::MeridiasBeaconServiceProvider;
    use meridias_beacon::testing::{GraphQLTestResponseExt, MakesGraphQLRequests, MockResolverService};
    use meridias_beacon::where_conditions::WhereConditionNode;
    use serde_json::{Value as JsonValue, json};

    #[meridias_beacon::model]
    #[model(table = "p9e_users")]
    pub struct P9eUser {
        pub id: i64,
        pub name: String,
        pub email: String,
        pub role: String,
        pub secret_token: String,

        #[has_many(foreign_key = "author_id", local_key = "id")]
        pub posts: HasMany<P9ePost>,
    }

    #[meridias_beacon::model]
    #[model(table = "p9e_posts")]
    pub struct P9ePost {
        pub id: i64,
        pub author_id: i64,
        pub title: String,
        pub body: String,
        pub views: i64,
        pub published: bool,
        pub internal_note: String,

        #[belongs_to(foreign_key = "author_id", owner_key = "id")]
        pub author: BelongsTo<P9eUser>,
    }

    struct P9ePostPolicy;

    #[meridias_beacon::policy(name = "P9ePostPolicy", model = "P9ePost")]
    #[laravel_policy]
    impl P9ePostPolicy {
        pub fn before(user: &P9eUser) -> Option<bool> {
            (user.role == "admin").then_some(true)
        }

        pub fn view_any(user: Option<&P9eUser>) -> Access {
            if user.is_some() {
                Access::allow()
            } else {
                Access::deny("Sign in to view posts.")
            }
        }

        pub fn view(user: &P9eUser, post: &P9ePost) -> Access {
            if post.published || post.author_id == user.id {
                Access::allow()
            } else {
                Access::deny("You may not view another author's draft.")
            }
        }

        pub fn create(user: &P9eUser) -> Access {
            if user.role == "editor" {
                Access::allow()
            } else {
                Access::deny("Only editors may create posts.")
            }
        }

        pub fn update(user: &P9eUser, post: &P9ePost, args: &JsonValue) -> Access {
            let force = args
                .get("force")
                .and_then(JsonValue::as_bool)
                .unwrap_or(false);
            if force && user.role == "admin" {
                return Access::allow();
            }
            if post.author_id == user.id {
                Access::allow()
            } else {
                Access::deny("You do not own this post.")
            }
        }

        pub fn delete(user: &P9eUser, post: &P9ePost) -> Access {
            if post.author_id == user.id {
                Access::allow()
            } else {
                Access::deny("You do not own this post.")
            }
        }

        pub fn view_confidential(user: &P9eUser, post: &P9ePost) -> Access {
            if post.author_id == user.id {
                Access::allow()
            } else {
                Access::deny("Only the post author can read internal_note.")
            }
        }
    }

    fn db_schema_sdl() -> &'static str {
        r#"
            type P9eUser @cacheControl(maxAge: 120, scope: PUBLIC) {
                id: ID! @cacheKey
                name: String!
                email: String! @cacheControl(scope: PRIVATE)
                role: String!
                cachedStats(kind: String!): String! @cache(maxAge: 60)
                posts: [P9ePost!]! @hasMany
            }

            type P9ePost @cacheControl(maxAge: 60, scope: PUBLIC) {
                id: ID! @cacheKey
                author_id: Int!
                title: String! @cacheControl(inheritMaxAge: true)
                body: String!
                views: Int!
                published: Boolean!
                internal_note: String! @canRoot(ability: "view_confidential", model: "P9ePost")
                author: P9eUser! @belongsTo
            }

            type Query {
                me: P9eUser @auth
                secretProfile: P9eUser @guard @auth

                # `@whereAuth` across all 6 query directives
                myPosts: [P9ePost!]! @all(model: "P9ePost") @whereAuth(column: "author_id")
                myPostsByAuthor: [P9ePost!]! @all(model: "P9ePost") @whereAuth(relation: "author")
                myPost(id: ID! @eq): P9ePost @find(model: "P9ePost") @whereAuth(column: "author_id")
                myFirstPost: P9ePost @first(model: "P9ePost") @whereAuth(column: "author_id")
                myPostsCount: Int! @count(model: "P9ePost") @whereAuth(column: "author_id")
                myPostsViewsSum: Float @aggregate(model: "P9ePost", function: SUM, column: "views") @whereAuth(column: "author_id")
                myPostsPaginated: [P9ePost!]! @paginate(model: "P9ePost", defaultCount: 5) @whereAuth(column: "author_id")

                # Policy directives
                allPostsForAuthed: [P9ePost!]!
                    @all(model: "P9ePost")
                    @canModel(ability: "view_any", model: "P9ePost")
                postById(id: ID! @eq): P9ePost
                    @find(model: "P9ePost")
                    @canResolved(ability: "view", model: "P9ePost")
                visiblePosts: [P9ePost!]!
                    @all(model: "P9ePost")
                    @canQuery(ability: "published_only", model: "P9ePost")
                canQueryUnifiedPosts: [P9ePost!]!
                    @all(model: "P9ePost")
                    @can(ability: "published_only", model: "P9ePost", query: true)

                # Cache & CacheControl
                cachedPosts: [P9ePost!]!
                    @all(model: "P9ePost")
                    @cache(maxAge: 60, tags: ["posts-feed"])
                    @cacheControl(maxAge: 45, scope: PUBLIC)
                countedPostsFeed: [P9ePost!]!
                    @mock(key: "counted_posts")
                    @cache(maxAge: 60, tags: ["feed-counter"])
                    @cacheControl(maxAge: 300, scope: PUBLIC)
                publicHeadline: String!
                    @cacheControl(maxAge: 180, scope: PUBLIC)
                guardedHeadline: String!
                    @guard
                    @cacheControl(maxAge: 180, scope: PUBLIC)
            }

            type Mutation {
                createPost(author_id: Int!, title: String!, body: String!, views: Int!, published: Boolean!, internal_note: String!): P9ePost!
                    @create(model: "P9ePost")
                    @canModel(ability: "create", model: "P9ePost")
                    @clearCache(type: "Query", field: "cachedPosts")
                    @clearCache(type: "Query", tags: ["feed-counter"])
                updatePost(id: ID!, title: String!): P9ePost!
                    @update(model: "P9ePost")
                    @canFind(ability: "update", find: "id", model: "P9ePost", injectArgs: true)
                    @clearCache(type: "P9ePost", idSource: { argument: "id" })
                    @clearCache(type: "Query", field: "cachedPosts")
                deletePost(id: ID!): P9ePost
                    @delete(model: "P9ePost")
                    @can(ability: "delete", find: "id", model: "P9ePost")
                    @clearCache(type: "Query", field: "cachedPosts")
                clearUserStats(userId: ID!): Boolean!
                    @clearCache(type: "P9eUser", idSource: { argument: "userId" })
            }
        "#
    }

    async fn setup_db(app: &Application) {
        app.scope(async || {
            let db = app.resolve::<DatabaseManager>().await;
            let conn = db.default_connection().expect("sqlite connection");
            conn.schema()
                .create("p9e_users", |t| {
                    t.id();
                    t.string("name");
                    t.string("email");
                    t.string("role");
                    t.string("secret_token");
                })
                .await
                .expect("create p9e_users");
            conn.schema()
                .create("p9e_posts", |t| {
                    t.id();
                    t.integer("author_id");
                    t.string("title");
                    t.string("body");
                    t.integer("views");
                    t.boolean("published");
                    t.string("internal_note");
                })
                .await
                .expect("create p9e_posts");

            let _: P9eUser = create! { P9eUser {
                name: "Alice Admin",
                email: "alice@example.test",
                role: "admin",
                secret_token: "tok-alice",
            }}
            .await
            .unwrap();
            let _: P9eUser = create! { P9eUser {
                name: "Bob Editor",
                email: "bob@example.test",
                role: "editor",
                secret_token: "tok-bob",
            }}
            .await
            .unwrap();
            let _: P9eUser = create! { P9eUser {
                name: "Carol Viewer",
                email: "carol@example.test",
                role: "viewer",
                secret_token: "tok-carol",
            }}
            .await
            .unwrap();

            // Bob (author_id = 2) has 2 posts: 1 published (views 10), 1 draft (views 25)
            let _: P9ePost = create! { P9ePost {
                author_id: 2,
                title: "Bob Public Post",
                body: "Hello world",
                views: 10,
                published: true,
                internal_note: "Bob draft secret",
            }}
            .await
            .unwrap();
            let _: P9ePost = create! { P9ePost {
                author_id: 2,
                title: "Bob Draft Post",
                body: "Work in progress",
                views: 25,
                published: false,
                internal_note: "Bob confidential",
            }}
            .await
            .unwrap();

            // Carol (author_id = 3) has 1 published post (views 40)
            let _: P9ePost = create! { P9ePost {
                author_id: 3,
                title: "Carol Public Post",
                body: "Carol says hi",
                views: 40,
                published: true,
                internal_note: "Carol secret",
            }}
            .await
            .unwrap();
        })
        .await;
    }

    fn build_db_app(resolver_hits: Arc<AtomicUsize>) -> Application {
        let mocks = MockResolverService::new();
        let hits_feed = Arc::clone(&resolver_hits);
        mocks.register("counted_posts", move |_| {
            let hits_feed = Arc::clone(&hits_feed);
            async move {
                hits_feed.fetch_add(1, Ordering::SeqCst);
                let posts: Vec<P9ePost> = P9ePost::query()
                    .get()
                    .await
                    .map_err(|e| meridias_beacon::MeridiasBeaconError::Execution(e.to_string()))?;
                Ok(ResolvedValue::List(
                    posts
                        .into_iter()
                        .map(|p| ResolvedValue::Object(Arc::new(p)))
                        .collect(),
                ))
            }
        });

        Application::configure()
            .for_testing(env!("CARGO_MANIFEST_DIR"))
            .with_envs([
                ("DB_CONNECTION", "sqlite"),
                ("DATABASE_URL", "sqlite::memory:"),
            ])
            .with_providers(move |providers| {
                let hits_stats = Arc::clone(&resolver_hits);
                let provider = MeridiasBeaconServiceProvider::new()
                    .schema_sdl(db_schema_sdl())
                    .guards(vec!["bearer".to_owned()])
                    .with_mocks(mocks.clone())
                    .with_query_cache(QueryCache::new(QueryCacheConfig {
                        enable: true,
                        store: None,
                        ttl: Some(120),
                        ..Default::default()
                    }))
                    .register_guard_fn("bearer", |ctx| {
                        let token = ctx
                            .request_headers()
                            .and_then(|h| h.get("authorization"))
                            .and_then(|v| v.to_str().ok())
                            .and_then(|s| s.strip_prefix("Bearer "))
                            .map(str::to_owned);
                        Box::pin(async move {
                            let Some(tok) = token else {
                                return Ok(None);
                            };
                            let user: Option<P9eUser> = P9eUser::query()
                                .filter(col("secret_token").eq(tok))
                                .first()
                                .await
                                .map_err(|e| {
                                    meridias_beacon::MeridiasBeaconError::Execution(e.to_string())
                                })?;
                            Ok(user.map(|u| {
                                AuthenticatedUser::from_object(u.id.to_string(), "bearer", u)
                            }))
                        })
                    })
                    .register_query_policy("P9ePost", "published_only", |user, _args| {
                        let role = user
                            .and_then(|u| u.downcast_ref::<P9eUser>())
                            .map(|u| u.role.clone());
                        Box::pin(async move {
                            let Some(role) = role else {
                                return Ok(QueryAuthorization::deny("Sign in to filter posts."));
                            };
                            if role == "admin" {
                                Ok(QueryAuthorization::allow())
                            } else {
                                Ok(QueryAuthorization::allow_with_condition(
                                    WhereConditionNode::leaf("published", "EQ", Some(json!(true))),
                                ))
                            }
                        })
                    })
                    .register_resolver("P9eUser.cachedStats", move |args| {
                        let hit = hits_stats.fetch_add(1, Ordering::SeqCst) + 1;
                        let kind = args
                            .get("kind")
                            .and_then(JsonValue::as_str)
                            .unwrap_or("default")
                            .to_owned();
                        async move { Ok(json!(format!("{kind}:hit#{hit}"))) }
                    })
                    .register_resolver("Query.publicHeadline", |_| async {
                        Ok(json!("Breaking News"))
                    })
                    .register_resolver("Query.guardedHeadline", |_| async {
                        Ok(json!("Members Only"))
                    })
                    .register_resolver("Mutation.clearUserStats", |_| async { Ok(json!(true)) });
                providers.add(provider);
            })
            .create()
    }

    #[laravel::test]
    async fn http_where_auth_and_guard_and_auth_end_to_end_over_sqlite() {
        let hits = Arc::new(AtomicUsize::new(0));
        let app = build_db_app(hits);
        setup_db(&app).await;

        // Guest `@auth` -> null; Guest `@guard` -> authentication error
        app.graphql("{ me { id name } }")
            .await
            .assert_graphql_ok()
            .assert_graphql_data_path("me", JsonValue::Null);
        app.graphql("{ secretProfile { id } }")
            .await
            .assert_graphql_error_category("authentication");
        app.graphql("{ myPosts { id } }")
            .await
            .assert_graphql_error_category("authentication");

        // Bob (author_id = 2) gets ONLY Bob's 2 posts across @all, @whereAuth(relation), @find, @first, @count, @aggregate, @paginate
        let bob_query = r#"{
            secretProfile { id name role }
            myPosts { id title }
            myPostsByAuthor { id title }
            ownPost: myPost(id: "1") { id title }
            otherPost: myPost(id: "3") { id title }
            myFirstPost { id title }
            myPostsCount
            myPostsViewsSum
            myPostsPaginated(first: 5) {
                paginatorInfo { total count }
                data { id title }
            }
        }"#;
        let bob_res = app
            .graphql(bob_query)
            .header("authorization", "Bearer tok-bob")
            .await;
        bob_res
            .assert_graphql_ok()
            .assert_graphql_data_path("secretProfile.name", "Bob Editor")
            .assert_graphql_data_path("ownPost.title", "Bob Public Post")
            .assert_graphql_data_path("otherPost", JsonValue::Null)
            .assert_graphql_data_path("myFirstPost.title", "Bob Public Post")
            .assert_graphql_data_path("myPostsCount", 2)
            .assert_graphql_data_path("myPostsViewsSum", 35)
            .assert_graphql_data_path("myPostsPaginated.paginatorInfo.total", 2);

        let data = bob_res.graphql_data();
        assert_eq!(data["myPosts"].as_array().unwrap().len(), 2);
        assert_eq!(data["myPostsByAuthor"].as_array().unwrap().len(), 2);

        // Carol (author_id = 3) sees ONLY Carol's 1 post
        let carol_res = app
            .graphql("{ myPosts { id title } myPostsCount myPostsViewsSum }")
            .header("authorization", "Bearer tok-carol")
            .await;
        carol_res
            .assert_graphql_ok()
            .assert_graphql_data_path("myPostsCount", 1)
            .assert_graphql_data_path("myPostsViewsSum", 40)
            .assert_graphql_data_path("myPosts.0.title", "Carol Public Post");
    }

    #[laravel::test]
    async fn http_all_six_can_directives_and_policy_denial_end_to_end() {
        let hits = Arc::new(AtomicUsize::new(0));
        let app = build_db_app(hits);
        setup_db(&app).await;

        // 1. `@canModel`: guest denied with exact message; authed allowed
        app.graphql("{ allPostsForAuthed { id } }")
            .await
            .assert_graphql_error_category("authorization")
            .assert_graphql_error("Sign in to view posts.");

        app.graphql("{ allPostsForAuthed { id } }")
            .header("authorization", "Bearer tok-carol")
            .await
            .assert_graphql_ok();

        // 2. `@canQuery` & `@can(query: true)`: Carol only gets published posts (2 of 3); Alice (admin) sees all 3
        let carol_vis = app
            .graphql("{ visiblePosts { id title published } canQueryUnifiedPosts { id } }")
            .header("authorization", "Bearer tok-carol")
            .await;
        carol_vis.assert_graphql_ok();
        let cd = carol_vis.graphql_data();
        assert_eq!(cd["visiblePosts"].as_array().unwrap().len(), 2);
        assert_eq!(cd["canQueryUnifiedPosts"].as_array().unwrap().len(), 2);

        let alice_vis = app
            .graphql("{ visiblePosts { id } }")
            .header("authorization", "Bearer tok-alice")
            .await;
        alice_vis.assert_graphql_ok();
        assert_eq!(
            alice_vis.graphql_data()["visiblePosts"]
                .as_array()
                .unwrap()
                .len(),
            3
        );

        // 3. `@canResolved`: Carol can read published post #1, denied draft post #2 of Bob
        app.graphql(r#"{ postById(id: "1") { id title } }"#)
            .header("authorization", "Bearer tok-carol")
            .await
            .assert_graphql_ok()
            .assert_graphql_data_path("postById.title", "Bob Public Post");

        app.graphql(r#"{ postById(id: "2") { id title } }"#)
            .header("authorization", "Bearer tok-carol")
            .await
            .assert_graphql_error_category("authorization")
            .assert_graphql_error("You may not view another author's draft.");

        // 4. `@canRoot`: Carol cannot read internal_note on post #1, Bob (owner) and Alice (admin) can
        app.graphql(r#"{ postById(id: "1") { id title internal_note } }"#)
            .header("authorization", "Bearer tok-carol")
            .await
            .assert_graphql_error_category("authorization")
            .assert_graphql_error("Only the post author can read internal_note.");

        app.graphql(r#"{ postById(id: "1") { id title internal_note } }"#)
            .header("authorization", "Bearer tok-bob")
            .await
            .assert_graphql_ok()
            .assert_graphql_data_path("postById.internal_note", "Bob draft secret");

        // 5. `@canModel` on mutation: Carol denied; Bob (editor) creates post #4
        app.graphql(r#"mutation { createPost(author_id: 3, title: "Fail", body: "b", views: 0, published: true, internal_note: "n") { id } }"#)
            .header("authorization", "Bearer tok-carol")
            .await
            .assert_graphql_error_category("authorization")
            .assert_graphql_error("Only editors may create posts.");

        app.graphql(r#"mutation { createPost(author_id: 2, title: "Bob Created", body: "b", views: 5, published: true, internal_note: "sec") { id title } }"#)
            .header("authorization", "Bearer tok-bob")
            .await
            .assert_graphql_ok()
            .assert_graphql_data_path("createPost.title", "Bob Created");

        // 6. `@canFind(find: "id")` on `@update`: Carol denied BEFORE mutating DB; Bob updates own post
        app.graphql(r#"mutation { updatePost(id: "1", title: "Hacked") { id title } }"#)
            .header("authorization", "Bearer tok-carol")
            .await
            .assert_graphql_error_category("authorization")
            .assert_graphql_error("You do not own this post.");

        // Confirm DB row #1 was NOT mutated
        let row1: P9ePost = app
            .scope(async || {
                P9ePost::query()
                    .filter(col("id").eq(1))
                    .first()
                    .await
                    .unwrap()
                    .unwrap()
            })
            .await;
        assert_eq!(row1.title, "Bob Public Post");

        app.graphql(r#"mutation { updatePost(id: "1", title: "Bob Updated") { id title } }"#)
            .header("authorization", "Bearer tok-bob")
            .await
            .assert_graphql_ok()
            .assert_graphql_data_path("updatePost.title", "Bob Updated");

        // 7. Unified `@can(find: "id")` on `@delete`: Carol denied deleting Bob's post #4; Bob deletes #4
        app.graphql(r#"mutation { deletePost(id: "4") { id } }"#)
            .header("authorization", "Bearer tok-carol")
            .await
            .assert_graphql_error_category("authorization")
            .assert_graphql_error("You do not own this post.");
        app.graphql(r#"mutation { deletePost(id: "4") { id title } }"#)
            .header("authorization", "Bearer tok-bob")
            .await
            .assert_graphql_ok()
            .assert_graphql_data_path("deletePost.title", "Bob Created");
    }

    #[laravel::test]
    async fn http_query_cache_field_cache_clear_cache_and_http_cache_control() {
        let hits = Arc::new(AtomicUsize::new(0));
        let app = build_db_app(Arc::clone(&hits));
        setup_db(&app).await;

        let service = app.resolve::<meridias_beacon::http::GraphQLService>().await;
        let qcache = service.schema().unwrap().query_cache();

        // 1. Query document caching + `@cache` field caching
        let q1 = "{ countedPostsFeed { id title } }";
        let r1 = app.graphql(q1).await;
        r1.assert_graphql_ok()
            .assert_header("cache-control", "public, max-age=60");
        assert_eq!(r1.graphql_data()["countedPostsFeed"].as_array().unwrap().len(), 3);
        assert_eq!(hits.load(Ordering::SeqCst), 1);
        assert_eq!(qcache.document_count(), 1);

        // Repeat query hits both document cache and field cache (0 extra resolver invocations!)
        let r2 = app.graphql(q1).await;
        r2.assert_graphql_ok()
            .assert_header("cache-control", "public, max-age=60");
        assert_eq!(hits.load(Ordering::SeqCst), 1);

        // Different selection set triggers a fresh cache miss because selection fingerprint differs!
        let r_diff_sel = app.graphql("{ countedPostsFeed { id body } }").await;
        r_diff_sel.assert_graphql_ok();
        assert_eq!(hits.load(Ordering::SeqCst), 2);
        assert_eq!(qcache.document_count(), 2);

        // 2. `@clearCache` on mutation invalidates `feed-counter` tags & `Query.cachedPosts`
        app.graphql(r#"mutation { createPost(author_id: 2, title: "Fresh4", body: "new", views: 1, published: true, internal_note: "s") { id } }"#)
            .header("authorization", "Bearer tok-bob")
            .await
            .assert_graphql_ok()
            .assert_header_missing("cache-control");

        let r3 = app.graphql(q1).await;
        r3.assert_graphql_ok();
        assert_eq!(r3.graphql_data()["countedPostsFeed"].as_array().unwrap().len(), 4);
        assert_eq!(hits.load(Ordering::SeqCst), 3);

        // 3. `@cacheKey` nested field isolation + selective `@clearCache(type: "P9eUser", idSource: ...)`
        let before_stats = hits.load(Ordering::SeqCst);
        app.graphql(r#"{ me { id cachedStats(kind: "daily") } }"#)
            .header("authorization", "Bearer tok-bob")
            .await
            .assert_graphql_ok()
            .assert_graphql_data_path("me.cachedStats", format!("daily:hit#{}", before_stats + 1));
        app.graphql(r#"{ me { id cachedStats(kind: "daily") } }"#)
            .header("authorization", "Bearer tok-carol")
            .await
            .assert_graphql_ok()
            .assert_graphql_data_path("me.cachedStats", format!("daily:hit#{}", before_stats + 2));

        // Invalidate ONLY Bob (#2)
        app.graphql(r#"mutation { clearUserStats(userId: "2") }"#)
            .await
            .assert_graphql_ok();

        app.graphql(r#"{ me { id cachedStats(kind: "daily") } }"#)
            .header("authorization", "Bearer tok-bob")
            .await
            .assert_graphql_ok()
            .assert_graphql_data_path("me.cachedStats", format!("daily:hit#{}", before_stats + 3));
        // Carol still hits her cached entry!
        app.graphql(r#"{ me { id cachedStats(kind: "daily") } }"#)
            .header("authorization", "Bearer tok-carol")
            .await
            .assert_graphql_ok()
            .assert_graphql_data_path("me.cachedStats", format!("daily:hit#{}", before_stats + 2));

        // 4. HTTP `Cache-Control` calculation on POST & GET:
        //    - min(maxAge): publicHeadline (180) + cachedPosts (45) -> public, max-age=45
        //    - GET /graphql emits HTTP Cache-Control header
        app.graphql("{ publicHeadline cachedPosts { id title } }")
            .await
            .assert_graphql_ok()
            .assert_header("cache-control", "public, max-age=45");

        app.get("/graphql?query=%7B%20publicHeadline%20%7D")
            .await
            .assert_graphql_ok()
            .assert_header("cache-control", "public, max-age=180");

        //    - `PUBLIC -> PRIVATE` narrowing via `@guard` and via nested field `@cacheControl(scope: PRIVATE)`
        app.graphql("{ publicHeadline guardedHeadline }")
            .header("authorization", "Bearer tok-bob")
            .await
            .assert_graphql_ok()
            .assert_header("cache-control", "private, max-age=180");

        app.graphql("{ me { id name email } }")
            .header("authorization", "Bearer tok-bob")
            .await
            .assert_graphql_ok()
            .assert_header("cache-control", "private, max-age=120");
    }
}
