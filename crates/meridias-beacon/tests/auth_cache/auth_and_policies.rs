//! Fase 9 core integration tests for authentication guards, `#[policy]` +
//! `#[meridias_beacon::policy]` bridge over `laravel::auth::Access`, `PolicyRegistry`,
//! `GuardRegistry`, all 9 auth directive parsers, `AuthenticationErrorHandler`,
//! and `AuthorizationErrorHandler`.

use std::any::Any;
use std::collections::BTreeMap;
use std::sync::Arc;

use apollo_compiler::schema::ExtendedType;
use laravel::auth::{Access, policy as laravel_policy};
use meridias_beacon::ast::DocumentAST;
use meridias_beacon::auth::{
    AuthDirective, AuthenticatedUser, AuthenticationErrorHandler, AuthorizationErrorHandler,
    CanDirective, CanFindDirective, CanModelDirective, CanQueryDirective, CanResolvedDirective,
    CanRootDirective, GuardDirective, GuardRegistry, PolicyContext, PolicyRegistry,
    QueryAuthorization, WhereAuthDirective, access_to_result, build_policy_args,
};
use meridias_beacon::cache::{CacheKeyAndTagsGenerator, QueryCache};
use meridias_beacon::config::QueryCacheConfig;
use meridias_beacon::directives::Directive;
use meridias_beacon::error::{ClientSafe, MeridiasBeaconError};
use meridias_beacon::execution::{
    ErrorHandler, GraphQLContext, GraphQLObject, HttpGraphQLContext, ResolvedValue,
    UserGraphQLContext,
};
use meridias_beacon::provider::MeridiasBeaconServiceProvider;
use meridias_beacon::where_conditions::WhereConditionNode;
use serde_json::{Value as JsonValue, json};

#[derive(Debug, Clone)]
struct Phase9User {
    id: i64,
    name: String,
    is_admin: bool,
    is_editor: bool,
}

impl GraphQLObject for Phase9User {
    fn type_name(&self) -> &str {
        "Phase9User"
    }

    fn resolve_field(&self, field_name: &str) -> meridias_beacon::Result<Option<ResolvedValue>> {
        match field_name {
            "id" => Ok(Some(ResolvedValue::from_json(json!(self.id)))),
            "name" => Ok(Some(ResolvedValue::from_json(json!(self.name)))),
            "is_admin" => Ok(Some(ResolvedValue::from_json(json!(self.is_admin)))),
            _ => Ok(None),
        }
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}

#[derive(Debug, Clone)]
struct Phase9Article {
    owner_id: i64,
    locked: bool,
}

struct Phase9ArticlePolicy;

#[meridias_beacon::policy]
#[laravel_policy]
impl Phase9ArticlePolicy {
    pub fn before(user: &Phase9User) -> Option<bool> {
        user.is_admin.then_some(true)
    }

    pub fn view_any(_user: Option<&Phase9User>) -> bool {
        true
    }

    pub fn create(user: &Phase9User) -> Access {
        if user.is_editor {
            Access::allow()
        } else {
            Access::deny("Only editors may create articles.")
        }
    }

    pub fn update(user: &Phase9User, article: &Phase9Article) -> Access {
        if user.id == article.owner_id {
            Access::allow()
        } else {
            Access::deny("You do not own this article.")
        }
    }

    pub async fn publish(
        user: &Phase9User,
        article: &Phase9Article,
        args: &JsonValue,
    ) -> laravel::Result<Access> {
        let force = args
            .get("force")
            .and_then(JsonValue::as_bool)
            .unwrap_or(false);
        if user.id == article.owner_id && (!article.locked || force) {
            Ok(Access::allow())
        } else {
            Ok(Access::deny("Article is locked and cannot be published."))
        }
    }
}

struct Phase9Secret {
    clearance: u8,
}

struct Phase9SecretPolicy;

// Reverse attribute order: `#[laravel::auth::policy]` above `#[meridias_beacon::policy]`
#[laravel_policy]
#[meridias_beacon::policy(model = "Phase9Secret")]
impl Phase9SecretPolicy {
    pub fn read(user: &Phase9User, secret: &Phase9Secret) -> Access {
        if user.is_admin || secret.clearance <= 1 {
            Access::allow()
        } else {
            Access::deny("Insufficient clearance.")
        }
    }
}

struct Phase9DocPolicy;

#[meridias_beacon::policy(model = "Phase9Doc")]
impl Phase9DocPolicy {
    pub fn visible(user: &Phase9User) -> QueryAuthorization {
        if user.is_admin {
            QueryAuthorization::allow()
        } else {
            QueryAuthorization::allow_with_condition(WhereConditionNode::leaf(
                "owner_id",
                "EQ",
                Some(json!(user.id)),
            ))
        }
    }
}

#[test]
fn default_schema_includes_all_phase9_directives_and_parsers() {
    let sdl = r#"
        type Query {
            me: User @auth(guard: "api")
            secret: String @guard(with: ["web", "api"])
            myPosts: [Post!]! @whereAuth(column: "author_id", guard: "web")
            posts: [Post!]!
                @canModel(ability: "viewAny", model: "Post")
                @canQuery(ability: "visible", model: "Post")
                @cache(maxAge: 60, private: true, tags: ["posts"])
                @cacheControl(maxAge: 30, scope: PRIVATE)
            post(id: ID!): Post
                @canFind(ability: "view", find: "id", model: "Post")
                @canResolved(ability: "read", model: "Post")
        }

        type Mutation {
            updatePost(id: ID!, title: String!): Post
                @can(ability: "update", model: "Post", find: "id", injectArgs: true, args: { strict: true })
                @clearCache(type: "Post", idSource: { argument: "id" }, field: "title", tags: ["posts"])
        }

        type User @guard(with: ["web"]) @cacheControl(maxAge: 120, scope: PUBLIC) {
            id: ID! @cacheKey
            email: String! @canRoot(ability: "viewEmail", model: "User")
        }

        type Post {
            id: ID! @cacheKey
            title: String! @cacheControl(inheritMaxAge: true)
        }
    "#;

    let doc = DocumentAST::from_sdl(sdl).expect("Fase 9 SDL parses");
    let valid = doc.validate().expect("Fase 9 SDL validates cleanly");

    for dir_name in [
        "guard",
        "auth",
        "whereAuth",
        "can",
        "canFind",
        "canModel",
        "canQuery",
        "canResolved",
        "canRoot",
        "cache",
        "cacheKey",
        "clearCache",
        "cacheControl",
    ] {
        assert!(
            valid.directive_definitions.contains_key(dir_name),
            "missing directive @{dir_name}"
        );
    }
    assert!(valid.types.contains_key("CacheControlScope"));
    assert!(valid.types.contains_key("CacheClearIdSource"));

    let query = match valid.types.get("Query").unwrap() {
        ExtendedType::Object(obj) => obj,
        other => panic!("expected Query object, got {other:?}"),
    };
    let mutation = match valid.types.get("Mutation").unwrap() {
        ExtendedType::Object(obj) => obj,
        other => panic!("expected Mutation object, got {other:?}"),
    };
    let user = match valid.types.get("User").unwrap() {
        ExtendedType::Object(obj) => obj,
        other => panic!("expected User object, got {other:?}"),
    };

    let guard_dir = GuardDirective::from_directive(
        query.fields.get("secret").unwrap().directives.get("guard").unwrap(),
    )
    .unwrap();
    assert_eq!(guard_dir.with, vec!["web", "api"]);
    assert_eq!(guard_dir.name(), "guard");

    let auth_dir = AuthDirective::from_directive(
        query.fields.get("me").unwrap().directives.get("auth").unwrap(),
    )
    .unwrap();
    assert_eq!(auth_dir.guard.as_deref(), Some("api"));
    assert_eq!(auth_dir.name(), "auth");

    let where_auth = WhereAuthDirective::from_directive(
        query
            .fields
            .get("myPosts")
            .unwrap()
            .directives
            .get("whereAuth")
            .unwrap(),
    )
    .unwrap();
    assert_eq!(where_auth.column.as_deref(), Some("author_id"));
    assert_eq!(where_auth.guard.as_deref(), Some("web"));
    assert_eq!(where_auth.name(), "whereAuth");

    let can_model = CanModelDirective::from_directive(
        query
            .fields
            .get("posts")
            .unwrap()
            .directives
            .get("canModel")
            .unwrap(),
    )
    .unwrap();
    assert_eq!(can_model.ability, "viewAny");
    assert_eq!(can_model.model.as_deref(), Some("Post"));

    let can_query = CanQueryDirective::from_directive(
        query
            .fields
            .get("posts")
            .unwrap()
            .directives
            .get("canQuery")
            .unwrap(),
    )
    .unwrap();
    assert_eq!(can_query.ability, "visible");

    let can_find = CanFindDirective::from_directive(
        query
            .fields
            .get("post")
            .unwrap()
            .directives
            .get("canFind")
            .unwrap(),
    )
    .unwrap();
    assert_eq!(can_find.ability, "view");
    assert_eq!(can_find.find.as_deref(), Some("id"));

    let can_resolved = CanResolvedDirective::from_directive(
        query
            .fields
            .get("post")
            .unwrap()
            .directives
            .get("canResolved")
            .unwrap(),
    )
    .unwrap();
    assert_eq!(can_resolved.ability, "read");

    let can_dir = CanDirective::from_directive(
        mutation
            .fields
            .get("updatePost")
            .unwrap()
            .directives
            .get("can")
            .unwrap(),
    )
    .unwrap();
    assert_eq!(can_dir.ability, "update");
    assert!(can_dir.inject_args);
    assert_eq!(can_dir.args, Some(json!({ "strict": true })));

    let can_root = CanRootDirective::from_directive(
        user.fields
            .get("email")
            .unwrap()
            .directives
            .get("canRoot")
            .unwrap(),
    )
    .unwrap();
    assert_eq!(can_root.ability, "viewEmail");

    let mut field_args = BTreeMap::new();
    field_args.insert("id".to_owned(), json!("42"));
    let merged = build_policy_args(can_dir.inject_args, can_dir.args.as_ref(), &field_args);
    assert_eq!(merged, json!({ "id": "42", "strict": true }));
}

#[tokio::test]
async fn laravel_policy_macro_bridge_and_inventory_discovery() {
    let registry = PolicyRegistry::from_inventory();

    // Auto-discovered under BOTH policy name and stripped model name
    assert!(registry.resolve_policy("Phase9Article").is_some());
    assert!(registry.resolve_policy("Phase9ArticlePolicy").is_some());
    assert!(registry.resolve_policy("Phase9Secret").is_some());
    assert!(registry.resolve_policy("Phase9Doc").is_some());

    let admin = AuthenticatedUser::from_object(
        "1",
        "web",
        Phase9User {
            id: 1,
            name: "Admin".to_owned(),
            is_admin: true,
            is_editor: false,
        },
    );
    let editor = AuthenticatedUser::from_object(
        "2",
        "web",
        Phase9User {
            id: 2,
            name: "Editor".to_owned(),
            is_admin: false,
            is_editor: true,
        },
    );
    let viewer = AuthenticatedUser::from_object(
        "3",
        "web",
        Phase9User {
            id: 3,
            name: "Viewer".to_owned(),
            is_admin: false,
            is_editor: false,
        },
    );

    let null_args = JsonValue::Null;

    // Guest-capable ability (`Option<&Phase9User>`)
    registry
        .authorize_model(
            Some("Phase9Article"),
            "view_any",
            &PolicyContext::new(None, &null_args),
        )
        .await
        .expect("guest allowed on view_any");

    // Model-level `create`: editor allowed, viewer denied with exact message, admin bypassed via `before`
    registry
        .authorize_model(
            Some("Phase9Article"),
            "create",
            &PolicyContext::new(Some(&editor), &null_args),
        )
        .await
        .expect("editor can create");

    registry
        .authorize_model(
            Some("Phase9Article"),
            "create",
            &PolicyContext::new(Some(&admin), &null_args),
        )
        .await
        .expect("admin bypassed via before()");

    let create_err = registry
        .authorize_model(
            Some("Phase9Article"),
            "create",
            &PolicyContext::new(Some(&viewer), &null_args),
        )
        .await
        .expect_err("viewer denied on create");
    assert!(matches!(create_err, MeridiasBeaconError::Authorization(_)));
    assert_eq!(create_err.to_string(), "Only editors may create articles.");

    // Instance-level `update`: owner allowed, non-owner denied with custom message
    let editors_article = Phase9Article {
        owner_id: 2,
        locked: true,
    };
    registry
        .authorize_instance(
            Some("Phase9Article"),
            "update",
            &editors_article,
            &PolicyContext::new(Some(&editor), &null_args),
        )
        .await
        .expect("owner can update");

    let update_err = registry
        .authorize_instance(
            Some("Phase9Article"),
            "update",
            &editors_article,
            &PolicyContext::new(Some(&viewer), &null_args),
        )
        .await
        .expect_err("non-owner denied");
    assert_eq!(update_err.to_string(), "You do not own this article.");

    // Async instance ability with injected args (`publish`)
    let no_force = json!({ "force": false });
    let publish_err = registry
        .authorize_instance(
            Some("Phase9Article"),
            "publish",
            &editors_article,
            &PolicyContext::new(Some(&editor), &no_force),
        )
        .await
        .expect_err("locked article denied without force");
    assert_eq!(
        publish_err.to_string(),
        "Article is locked and cannot be published."
    );

    let with_force = json!({ "force": true });
    registry
        .authorize_instance(
            Some("Phase9Article"),
            "publish",
            &editors_article,
            &PolicyContext::new(Some(&editor), &with_force),
        )
        .await
        .expect("owner can force-publish locked article");

    // Reverse attribute order (`#[laravel_policy]` above `#[meridias_beacon::policy]`)
    let top_secret = Phase9Secret { clearance: 5 };
    let sec_err = registry
        .authorize_instance(
            Some("Phase9Secret"),
            "read",
            &top_secret,
            &PolicyContext::new(Some(&viewer), &null_args),
        )
        .await
        .expect_err("viewer denied top secret");
    assert_eq!(sec_err.to_string(), "Insufficient clearance.");

    registry
        .authorize_instance(
            Some("Phase9Secret"),
            "read",
            &top_secret,
            &PolicyContext::new(Some(&admin), &null_args),
        )
        .await
        .expect("admin reads top secret");

    // Policy query filter (`@canQuery`)
    let viewer_filter = registry
        .authorize_query(
            Some("Phase9Doc"),
            "visible",
            &PolicyContext::new(Some(&viewer), &null_args),
        )
        .await
        .expect("viewer query allowed with filter");
    assert_eq!(
        viewer_filter,
        Some(WhereConditionNode::leaf("owner_id", "EQ", Some(json!(3))))
    );

    let admin_filter = registry
        .authorize_query(
            Some("Phase9Doc"),
            "visible",
            &PolicyContext::new(Some(&admin), &null_args),
        )
        .await
        .expect("admin query allowed unfiltered");
    assert!(admin_filter.is_none());
}

#[tokio::test]
async fn guard_registry_and_provider_auth_and_cache_hooks() {
    let mut guards = GuardRegistry::with_default_guards(vec!["web".to_owned()]);
    guards.register_fn("bearer", |ctx: &dyn GraphQLContext| {
        let token = ctx
            .request_headers()
            .and_then(|h| h.get("authorization"))
            .and_then(|v| v.to_str().ok())
            .map(str::to_owned);
        Box::pin(async move {
            if token.as_deref() == Some("Bearer secret-token") {
                Ok(Some(AuthenticatedUser::from_object(
                    "99",
                    "bearer",
                    Phase9User {
                        id: 99,
                        name: "TokenUser".to_owned(),
                        is_admin: false,
                        is_editor: true,
                    },
                )))
            } else {
                Ok(None)
            }
        })
    });

    // Unauthenticated guest fails require_authenticated
    let guest_ctx = UserGraphQLContext::new();
    let err = guards
        .require_authenticated(&guest_ctx, None)
        .await
        .expect_err("guest must fail");
    assert!(matches!(err, MeridiasBeaconError::Authentication(_)));
    assert_eq!(err.get_category(), "authentication");

    // Context user authenticates on default `web` guard
    let web_user = AuthenticatedUser::from_object(
        "7",
        "web",
        Phase9User {
            id: 7,
            name: "WebUser".to_owned(),
            is_admin: false,
            is_editor: false,
        },
    );
    let web_ctx = UserGraphQLContext::new()
        .with_user_id("7")
        .with_user(web_user);
    let resolved = guards
        .require_authenticated(&web_ctx, None)
        .await
        .expect("web user authenticated");
    assert_eq!(resolved.id, "7");
    assert_eq!(resolved.guard, "web");
    assert!(matches!(resolved.to_resolved_value(), ResolvedValue::Object(_)));

    // Custom `bearer` guard reads Authorization header
    let mut headers = http::HeaderMap::new();
    headers.insert(
        http::header::AUTHORIZATION,
        http::HeaderValue::from_static("Bearer secret-token"),
    );
    let http_ctx = HttpGraphQLContext::from_request(meridias_beacon::execution::ContextRequest {
        headers,
        method: "POST".to_owned(),
        uri: "/graphql".to_owned(),
        ..Default::default()
    });
    let bearer_user = guards
        .require_authenticated(&http_ctx, Some(&["bearer".to_owned()]))
        .await
        .expect("bearer token authenticated");
    assert_eq!(bearer_user.id, "99");
    assert_eq!(bearer_user.downcast_ref::<Phase9User>().unwrap().name, "TokenUser");

    // Provider fluent hooks for guards, gates, query policies, query_cache, and cache_key_generator
    let provider = MeridiasBeaconServiceProvider::new()
        .guards(vec!["bearer".to_owned(), "web".to_owned()])
        .register_gate("export-reports", |user, _model, _args| {
            let allowed = user
                .and_then(|u| u.downcast_ref::<Phase9User>())
                .is_some_and(|u| u.is_editor);
            Box::pin(async move {
                if allowed {
                    Ok(Access::allow())
                } else {
                    Ok(Access::deny("Editors only."))
                }
            })
        })
        .register_query_policy("Report", "list", |user, _args| {
            let uid = user.map(|u| u.id.clone());
            Box::pin(async move {
                match uid {
                    Some(id) => Ok(QueryAuthorization::allow_with_condition(
                        WhereConditionNode::leaf("created_by", "EQ", Some(json!(id))),
                    )),
                    None => Ok(QueryAuthorization::deny("Sign in to list reports.")),
                }
            })
        })
        .with_query_cache(QueryCache::new(QueryCacheConfig {
            enable: true,
            store: None,
            ttl: Some(120),
            ..Default::default()
        }))
        .with_cache_key_generator(Arc::new(CacheKeyAndTagsGenerator::with_prefix("test_lh")));

    let lh_reg = provider.build_registry();
    assert_eq!(lh_reg.guards, vec!["bearer", "web"]);
    assert!(lh_reg.query_cache.is_enabled());

    let policy_reg = PolicyRegistry::from_meridias_beacon_registry(&lh_reg);
    let null_args = JsonValue::Null;
    policy_reg
        .authorize_model(
            None,
            "export-reports",
            &PolicyContext::new(Some(&bearer_user), &null_args),
        )
        .await
        .expect("editor passes gate");

    let report_cond = policy_reg
        .authorize_query(
            Some("Report"),
            "list",
            &PolicyContext::new(Some(&bearer_user), &null_args),
        )
        .await
        .expect("report query allowed");
    assert_eq!(
        report_cond,
        Some(WhereConditionNode::leaf(
            "created_by",
            "EQ",
            Some(json!("99"))
        ))
    );
}

#[test]
fn authentication_and_authorization_error_handlers_and_access_bridge() {
    let authn_handler =
        AuthenticationErrorHandler::with_guards(vec!["web".to_owned(), "api".to_owned()]);
    let authz_handler = AuthorizationErrorHandler::new();

    let authn_err = MeridiasBeaconError::authentication("Unauthenticated.");
    let authz_err = MeridiasBeaconError::authorization("You cannot edit this post.");
    let other_err = MeridiasBeaconError::Execution("boom".to_owned());

    let item1 = authn_handler
        .handle(&authn_err, vec![json!("me")], vec![], false)
        .expect("handles authentication error");
    assert_eq!(item1.message, "Unauthenticated.");
    assert_eq!(item1.extensions["category"], json!("authentication"));
    assert_eq!(item1.extensions["guards"], json!(["web", "api"]));
    assert!(authn_handler.handle(&authz_err, vec![], vec![], false).is_none());
    assert!(authn_handler.handle(&other_err, vec![], vec![], false).is_none());

    let item2 = authz_handler
        .handle(&authz_err, vec![json!("updatePost")], vec![], false)
        .expect("handles authorization error");
    assert_eq!(item2.message, "You cannot edit this post.");
    assert_eq!(item2.extensions["category"], json!("authorization"));
    assert!(authz_handler.handle(&authn_err, vec![], vec![], false).is_none());
    assert!(authz_handler.handle(&other_err, vec![], vec![], false).is_none());

    // `access_to_result` converts HTTP 401 -> Authentication, 403 -> Authorization with custom message
    assert!(access_to_result(Access::allow(), "any").is_ok());
    let unauth = access_to_result(Access::deny_with_status(401), "me").unwrap_err();
    assert!(matches!(unauth, MeridiasBeaconError::Authentication(_)));
    let forbidden = access_to_result(Access::deny("Custom forbidden"), "edit").unwrap_err();
    assert!(matches!(forbidden, MeridiasBeaconError::Authorization(_)));
    assert_eq!(forbidden.to_string(), "Custom forbidden");
}
