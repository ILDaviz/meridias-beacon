//! Sample users, tags, posts, comments, and pivot records seeder.

use laravel::Application;
use laravel::db::{col, seeder, table, values};
use laravel::model::create;

use crate::models::{Comment, Post, Tag, User};

/// Deterministic IDs loaded after [`seed_blog`] populates the database.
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

impl SeededBlog {
    /// Loads the seeded record IDs within an active [`Application`] database scope.
    pub async fn load(app: &Application) -> laravel::Result<Self> {
        let mut out = None;
        app.scope(async || {
            let admin = User::query()
                .filter(col("api_token").eq("tok-admin"))
                .first()
                .await?
                .expect("seeded admin user");
            let editor = User::query()
                .filter(col("api_token").eq("tok-editor"))
                .first()
                .await?
                .expect("seeded editor user");
            let reader = User::query()
                .filter(col("api_token").eq("tok-reader"))
                .first()
                .await?
                .expect("seeded reader user");
            let published_post = Post::query()
                .filter(col("title").eq("Rust GraphQL Guide"))
                .first()
                .await?
                .expect("seeded published post");
            let admin_post = Post::query()
                .filter(col("title").eq("Reverb Subscriptions Deep Dive"))
                .first()
                .await?
                .expect("seeded admin post");
            let draft_post = Post::query()
                .filter(col("title").eq("Upcoming Draft"))
                .first()
                .await?
                .expect("seeded draft post");
            let rust_tag = Tag::query()
                .filter(col("slug").eq("rust"))
                .first()
                .await?
                .expect("seeded rust tag");
            let graphql_tag = Tag::query()
                .filter(col("slug").eq("graphql"))
                .first()
                .await?
                .expect("seeded graphql tag");

            out = Some(Self {
                admin_id: admin.id,
                editor_id: editor.id,
                reader_id: reader.id,
                published_post_id: published_post.id,
                admin_post_id: admin_post.id,
                draft_post_id: draft_post.id,
                rust_tag_id: rust_tag.id,
                graphql_tag_id: graphql_tag.id,
            });
            Ok::<(), laravel::Error>(())
        })
        .await?;

        Ok(out.expect("seeded blog IDs loaded"))
    }
}

/// Default database seeder registering initial blog users, posts, comments, tags, and pivots.
#[seeder(default)]
pub async fn seed_blog() -> laravel::Result<()> {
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
    let _draft = create!(Post {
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

    table("post_tag")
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

    Ok(())
}
