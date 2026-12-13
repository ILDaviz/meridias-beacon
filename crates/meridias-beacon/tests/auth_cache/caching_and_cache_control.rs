//! Fase 9 unit & integration tests for Query/Field Caching (`CacheKeyAndTagsGenerator`,
//! `QueryCache`, `@cache`, `@cacheKey`, `@clearCache`) and HTTP `Cache-Control`
//! (`CacheControl`, `@cacheControl`, `CacheControlScope`).

use std::any::Any;
use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use apollo_compiler::schema::ExtendedType;
use laravel::Application;
use laravel::time::ToSpan;
use meridias_beacon::ast::DocumentAST;
use meridias_beacon::cache::{
    CacheClearIdSource, CacheDirective, CacheFallbackMode, CacheKeyAndTags,
    CacheKeyAndTagsGenerator, CacheKeyParams, ClearCacheDirective, QueryCache,
    extract_parent_cache_key, find_cache_key_field,
};
use meridias_beacon::cache_control::{CacheControl, CacheControlDirective, CacheControlScope};
use meridias_beacon::config::QueryCacheConfig;
use meridias_beacon::execution::{GraphQLObject, ResolveInfo, ResolvedValue, UserGraphQLContext};
use serde_json::{Value as JsonValue, json};

fn cache_test_app() -> Application {
    Application::configure()
        .for_testing(env!("CARGO_MANIFEST_DIR"))
        .create()
}

#[derive(Debug)]
struct TestPost {
    id: i64,
    slug: String,
    title: String,
}

impl GraphQLObject for TestPost {
    fn type_name(&self) -> &str {
        "Post"
    }

    fn resolve_field(&self, field_name: &str) -> meridias_beacon::Result<Option<ResolvedValue>> {
        Ok(match field_name {
            "id" => Some(ResolvedValue::from(self.id)),
            "slug" => Some(ResolvedValue::from(self.slug.clone())),
            "title" => Some(ResolvedValue::from(self.title.clone())),
            _ => None,
        })
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}

#[test]
fn cache_key_generator_isolates_private_users_and_canonicalizes_args_and_selection() {
    let generator = CacheKeyAndTagsGenerator::new();

    let mut args_a = BTreeMap::new();
    args_a.insert("filter".to_owned(), json!({"z": 2, "a": 1}));
    args_a.insert("limit".to_owned(), json!(10));

    let mut args_b = BTreeMap::new();
    args_b.insert("limit".to_owned(), json!(10));
    args_b.insert("filter".to_owned(), json!({"a": 1, "z": 2}));

    let sel_a = CacheKeyAndTagsGenerator::selection_fingerprint(&[
        "title".to_owned(),
        "id".to_owned(),
        "title".to_owned(),
    ]);
    let sel_b =
        CacheKeyAndTagsGenerator::selection_fingerprint(&["id".to_owned(), "title".to_owned()]);
    assert_eq!(sel_a, sel_b);

    // Public keys ignore user_id so different users share the same public entry.
    let pub_u1 = generator.key(&CacheKeyParams {
        user_id: Some("1"),
        is_private: false,
        parent_type: "Post",
        parent_id: Some("42"),
        field_name: "comments",
        args: &args_a,
        selection_fingerprint: Some(&sel_a),
    });
    let pub_u2 = generator.key(&CacheKeyParams {
        user_id: Some("2"),
        is_private: false,
        parent_type: "Post",
        parent_id: Some("42"),
        field_name: "comments",
        args: &args_b,
        selection_fingerprint: Some(&sel_b),
    });
    assert_eq!(pub_u1, pub_u2);

    // Private keys strictly isolate per user and separate guest vs public.
    let priv_u1 = generator.key(&CacheKeyParams {
        user_id: Some("1"),
        is_private: true,
        parent_type: "Post",
        parent_id: Some("42"),
        field_name: "comments",
        args: &args_a,
        selection_fingerprint: Some(&sel_a),
    });
    let priv_u2 = generator.key(&CacheKeyParams {
        user_id: Some("2"),
        is_private: true,
        parent_type: "Post",
        parent_id: Some("42"),
        field_name: "comments",
        args: &args_a,
        selection_fingerprint: Some(&sel_a),
    });
    let priv_guest = generator.key(&CacheKeyParams {
        user_id: None,
        is_private: true,
        parent_type: "Post",
        parent_id: Some("42"),
        field_name: "comments",
        args: &args_a,
        selection_fingerprint: Some(&sel_a),
    });
    assert_ne!(priv_u1, pub_u1);
    assert_ne!(priv_u1, priv_u2);
    assert_ne!(priv_u1, priv_guest);
    assert_ne!(priv_u2, priv_guest);

    // Changing parent_id, field_name, args, or selection changes the key.
    let diff_parent = generator.key(&CacheKeyParams {
        user_id: Some("1"),
        is_private: false,
        parent_type: "Post",
        parent_id: Some("99"),
        field_name: "comments",
        args: &args_a,
        selection_fingerprint: Some(&sel_a),
    });
    let diff_field = generator.key(&CacheKeyParams {
        user_id: Some("1"),
        is_private: false,
        parent_type: "Post",
        parent_id: Some("42"),
        field_name: "likes",
        args: &args_a,
        selection_fingerprint: Some(&sel_a),
    });
    let mut diff_args_map = args_a.clone();
    diff_args_map.insert("limit".to_owned(), json!(20));
    let diff_args = generator.key(&CacheKeyParams {
        user_id: Some("1"),
        is_private: false,
        parent_type: "Post",
        parent_id: Some("42"),
        field_name: "comments",
        args: &diff_args_map,
        selection_fingerprint: Some(&sel_a),
    });
    let diff_sel = generator.key(&CacheKeyParams {
        user_id: Some("1"),
        is_private: false,
        parent_type: "Post",
        parent_id: Some("42"),
        field_name: "comments",
        args: &args_a,
        selection_fingerprint: Some("id,body"),
    });

    assert_ne!(pub_u1, diff_parent);
    assert_ne!(pub_u1, diff_field);
    assert_ne!(pub_u1, diff_args);
    assert_ne!(pub_u1, diff_sel);

    // ResolveInfo convenience builder matches direct call.
    let mut info = ResolveInfo::simple("Post", "comments", args_a);
    info.selection_fields = vec!["title".to_owned(), "id".to_owned()];
    info.context = Arc::new(UserGraphQLContext::new().with_user_id("1"));
    assert_eq!(
        generator.key_from_resolve_info(true, Some("42"), &info),
        priv_u1
    );
    assert_eq!(
        generator.key_from_resolve_info(false, Some("42"), &info),
        pub_u1
    );

    // Hierarchical tags include instance + type-level tags.
    let tags = generator.tags("Post", Some("42"), "comments");
    assert_eq!(
        tags,
        vec![
            generator.parent_tag("Post", Some("42")),
            generator.field_tag("Post", Some("42"), "comments"),
            generator.parent_tag("Post", None),
            generator.field_tag("Post", None, "comments"),
        ]
    );
}

#[tokio::test]
async fn query_cache_fallback_handles_hit_miss_ttl_tag_invalidation_and_documents() {
    let doc_ast = DocumentAST::from_sdl("type Query { hello(name: String): String! }").unwrap();
    let valid_schema = doc_ast.validate().unwrap();

    // Enabled document cache caches parsed queries per schema fingerprint.
    let cache = QueryCache::new(QueryCacheConfig {
        enable: true,
        store: None,
        ttl: Some(60),
        ..Default::default()
    });
    assert!(cache.is_enabled());
    assert!(cache.get_document("fp-v1", "{ hello }").is_none());

    let parsed = cache
        .get_or_parse_document(&valid_schema, "fp-v1", "{ hello }")
        .expect("parses valid query");
    assert_eq!(cache.document_count(), 1);
    assert!(cache.get_document("fp-v1", "{ hello }").is_some());
    assert!(cache.get_document("fp-v2", "{ hello }").is_none());
    assert_eq!(
        parsed.operations.anonymous.as_ref().map(|o| o.selection_set.selections.len()),
        Some(1)
    );

    // Disabled document cache does not retain parsed documents.
    let disabled_cache = QueryCache::disabled();
    assert!(!disabled_cache.is_enabled());
    let _ = disabled_cache
        .get_or_parse_document(&valid_schema, "fp-v1", "{ hello }")
        .expect("parses when doc cache disabled");
    assert_eq!(disabled_cache.document_count(), 0);

    // Field result cache: put/get/has/forget/flush_tags/clear.
    let generator = CacheKeyAndTagsGenerator::new();
    let empty_args = BTreeMap::new();
    let k1 = generator.key(&CacheKeyParams {
        user_id: None,
        is_private: false,
        parent_type: "Post",
        parent_id: Some("1"),
        field_name: "comments",
        args: &empty_args,
        selection_fingerprint: None,
    });
    let k2 = generator.key(&CacheKeyParams {
        user_id: None,
        is_private: false,
        parent_type: "Post",
        parent_id: Some("2"),
        field_name: "comments",
        args: &empty_args,
        selection_fingerprint: None,
    });
    let k_other = generator.key(&CacheKeyParams {
        user_id: None,
        is_private: false,
        parent_type: "User",
        parent_id: Some("1"),
        field_name: "profile",
        args: &empty_args,
        selection_fingerprint: None,
    });

    cache
        .put(
            &k1,
            &json!(["c1", "c2"]),
            &generator.tags("Post", Some("1"), "comments"),
            Some(Duration::from_secs(60)),
        )
        .await
        .unwrap();
    cache
        .put(
            &k2,
            &json!(["c3"]),
            &generator.tags("Post", Some("2"), "comments"),
            Some(Duration::from_secs(60)),
        )
        .await
        .unwrap();
    cache
        .put(
            &k_other,
            &json!({"name": "Ada"}),
            &generator.tags("User", Some("1"), "profile"),
            Some(Duration::from_secs(60)),
        )
        .await
        .unwrap();

    assert_eq!(
        cache.get::<JsonValue>(&k1).await.unwrap(),
        Some(json!(["c1", "c2"]))
    );
    assert!(cache.has(&k1).await.unwrap());
    assert_eq!(cache.entry_count(), 3);

    // Flush only Post:1 tag -> k1 evicted, k2 and k_other remain.
    let evicted = cache
        .flush_tags(&[generator.parent_tag("Post", Some("1"))])
        .await
        .unwrap();
    assert_eq!(evicted, 1);
    assert_eq!(cache.get::<JsonValue>(&k1).await.unwrap(), None);
    assert_eq!(cache.get::<JsonValue>(&k2).await.unwrap(), Some(json!(["c3"])));
    assert_eq!(
        cache.get::<JsonValue>(&k_other).await.unwrap(),
        Some(json!({"name": "Ada"}))
    );

    // Zero TTL acts as immediate eviction / no-store.
    cache
        .put(&k2, &json!(["stale"]), &[], Some(Duration::ZERO))
        .await
        .unwrap();
    assert_eq!(cache.get::<JsonValue>(&k2).await.unwrap(), None);

    // Short TTL expires cleanly.
    cache
        .put(
            "ephemeral",
            &json!("soon-gone"),
            &[],
            Some(Duration::from_millis(15)),
        )
        .await
        .unwrap();
    assert_eq!(
        cache.get::<JsonValue>("ephemeral").await.unwrap(),
        Some(json!("soon-gone"))
    );
    tokio::time::sleep(Duration::from_millis(35)).await;
    assert_eq!(cache.get::<JsonValue>("ephemeral").await.unwrap(), None);

    // Clear wipes remaining entries & cached documents.
    cache.clear().await.unwrap();
    assert_eq!(cache.entry_count(), 0);
    assert_eq!(cache.document_count(), 0);
    assert_eq!(cache.get::<JsonValue>(&k_other).await.unwrap(), None);
}

#[laravel::test(app = cache_test_app)]
async fn query_cache_integrates_with_laravel_cache_ttl_and_tag_invalidation(app: Application) {
    let cache = QueryCache::new(QueryCacheConfig {
        enable: true,
        store: None,
        ttl: Some(30),
        ..Default::default()
    });
    let generator = CacheKeyAndTagsGenerator::new();
    let empty_args = BTreeMap::new();
    let key_a = generator.key(&CacheKeyParams {
        user_id: Some("10"),
        is_private: true,
        parent_type: "Query",
        parent_id: None,
        field_name: "secret",
        args: &empty_args,
        selection_fingerprint: None,
    });
    let key_b = generator.key(&CacheKeyParams {
        user_id: Some("20"),
        is_private: true,
        parent_type: "Query",
        parent_id: None,
        field_name: "secret",
        args: &empty_args,
        selection_fingerprint: None,
    });

    let mut tags_a = generator.tags("Query", None, "secret");
    tags_a.push("custom:ten".to_owned());

    cache
        .put(&key_a, &json!({"secret": "alpha"}), &tags_a, Some(Duration::from_secs(10)))
        .await
        .expect("put key_a");
    cache
        .put(
            &key_b,
            &json!({"secret": "beta"}),
            &generator.tags("Query", None, "secret"),
            Some(Duration::from_secs(60)),
        )
        .await
        .expect("put key_b");

    assert_eq!(
        cache.get::<JsonValue>(&key_a).await.unwrap(),
        Some(json!({"secret": "alpha"}))
    );
    assert_eq!(
        cache.get::<JsonValue>(&key_b).await.unwrap(),
        Some(json!({"secret": "beta"}))
    );

    // Flush custom tag -> only key_a is invalidated in laravel::cache!
    let flushed = cache.flush_tags(&["custom:ten".to_owned()]).await.unwrap();
    assert_eq!(flushed, 1);
    assert_eq!(cache.get::<JsonValue>(&key_a).await.unwrap(), None);
    assert_eq!(
        cache.get::<JsonValue>(&key_b).await.unwrap(),
        Some(json!({"secret": "beta"}))
    );

    // Mock-clock travel expires key_b (60s TTL) inside laravel::cache.
    app.travel(61.seconds());
    assert_eq!(cache.get::<JsonValue>(&key_b).await.unwrap(), None);
}

#[tokio::test]
async fn cache_directives_cache_key_and_clear_cache_work_end_to_end() {
    let sdl = r#"
        type Post {
            id: ID!
            slug: String! @cacheKey @rename(attribute: "slug")
            title: String!
            comments: [String!]! @cache(maxAge: 120, private: true, tags: ["comments:all"])
        }

        type UntypedKey {
            id: ID!
            body: String!
        }

        type Query {
            posts: [Post!]! @cache(maxAge: 60)
        }

        type Mutation {
            updatePost(id: ID!, title: String!): Post!
                @clearCache(type: "Post", idSource: { argument: "id" }, field: "comments")
            createPost(title: String!): Post!
                @clearCache(type: "Post", idSource: { field: "slug" })
                @clearCache(type: "Query", field: "posts", tags: ["feed"])
        }
    "#;

    let doc = DocumentAST::from_sdl(sdl).unwrap();
    let schema = doc.validate().unwrap();

    // Parse @cache on Post.comments and Query.posts.
    let comments_field = schema.type_field("Post", "comments").unwrap();
    let comments_cache = CacheDirective::from_field(comments_field)
        .unwrap()
        .expect("@cache on Post.comments");
    assert_eq!(comments_cache.max_age, Some(120));
    assert_eq!(comments_cache.ttl(), Some(Duration::from_secs(120)));
    assert!(comments_cache.private);
    assert_eq!(comments_cache.tags, vec!["comments:all".to_owned()]);

    let posts_field = schema.type_field("Query", "posts").unwrap();
    let posts_cache = CacheDirective::from_field(posts_field)
        .unwrap()
        .expect("@cache on Query.posts");
    assert_eq!(posts_cache.max_age, Some(60));
    assert!(!posts_cache.private);

    // @cacheKey lookup & extract_parent_cache_key (both Map and GraphQLObject).
    assert_eq!(
        find_cache_key_field(&schema, "Post"),
        Some(("slug".to_owned(), "slug".to_owned()))
    );
    assert_eq!(find_cache_key_field(&schema, "UntypedKey"), None);

    let post_obj = ResolvedValue::Object(Arc::new(TestPost {
        id: 7,
        slug: "hello-world".to_owned(),
        title: "Hello".to_owned(),
    }));
    assert_eq!(
        extract_parent_cache_key(&schema, "Post", &post_obj),
        Some("hello-world".to_owned())
    );
    assert_eq!(
        extract_parent_cache_key(&schema, "UntypedKey", &post_obj),
        None
    );

    let post_map = ResolvedValue::from_json(json!({ "id": 7, "slug": "map-slug" }));
    assert_eq!(
        extract_parent_cache_key(&schema, "Post", &post_map),
        Some("map-slug".to_owned())
    );

    // Parse @clearCache directives & execute targeted invalidation.
    let update_field = schema.type_field("Mutation", "updatePost").unwrap();
    let update_clears = ClearCacheDirective::from_field(update_field).unwrap();
    assert_eq!(update_clears.len(), 1);
    assert_eq!(update_clears[0].target_type, "Post");
    assert_eq!(
        update_clears[0].id_source,
        Some(CacheClearIdSource {
            argument: Some("id".to_owned()),
            field: None,
        })
    );
    assert_eq!(update_clears[0].field.as_deref(), Some("comments"));

    let create_field = schema.type_field("Mutation", "createPost").unwrap();
    let create_clears = ClearCacheDirective::from_field(create_field).unwrap();
    assert_eq!(create_clears.len(), 2);

    let cache = QueryCache::default();
    let generator = CacheKeyAndTagsGenerator::new();
    let empty_args = BTreeMap::new();

    let key_post_1_comments = generator.key(&CacheKeyParams {
        user_id: Some("5"),
        is_private: true,
        parent_type: "Post",
        parent_id: Some("1"),
        field_name: "comments",
        args: &empty_args,
        selection_fingerprint: None,
    });
    let key_post_2_comments = generator.key(&CacheKeyParams {
        user_id: Some("5"),
        is_private: true,
        parent_type: "Post",
        parent_id: Some("2"),
        field_name: "comments",
        args: &empty_args,
        selection_fingerprint: None,
    });
    let key_query_posts = generator.key(&CacheKeyParams {
        user_id: None,
        is_private: false,
        parent_type: "Query",
        parent_id: None,
        field_name: "posts",
        args: &empty_args,
        selection_fingerprint: None,
    });

    cache
        .put(
            &key_post_1_comments,
            &json!(["p1-c1"]),
            &generator.tags("Post", Some("1"), "comments"),
            None,
        )
        .await
        .unwrap();
    cache
        .put(
            &key_post_2_comments,
            &json!(["p2-c1"]),
            &generator.tags("Post", Some("2"), "comments"),
            None,
        )
        .await
        .unwrap();
    let mut posts_tags = generator.tags("Query", None, "posts");
    posts_tags.push("feed".to_owned());
    cache
        .put(&key_query_posts, &json!([{"id": 1}]), &posts_tags, None)
        .await
        .unwrap();

    // `updatePost(id: 1)` invalidates only Post(1).comments.
    let mut update_args = BTreeMap::new();
    update_args.insert("id".to_owned(), json!("1"));
    let cleared = update_clears[0]
        .invalidate(&cache, &generator, &update_args, &ResolvedValue::Null)
        .await
        .unwrap();
    assert_eq!(cleared, 1);
    assert_eq!(cache.get::<JsonValue>(&key_post_1_comments).await.unwrap(), None);
    assert_eq!(
        cache.get::<JsonValue>(&key_post_2_comments).await.unwrap(),
        Some(json!(["p2-c1"]))
    );

    // `createPost` resolves `post_obj` (slug = "hello-world") and flushes Query.posts + "feed".
    let create_cleared = create_clears[1]
        .invalidate(&cache, &generator, &BTreeMap::new(), &post_obj)
        .await
        .unwrap();
    assert_eq!(create_cleared, 1);
    assert_eq!(cache.get::<JsonValue>(&key_query_posts).await.unwrap(), None);
    assert_eq!(
        create_clears[0].resolve_id(&BTreeMap::new(), &post_obj),
        Some("hello-world".to_owned())
    );
}

#[test]
fn cache_directive_rejects_negative_max_age_and_invalid_clear_cache() {
    let bad_cache_sdl = "type Query { a: String @cache(maxAge: -5) }";
    let doc = DocumentAST::from_sdl(bad_cache_sdl).unwrap();
    let schema = doc.validate().unwrap();
    let field = schema.type_field("Query", "a").unwrap();
    assert!(CacheDirective::from_field(field).is_err());

    let bad_clear_sdl = r#"
        type Query { ping: String }
        type Mutation {
            m: Boolean @clearCache(type: "Post", idSource: { argument: "id", field: "id" })
        }
    "#;
    let doc2 = DocumentAST::from_sdl(bad_clear_sdl).unwrap();
    let schema2 = doc2.validate().unwrap();
    let m_field = schema2.type_field("Mutation", "m").unwrap();
    assert!(ClearCacheDirective::from_field(m_field).is_err());
}

#[tokio::test]
async fn cache_control_collector_computes_min_max_age_strictest_scope_and_inherit_max_age() {
    let sdl = r#"
        interface Node @cacheControl(maxAge: 300) {
            id: ID!
        }

        type Author @cacheControl(maxAge: 30, scope: PRIVATE) {
            id: ID!
            name: String! @cacheControl(inheritMaxAge: true)
        }

        type Article implements Node @cacheControl(maxAge: 120) {
            id: ID!
            title: String! @cacheControl(inheritMaxAge: true)
            author: Author!
        }

        union SearchResult @cacheControl(maxAge: 45, scope: PUBLIC) = Article | Author

        type Query {
            article: Article @cacheControl(maxAge: 60, scope: PUBLIC)
            search: [SearchResult!]!
            uncached: String @cacheControl(maxAge: 0)
        }
    "#;

    let doc = DocumentAST::from_sdl(sdl).unwrap();
    let schema = doc.validate().unwrap();

    // Parse directives on field, object, interface, and union.
    let article_field_dir = CacheControlDirective::from_field(
        schema.type_field("Query", "article").unwrap(),
    )
    .unwrap()
    .expect("Query.article @cacheControl");
    assert_eq!(article_field_dir.max_age, Some(60));
    assert_eq!(article_field_dir.scope, Some(CacheControlScope::Public));
    assert!(!article_field_dir.inherit_max_age);

    let node_dir = CacheControlDirective::from_extended_type(
        schema.types.get("Node").unwrap(),
    )
    .unwrap()
    .expect("Node @cacheControl");
    assert_eq!(node_dir.max_age, Some(300));

    let union_dir = CacheControlDirective::from_extended_type(
        schema.types.get("SearchResult").unwrap(),
    )
    .unwrap()
    .expect("SearchResult @cacheControl");
    assert_eq!(union_dir.max_age, Some(45));
    assert_eq!(union_dir.scope, Some(CacheControlScope::Public));

    // Empty collector returns None.
    let cc = CacheControl::new();
    assert_eq!(cc.to_header_value(), None);

    // Public maxAge=60 -> "public, max-age=60"
    let root_eff = cc.apply_directive(&article_field_dir, None);
    assert_eq!(root_eff, Some(60));
    assert_eq!(cc.to_header_value().as_deref(), Some("public, max-age=60"));

    // Article object has maxAge=120 -> min(60, 120) = 60, effective stays 60.
    let article_obj_dir = CacheControlDirective::from_extended_type(
        schema.types.get("Article").unwrap(),
    )
    .unwrap()
    .unwrap();
    let article_eff = cc.apply_directive(&article_obj_dir, root_eff);
    assert_eq!(article_eff, Some(60));

    // Article.title has inheritMaxAge: true -> keeps 60.
    let title_dir = CacheControlDirective::from_field(
        schema.type_field("Article", "title").unwrap(),
    )
    .unwrap()
    .unwrap();
    let title_eff = cc.apply_directive(&title_dir, article_eff);
    assert_eq!(title_eff, Some(60));
    assert_eq!(cc.to_header_value().as_deref(), Some("public, max-age=60"));

    // Author object has maxAge=30, scope=PRIVATE -> narrows Public -> Private and min(60, 30) = 30.
    let author_dir = CacheControlDirective::from_extended_type(
        schema.types.get("Author").unwrap(),
    )
    .unwrap()
    .unwrap();
    let author_eff = cc.apply_directive(&author_dir, article_eff);
    assert_eq!(author_eff, Some(30));
    assert_eq!(cc.to_header_value().as_deref(), Some("private, max-age=30"));

    // Author.name has inheritMaxAge: true -> inherits 30 from Author.
    let name_dir = CacheControlDirective::from_field(
        schema.type_field("Author", "name").unwrap(),
    )
    .unwrap()
    .unwrap();
    assert_eq!(cc.apply_directive(&name_dir, author_eff), Some(30));

    // Subsequent Public directive does NOT widen Private back to Public.
    cc.apply_directive(&union_dir, None);
    assert!(cc.is_private());
    assert_eq!(cc.to_header_value().as_deref(), Some("private, max-age=30"));

    // maxAge=0 with Private -> "no-cache, private".
    let uncached_dir = CacheControlDirective::from_field(
        schema.type_field("Query", "uncached").unwrap(),
    )
    .unwrap()
    .unwrap();
    cc.apply_directive(&uncached_dir, None);
    assert_eq!(cc.to_header_value().as_deref(), Some("no-cache, private"));

    // maxAge=0 with Public -> "no-cache".
    let cc_public_zero = CacheControl::new();
    cc_public_zero.set_public();
    cc_public_zero.add_max_age(0);
    assert_eq!(
        cc_public_zero.to_header_value().as_deref(),
        Some("no-cache")
    );

    // set_private() alone without maxAge -> "no-cache, private".
    let cc_private_only = CacheControl::new();
    cc_private_only.set_private();
    assert_eq!(
        cc_private_only.to_header_value().as_deref(),
        Some("no-cache, private")
    );

    // Concurrent updates across tasks remain thread-safe and deterministic.
    let shared = CacheControl::new();
    let mut handles = Vec::new();
    for age in [120_u64, 45, 90, 15, 60] {
        let cloned = shared.clone();
        handles.push(tokio::spawn(async move {
            cloned.add_max_age(age);
            if age == 45 {
                cloned.set_private();
            } else {
                cloned.set_public();
            }
        }));
    }
    for h in handles {
        h.await.unwrap();
    }
    assert_eq!(shared.max_age(), Some(15));
    assert_eq!(shared.scope(), Some(CacheControlScope::Private));
    assert_eq!(shared.to_header_value().as_deref(), Some("private, max-age=15"));

    // Sanity check ExtendedType match on Interface.
    assert!(matches!(
        schema.types.get("Node"),
        Some(ExtendedType::Interface(_))
    ));
}

#[tokio::test]
async fn query_cache_strict_context_mode_rejects_missing_laravel_context() {
    let strict_cache = QueryCache::strict(QueryCacheConfig::default());
    assert_eq!(strict_cache.fallback_mode(), CacheFallbackMode::StrictContext);
    assert!(strict_cache.is_strict_context());

    let get_err = strict_cache.get::<JsonValue>("missing-ctx-key").await.unwrap_err();
    assert!(get_err.to_string().contains("strict context mode"));

    let put_err = strict_cache
        .put("missing-ctx-key", &json!("val"), &[], None)
        .await
        .unwrap_err();
    assert!(put_err.to_string().contains("strict context mode"));

    let toggled = strict_cache.with_strict_context(false);
    assert_eq!(toggled.fallback_mode(), CacheFallbackMode::AllowInMemoryFallback);
    toggled
        .put("ok-key", &json!("val"), &[], None)
        .await
        .expect("fallback allowed when strict mode disabled");
    assert_eq!(
        toggled.get::<JsonValue>("ok-key").await.unwrap(),
        Some(json!("val"))
    );
}
