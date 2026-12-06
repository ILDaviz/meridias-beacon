#![forbid(unsafe_code)]
#![warn(missing_docs, missing_debug_implementations)]
//! Complete Blog API example for `lighthouse-rust` on SQLite and Laravel Reverb.
//!
//! Demonstrates all five core application pillars:
//! 1. Authentication & authorization (`@guard`, `@auth`, `@whereAuth`, `#[lighthouse::policy]` + `@can*`)
//! 2. Pagination (`@paginate` `PAGINATOR` and `CONNECTION`)
//! 3. Nested mutations (`@create`, `@update`, `@delete` with `BelongsTo`, `HasMany`, `BelongsToMany`)
//! 4. Dynamic filtering & sorting (`@whereConditions`, `@whereHasConditions`, `@orderBy`)
//! 5. Real-time subscriptions over Laravel Reverb (`@subscription`, `@broadcast`, `#[lighthouse::subscription]`)

use std::sync::Arc;

use async_trait::async_trait;
use laravel::Application;
use laravel::auth::{Access, policy as laravel_policy};
use laravel::config::broadcasting::Reverb as ReverbSettings;
use laravel::db::{DatabaseManager, col, values};
use laravel::foundation::ApplicationBuilder;
use laravel::model::{BelongsTo, BelongsToMany, HasMany, create, model};
use lighthouse::auth::AuthenticatedUser;
use lighthouse::config::SubscriptionsConfig;
use lighthouse::error::LighthouseError;
use lighthouse::execution::{GraphQLContext, ResolveInfo, ResolvedValue};
use lighthouse::provider::LighthouseServiceProvider;
use lighthouse::subscriptions::{GraphQLSubscription, ReverbBroadcaster, Subscriber};
use serde_json::Value as JsonValue;

/// Embedded GraphQL SDL loaded from `graphql/schema.graphql`.
///
/// Compiled and expanded by `SchemaBuilder` at provider boot so `_` placeholders
/// (`@whereConditions`, `@whereHasConditions`, `@orderBy`) and `@paginate` are
/// rewritten prior to validation.
pub const BLOG_SCHEMA_SDL: &str = include_str!("../graphql/schema.graphql");

/// Blog author/reader user model stored in the `users` table.
#[lighthouse::model]
#[model(table = "users")]
pub struct User {
    /// Primary key.
    pub id: i64,
    /// Display name.
    pub name: String,
    /// Email address.
    pub email: String,
    /// Authorization role (`"admin"`, `"editor"`, or `"reader"`).
    pub role: String,
    /// Bearer token checked by the `"bearer"` authentication guard.
    pub api_token: String,

    /// Posts authored by this user.
    #[has_many(foreign_key = "author_id", local_key = "id")]
    pub posts: HasMany<Post>,

    /// Comments authored by this user.
    #[has_many(foreign_key = "author_id", local_key = "id")]
    pub comments: HasMany<Comment>,
}

/// Blog post model stored in the `posts` table.
#[lighthouse::model]
#[model(table = "posts")]
pub struct Post {
    /// Primary key.
    pub id: i64,
    /// Optional foreign key referencing `users.id`.
    pub author_id: Option<i64>,
    /// Post title.
    pub title: String,
    /// Post markdown/text body.
    pub body: String,
    /// Whether the post is publicly visible.
    pub published: bool,
    /// Total view counter.
    pub views: i64,
    /// Internal editorial note restricted by `PostPolicy::view_internal_note`.
    pub internal_note: Option<String>,

    /// Author relationship.
    #[belongs_to(foreign_key = "author_id", owner_key = "id")]
    pub author: BelongsTo<Option<User>>,

    /// Comments attached to this post.
    #[has_many(foreign_key = "post_id", local_key = "id")]
    pub comments: HasMany<Comment>,

    /// Tags attached to this post via the `post_tag` pivot table.
    #[belongs_to_many(
        table = "post_tag",
        foreign_join_key = "post_id",
        related_join_key = "tag_id"
    )]
    #[lighthouse(relation(pivot_columns = ["featured"]))]
    pub tags: BelongsToMany<Tag>,
}

/// Blog comment model stored in the `comments` table.
#[lighthouse::model]
#[model(table = "comments")]
pub struct Comment {
    /// Primary key.
    pub id: i64,
    /// Parent post ID.
    pub post_id: i64,
    /// Comment author ID.
    pub author_id: i64,
    /// Comment text.
    pub body: String,

    /// Parent post relationship.
    #[belongs_to(foreign_key = "post_id", owner_key = "id")]
    pub post: BelongsTo<Post>,

    /// Comment author relationship.
    #[belongs_to(foreign_key = "author_id", owner_key = "id")]
    pub author: BelongsTo<User>,
}

/// Blog tag model stored in the `tags` table.
#[lighthouse::model]
#[model(table = "tags")]
pub struct Tag {
    /// Primary key.
    pub id: i64,
    /// Human-readable tag name.
    pub name: String,
    /// URL-friendly slug.
    pub slug: String,

    /// Posts associated with this tag.
    #[belongs_to_many(
        table = "post_tag",
        foreign_join_key = "tag_id",
        related_join_key = "post_id"
    )]
    #[lighthouse(relation(pivot_columns = ["featured"]))]
    pub posts: BelongsToMany<Post>,
}

/// Authorization policy governing [`Post`] queries, mutations, and private fields.
#[derive(Debug, Default)]
pub struct PostPolicy;

#[lighthouse::policy(name = "PostPolicy", model = "Post")]
#[laravel_policy]
impl PostPolicy {
    /// Admins bypass all post policy checks.
    pub fn before(user: &User) -> Option<bool> {
        (user.role == "admin").then_some(true)
    }

    /// Published posts are public; drafts are visible only to their author.
    pub fn view(user: Option<&User>, post: &Post) -> Access {
        if post.published {
            return Access::allow();
        }
        if let Some(u) = user
            && post.author_id == Some(u.id)
        {
            return Access::allow();
        }
        Access::deny("Only the author or an admin may view an unpublished draft.")
    }

    /// Editors and admins may create posts.
    pub fn create(user: &User) -> Access {
        if user.role == "editor" {
            Access::allow()
        } else {
            Access::deny("Only editors or admins may create posts.")
        }
    }

    /// Authors may update their own posts.
    pub fn update(user: &User, post: &Post) -> Access {
        if post.author_id == Some(user.id) {
            Access::allow()
        } else {
            Access::deny("You do not own this post.")
        }
    }

    /// Authors may delete their own posts.
    pub fn delete(user: &User, post: &Post) -> Access {
        if post.author_id == Some(user.id) {
            Access::allow()
        } else {
            Access::deny("You do not own this post.")
        }
    }

    /// Only the post author (or admin via `before`) can read `Post.internal_note`.
    pub fn view_internal_note(user: &User, post: &Post) -> Access {
        if post.author_id == Some(user.id) {
            Access::allow()
        } else {
            Access::deny("Only the author can read internal editorial notes.")
        }
    }
}

/// Real-time Reverb subscription for newly published or updated posts.
#[derive(Debug, Clone, Default)]
#[lighthouse::subscription(name = "postPublished")]
pub struct PostPublishedSubscription;

#[async_trait]
impl GraphQLSubscription for PostPublishedSubscription {
    fn name(&self) -> &str {
        "postPublished"
    }

    async fn authorize(
        &self,
        _subscriber: &Subscriber,
        ctx: &dyn GraphQLContext,
    ) -> lighthouse::Result<bool> {
        if ctx.user_id().is_some() {
            return Ok(true);
        }
        Ok(authenticate_bearer_from_ctx(ctx).await?.is_some())
    }

    async fn filter(
        &self,
        subscriber: &Subscriber,
        root: &JsonValue,
    ) -> lighthouse::Result<bool> {
        let is_published = root
            .get("published")
            .and_then(JsonValue::as_bool)
            .unwrap_or(false);
        if !is_published {
            return Ok(false);
        }
        if let Some(target_author) = subscriber.args.get("authorId").and_then(JsonValue::as_i64) {
            return Ok(root.get("author_id").and_then(JsonValue::as_i64) == Some(target_author));
        }
        Ok(true)
    }

    async fn resolve(
        &self,
        root: &JsonValue,
        _info: &ResolveInfo,
        _ctx: &dyn GraphQLContext,
    ) -> lighthouse::Result<ResolvedValue> {
        if let Some(id) = root
            .get("id")
            .and_then(|v| v.as_i64().or_else(|| v.as_str().and_then(|s| s.parse().ok())))
            && let Some(post) = Post::query()
                .filter(col("id").eq(id))
                .first()
                .await
                .map_err(|e| LighthouseError::Execution(e.to_string()))?
        {
            return Ok(ResolvedValue::Object(Arc::new(post)));
        }
        Ok(ResolvedValue::from_json(root.clone()))
    }

    fn encode_topic(&self, subscriber: &Subscriber) -> String {
        if let Some(author_id) = subscriber.args.get("authorId").and_then(JsonValue::as_i64) {
            format!("POST_PUBLISHED:{author_id}")
        } else {
            "POST_PUBLISHED".to_owned()
        }
    }

    fn decode_topic(&self, _field_name: &str, root: &JsonValue) -> String {
        if let Some(author_id) = root.get("author_id").and_then(JsonValue::as_i64) {
            format!("POST_PUBLISHED:{author_id}")
        } else {
            "POST_PUBLISHED".to_owned()
        }
    }
}

async fn authenticate_bearer_from_ctx(
    ctx: &dyn GraphQLContext,
) -> lighthouse::Result<Option<User>> {
    let Some(token) = ctx
        .request_headers()
        .and_then(|h| h.get("authorization"))
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.strip_prefix("Bearer "))
        .map(str::to_owned)
    else {
        return Ok(None);
    };

    User::query()
        .filter(col("api_token").eq(token))
        .first()
        .await
        .map_err(|e| LighthouseError::Execution(e.to_string()))
}

/// Builds the [`LighthouseServiceProvider`] configured for the Blog API.
#[must_use]
pub fn blog_lighthouse_provider() -> LighthouseServiceProvider {
    let reverb = ReverbBroadcaster::new(ReverbSettings::new(
        "blog-app",
        "blog-reverb-key",
        "blog-reverb-secret",
    ));

    LighthouseServiceProvider::new()
        .schema_sdl(BLOG_SCHEMA_SDL)
        .guards(vec!["bearer".to_owned()])
        .subscriptions(SubscriptionsConfig {
            broadcaster: "reverb".to_owned(),
            storage: "cache".to_owned(),
            version: 2,
            queue_broadcasts: false,
            ..Default::default()
        })
        .with_subscription_broadcaster(Arc::new(reverb))
        .register_guard_fn("bearer", |ctx| {
            Box::pin(async move {
                let user = authenticate_bearer_from_ctx(ctx).await?;
                Ok(user.map(|u| AuthenticatedUser::from_object(u.id.to_string(), "bearer", u)))
            })
        })
        .register_model::<User>()
        .register_model::<Post>()
        .register_model::<Comment>()
        .register_model::<Tag>()
        .register_policy::<PostPolicy>()
        .register_subscription::<PostPublishedSubscription>()
}

/// Configures a production/CLI [`ApplicationBuilder`] backed by SQLite.
pub fn configure_blog_app() -> ApplicationBuilder {
    Application::configure()
        .with_envs([
            ("DB_CONNECTION", "sqlite"),
            ("DATABASE_URL", "sqlite::memory:"),
        ])
        .with_providers(|providers| {
            providers.add(blog_lighthouse_provider());
        })
}

/// Creates an isolated [`Application`] instance for `#[laravel::test]` integration tests.
#[must_use]
pub fn create_test_app() -> Application {
    Application::configure()
        .for_testing(env!("CARGO_MANIFEST_DIR"))
        .with_envs([
            ("DB_CONNECTION", "sqlite"),
            ("DATABASE_URL", "sqlite::memory:"),
        ])
        .with_providers(|providers| {
            providers.add(blog_lighthouse_provider());
        })
        .create()
}

/// Creates the SQLite schema tables (`users`, `posts`, `comments`, `tags`, `post_tag`)
/// using an already-resolved [`DatabaseManager`].
pub async fn setup_database_on(db: &DatabaseManager) -> laravel::Result<()> {
    let conn = db.default_connection()?;

    conn.schema()
        .create("users", |table| {
            table.id();
            table.string("name");
            table.string("email");
            table.string("role");
            table.string("api_token");
        })
        .await?;

    conn.schema()
        .create("posts", |table| {
            table.id();
            table.integer("author_id").nullable();
            table.string("title");
            table.text("body");
            table.boolean("published");
            table.integer("views");
            table.text("internal_note").nullable();
        })
        .await?;

    conn.schema()
        .create("comments", |table| {
            table.id();
            table.integer("post_id");
            table.integer("author_id");
            table.text("body");
        })
        .await?;

    conn.schema()
        .create("tags", |table| {
            table.id();
            table.string("name");
            table.string("slug");
        })
        .await?;

    conn.schema()
        .create("post_tag", |table| {
            table.integer("post_id");
            table.integer("tag_id");
            table.boolean("featured").nullable();
        })
        .await?;

    Ok(())
}

/// Creates the SQLite schema tables (`users`, `posts`, `comments`, `tags`, `post_tag`).
pub async fn setup_database(app: &Application) -> laravel::Result<()> {
    let db = app.resolve::<DatabaseManager>().await;
    setup_database_on(&db).await
}

/// Seed data IDs returned by [`seed_sample_data`] for deterministic test assertions.
#[derive(Debug, Clone)]
pub struct SeededBlog {
    /// Admin user ID (`token: "tok-admin"`).
    pub admin_id: i64,
    /// Editor user ID (`token: "tok-editor"`).
    pub editor_id: i64,
    /// Reader user ID (`token: "tok-reader"`).
    pub reader_id: i64,
    /// First published post ID (authored by editor).
    pub published_post_id: i64,
    /// Second published post ID (authored by admin).
    pub admin_post_id: i64,
    /// Draft post ID (authored by editor, `published = false`).
    pub draft_post_id: i64,
    /// Rust tag ID.
    pub rust_tag_id: i64,
    /// GraphQL tag ID.
    pub graphql_tag_id: i64,
}

/// Populates sample users, tags, posts, comments, and pivot rows within an active application context.
pub async fn seed_sample_data_on(db: &DatabaseManager) -> laravel::Result<SeededBlog> {
    let admin = create!(User {
        name: "Alice Admin",
        email: "alice@blog.test",
        role: "admin",
        api_token: "tok-admin",
    })
    .await?;
    let editor = create!(User {
        name: "Bob Editor",
        email: "bob@blog.test",
        role: "editor",
        api_token: "tok-editor",
    })
    .await?;
    let reader = create!(User {
        name: "Carol Reader",
        email: "carol@blog.test",
        role: "reader",
        api_token: "tok-reader",
    })
    .await?;

    let rust_tag = create!(Tag {
        name: "Rust",
        slug: "rust",
    })
    .await?;
    let graphql_tag = create!(Tag {
        name: "GraphQL",
        slug: "graphql",
    })
    .await?;

    let post1 = create!(Post {
        author_id: Some(editor.id),
        title: "Rust GraphQL Guide",
        body: "SDL-first GraphQL on Laravel Rust.",
        published: true,
        views: 150,
        internal_note: Some("Editor secret note".to_owned()),
    })
    .await?;
    let post2 = create!(Post {
        author_id: Some(admin.id),
        title: "Reverb Subscriptions Deep Dive",
        body: "Streaming live GraphQL updates.",
        published: true,
        views: 320,
        internal_note: Some("Admin secret note".to_owned()),
    })
    .await?;
    let draft = create!(Post {
        author_id: Some(editor.id),
        title: "Upcoming Draft",
        body: "Work in progress.",
        published: false,
        views: 5,
        internal_note: Some("Draft note".to_owned()),
    })
    .await?;

    let _c1 = create!(Comment {
        post_id: post1.id,
        author_id: reader.id,
        body: "Great introduction to Lighthouse!",
    })
    .await?;
    let _c2 = create!(Comment {
        post_id: post2.id,
        author_id: editor.id,
        body: "Reverb integration is super clean.",
    })
    .await?;

    let conn = db.default_connection()?;
    conn.table("post_tag")
        .insert([
            values! {
                post_id: post1.id,
                tag_id: rust_tag.id,
                featured: true,
            },
            values! {
                post_id: post1.id,
                tag_id: graphql_tag.id,
                featured: false,
            },
        ])
        .await?;

    Ok(SeededBlog {
        admin_id: admin.id,
        editor_id: editor.id,
        reader_id: reader.id,
        published_post_id: post1.id,
        admin_post_id: post2.id,
        draft_post_id: draft.id,
        rust_tag_id: rust_tag.id,
        graphql_tag_id: graphql_tag.id,
    })
}

/// Populates sample users, tags, posts, comments, and pivot rows on `app`.
pub async fn seed_sample_data(app: &Application) -> laravel::Result<SeededBlog> {
    let db = app.resolve::<DatabaseManager>().await;
    let mut seeded = None;
    app.scope(async || {
        seeded = Some(seed_sample_data_on(&db).await?);
        Ok::<(), laravel::Error>(())
    })
    .await?;

    Ok(seeded.expect("seeded blog data"))
}
