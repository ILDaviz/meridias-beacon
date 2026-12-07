#![forbid(unsafe_code)]
#![warn(missing_docs, missing_debug_implementations)]
//! End-to-end `#[laravel::test]` integration suite for `examples/blog-api`.

use blog_api::app::create_test_app;
use blog_api::database::seeders::SeededBlog;
use laravel::Application;
use laravel::testing::{MakesConsoleRequests, MakesHttpRequests};
use meridias_beacon::testing::{GraphQLTestResponseExt, MakesGraphQLRequests, SubscriptionTestHelper};
use serde_json::{Value as JsonValue, json};

async fn migrate_and_seed(app: &Application) -> SeededBlog {
    app.command("migrate --seed").await.assert_successful();
    SeededBlog::load(app).await.expect("load seeded IDs")
}

fn json_id(value: &JsonValue) -> String {
    value
        .as_str()
        .map(str::to_owned)
        .or_else(|| value.as_i64().map(|n| n.to_string()))
        .unwrap_or_else(|| panic!("expected ID string or integer, got {value}"))
}

#[laravel::test(app = create_test_app)]
async fn auth_guards_where_auth_and_policies_enforce_access_control(app: Application) {
    let seeded = migrate_and_seed(&app).await;

    // 1. `@auth` returns null for guests and the authenticated user when Bearer token is sent.
    app.graphql("{ me { id name role } }")
        .await
        .assert_graphql_ok()
        .assert_graphql_data_path("me", JsonValue::Null);

    app.graphql("{ me { id name role } }")
        .header("authorization", "Bearer tok-editor")
        .await
        .assert_graphql_ok()
        .assert_graphql_data_path("me.name", "Bob Editor")
        .assert_graphql_data_path("me.role", "editor");

    // 2. `@guard` + `@whereAuth(column: "author_id")` blocks guests and scopes `myPosts` to caller.
    app.graphql("{ myPosts { id title } }")
        .await
        .assert_graphql_error_category("authentication");

    let editor_posts = app
        .graphql("{ myPosts { id title published } }")
        .header("authorization", "Bearer tok-editor")
        .await;
    editor_posts.assert_graphql_ok();
    let editor_list = editor_posts.graphql_data()["myPosts"]
        .as_array()
        .expect("myPosts array")
        .clone();
    assert_eq!(editor_list.len(), 2);

    // 3. `@canResolved(ability: "view")` lets guests read published posts, blocks drafts for guests/readers,
    //    and allows the author or admin to read drafts.
    app.graphql(format!(
        "{{ post(id: \"{}\") {{ id title postTitle }} }}",
        seeded.published_post_id
    ))
    .await
    .assert_graphql_ok()
    .assert_graphql_data_path("post.title", "Rust GraphQL Guide")
    .assert_graphql_data_path("post.postTitle", "Rust GraphQL Guide");

    app.graphql(format!("{{ post(id: \"{}\") {{ id title }} }}", seeded.draft_post_id))
        .header("authorization", "Bearer tok-reader")
        .await
        .assert_graphql_error_category("authorization");

    app.graphql(format!("{{ post(id: \"{}\") {{ id title }} }}", seeded.draft_post_id))
        .header("authorization", "Bearer tok-editor")
        .await
        .assert_graphql_ok()
        .assert_graphql_data_path("post.title", "Upcoming Draft");

    // 4. `@canRoot(ability: "view_internal_note")` protects `Post.internal_note` per field.
    app.graphql(format!(
        "{{ post(id: \"{}\") {{ id title internal_note }} }}",
        seeded.published_post_id
    ))
    .header("authorization", "Bearer tok-reader")
    .await
    .assert_graphql_error_category("authorization");

    app.graphql(format!(
        "{{ post(id: \"{}\") {{ id title internal_note }} }}",
        seeded.published_post_id
    ))
    .header("authorization", "Bearer tok-admin")
    .await
    .assert_graphql_ok()
    .assert_graphql_data_path("post.internal_note", "Editor secret note");

    // 5. `@canModel(ability: "create")` denies readers and allows editors/admins.
    app.graphql(
        r#"mutation {
            createPost(input: {
                title: "Blocked Post",
                body: "Not allowed",
                published: true
            }) { id }
        }"#,
    )
    .header("authorization", "Bearer tok-reader")
    .await
    .assert_graphql_error_category("authorization");

    // 6. `@canFind(ability: "update")` denies updating someone else's post, allows owner or admin.
    app.graphql(format!(
        r#"mutation {{
            updatePost(input: {{ id: "{}", title: "Hijacked" }}) {{ id title }}
        }}"#,
        seeded.admin_post_id
    ))
    .header("authorization", "Bearer tok-editor")
    .await
    .assert_graphql_error_category("authorization");
}

#[laravel::test(app = create_test_app)]
async fn pagination_paginator_and_connection_with_nested_relations(app: Application) {
    let _seeded = migrate_and_seed(&app).await;

    // 1. `PAGINATOR` page 1 (`first: 1, page: 1`) ordered by `VIEWS DESC`.
    //    `scopes: ["published"]` hides unpublished drafts (`total` == 2, not 3),
    //    and `@count(relation: "comments")` resolves `comments_count` in batched SQL.
    let page1 = app
        .graphql(
            r#"{
                posts(
                    first: 1
                    page: 1
                    orderBy: [{ column: VIEWS, order: DESC }]
                ) {
                    paginatorInfo {
                        count
                        currentPage
                        hasMorePages
                        lastPage
                        perPage
                        total
                    }
                    data {
                        id
                        title
                        views
                        comments_count
                        author { name }
                        comments { body }
                        tags {
                            name
                            pivot { featured }
                        }
                    }
                }
            }"#,
        )
        .await;
    page1.assert_graphql_ok();
    page1
        .assert_graphql_data_path("posts.paginatorInfo.count", 1)
        .assert_graphql_data_path("posts.paginatorInfo.currentPage", 1)
        .assert_graphql_data_path("posts.paginatorInfo.hasMorePages", true)
        .assert_graphql_data_path("posts.paginatorInfo.total", 2)
        .assert_graphql_data_path("posts.data.0.title", "Reverb Subscriptions Deep Dive")
        .assert_graphql_data_path("posts.data.0.comments_count", 1)
        .assert_graphql_data_path("posts.data.0.author.name", "Alice Admin");

    // 2. Relay `CONNECTION` cursor pagination (`first: 1`) also enforces `scopes: ["published"]`.
    let conn1 = app
        .graphql(
            r#"{
                postsConnection(
                    first: 1
                    orderBy: [{ column: ID, order: ASC }]
                ) {
                    pageInfo {
                        hasNextPage
                        hasPreviousPage
                        startCursor
                        endCursor
                        total
                    }
                    edges {
                        cursor
                        node {
                            id
                            title
                            tags {
                                name
                                pivot { featured }
                            }
                        }
                    }
                }
            }"#,
        )
        .await;
    conn1.assert_graphql_ok();
    conn1
        .assert_graphql_data_path("postsConnection.pageInfo.hasNextPage", true)
        .assert_graphql_data_path("postsConnection.pageInfo.hasPreviousPage", false)
        .assert_graphql_data_path("postsConnection.pageInfo.total", 2)
        .assert_graphql_data_path("postsConnection.edges.0.node.title", "Rust GraphQL Guide")
        .assert_graphql_data_path("postsConnection.edges.0.node.tags.0.name", "Rust")
        .assert_graphql_data_path("postsConnection.edges.0.node.tags.0.pivot.featured", 1);

    let end_cursor = conn1.graphql_data()["postsConnection"]["pageInfo"]["endCursor"]
        .as_str()
        .expect("endCursor")
        .to_owned();

    let conn2 = app
        .graphql_with_variables(
            r#"query($after: String) {
                postsConnection(
                    first: 2
                    after: $after
                    orderBy: [{ column: ID, order: ASC }]
                ) {
                    pageInfo {
                        hasNextPage
                        hasPreviousPage
                    }
                    edges {
                        node {
                            title
                        }
                    }
                }
            }"#,
            json!({ "after": end_cursor }),
        )
        .await;
    conn2.assert_graphql_ok();
    conn2
        .assert_graphql_data_path("postsConnection.pageInfo.hasNextPage", false)
        .assert_graphql_data_path("postsConnection.pageInfo.hasPreviousPage", true)
        .assert_graphql_data_path(
            "postsConnection.edges.0.node.title",
            "Reverb Subscriptions Deep Dive",
        );

    // 3. `SecurityConfig` (`max_query_depth: 7`) blocks recursive relation DoS queries.
    app.graphql(
        r#"{
            posts {
                data {
                    comments {
                        post {
                            comments {
                                post {
                                    comments {
                                        post {
                                            id
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }"#,
    )
    .await
    .assert_graphql_error("depth");
}

#[laravel::test(app = create_test_app)]
async fn where_conditions_where_has_conditions_and_order_by(app: Application) {
    let _seeded = migrate_and_seed(&app).await;

    // 1. `@whereConditions` (`OR`) + relation `@orderBy` (`author.name ASC`),
    //    automatically scoped to `published = true` via `@paginate(scopes: ["published"])`.
    let filtered = app
        .graphql(
            r#"{
                posts(
                    where: {
                        OR: [
                            { column: VIEWS, operator: GTE, value: 300 }
                            { column: TITLE, operator: LIKE, value: "%Guide%" }
                        ]
                    }
                    orderBy: [
                        { author: { column: NAME }, order: ASC }
                    ]
                ) {
                    data {
                        title
                        views
                        author { name }
                    }
                }
            }"#,
        )
        .await;
    filtered.assert_graphql_ok();
    filtered
        .assert_graphql_data_path("posts.data.0.author.name", "Alice Admin")
        .assert_graphql_data_path("posts.data.0.title", "Reverb Subscriptions Deep Dive")
        .assert_graphql_data_path("posts.data.1.author.name", "Bob Editor")
        .assert_graphql_data_path("posts.data.1.title", "Rust GraphQL Guide");

    // 2. `@whereHasConditions` filtering posts by matching comment body
    let with_comment = app
        .graphql(
            r#"{
                posts(
                    hasComments: {
                        condition: { column: BODY, operator: LIKE, value: "%Reverb%" }
                    }
                ) {
                    data {
                        title
                        comments { body }
                    }
                }
            }"#,
        )
        .await;
    with_comment.assert_graphql_ok();
    let items = with_comment.graphql_data()["posts"]["data"]
        .as_array()
        .expect("filtered array")
        .clone();
    assert_eq!(items.len(), 1);
    assert_eq!(items[0]["title"], json!("Reverb Subscriptions Deep Dive"));
}

#[laravel::test(app = create_test_app)]
async fn nested_mutations_validation_and_reverb_subscriptions(app: Application) {
    let seeded = migrate_and_seed(&app).await;
    let helper = SubscriptionTestHelper::from_app(&app).await;

    // 1. Validation (`@rules`) rejects titles shorter than 3 chars.
    app.graphql(
        r#"mutation {
            createPost(input: {
                title: "Hi"
                body: "Too short"
                published: true
            }) { id }
        }"#,
    )
    .header("authorization", "Bearer tok-editor")
    .await
    .assert_graphql_validation_error("title");

    // 2. Subscribe to `postPublished(authorId: editor_id)` over Reverb (v2).
    //    Guests are denied by `PostPublishedSubscription::authorize`.
    app.graphql("subscription { postPublished { id title } }")
        .await
        .assert_graphql_error("not authorized");

    let sub_resp = app
        .graphql_with_variables(
            "subscription WatchEditor($authorId: Int) { postPublished(authorId: $authorId) { id title views author { name } } }",
            json!({ "authorId": seeded.editor_id }),
        )
        .header("authorization", "Bearer tok-reader")
        .await;
    sub_resp.assert_graphql_ok();
    let sub_json = sub_resp.json();
    assert_eq!(
        sub_json["extensions"]["lighthouse_subscriptions"]["version"],
        json!(2)
    );
    let channel = SubscriptionTestHelper::extract_channel(&sub_json, Some("postPublished"))
        .expect("Reverb subscription channel");

    // Signed Reverb HMAC-SHA256 channel authorization grant via HTTP endpoint.
    let auth_resp = app
        .post("/graphql/subscriptions/auth")
        .json(json!({ "channel_name": channel, "socket_id": "101.202" }))
        .await;
    assert_eq!(auth_resp.status(), http::StatusCode::OK);
    assert!(
        auth_resp.json()["auth"]
            .as_str()
            .is_some_and(|s| s.starts_with("blog-reverb-key:")),
        "expected signed Reverb auth grant, got {}",
        auth_resp.json()
    );

    // 3. Nested `@create` with server-injected `author_id` (`@inject` from `@guard` user),
    //    default `views: 0`, HasMany (`comments.create`), and BelongsToMany (`tags.connect` + `tags.create`) + `@broadcast`.
    let created = app
        .graphql_with_variables(
            r#"mutation($readerId: Int!, $rustTagId: ID!) {
                createPost(input: {
                    title: "Nested Mutations Guide"
                    body: "Atomic SQLite writes with Lighthouse."
                    published: true
                    comments: {
                        create: [
                            { author_id: $readerId, body: "First nested comment!" }
                        ]
                    }
                    tags: {
                        connect: [{ id: $rustTagId, featured: 1 }]
                        create: [{ name: "SQLite", slug: "sqlite" }]
                    }
                }) {
                    id
                    title
                    views
                    comments_count
                    author { id name }
                    comments { id body }
                    tags {
                        id
                        name
                        pivot { featured }
                    }
                }
            }"#,
            json!({
                "readerId": seeded.reader_id,
                "rustTagId": seeded.rust_tag_id.to_string()
            }),
        )
        .header("authorization", "Bearer tok-editor")
        .await;
    created.assert_graphql_ok();
    created
        .assert_graphql_data_path("createPost.title", "Nested Mutations Guide")
        .assert_graphql_data_path("createPost.views", 0)
        .assert_graphql_data_path("createPost.comments_count", 1)
        .assert_graphql_data_path("createPost.author.name", "Bob Editor")
        .assert_graphql_data_path("createPost.comments.0.body", "First nested comment!");

    let created_id = json_id(&created.graphql_data()["createPost"]["id"]);
    let comment_id = json_id(&created.graphql_data()["createPost"]["comments"][0]["id"]);

    // Reverb broadcast delivered to the matching subscriber with GraphQL field projection!
    helper.assert_broadcasted_count(&channel, 1);
    let broadcasts = helper.broadcasts_for_channel(&channel);
    assert_eq!(broadcasts[0].driver, "reverb");
    assert_eq!(
        broadcasts[0].payload["result"]["data"]["postPublished"]["title"],
        json!("Nested Mutations Guide")
    );
    assert_eq!(
        broadcasts[0].payload["result"]["data"]["postPublished"]["author"]["name"],
        json!("Bob Editor")
    );

    // 4. Nested `@update` updates post + comment + syncs tags, while `published: false`
    //    is filtered out by `PostPublishedSubscription::filter` (no second broadcast!).
    let updated = app
        .graphql_with_variables(
            r#"mutation($postId: ID!, $commentId: ID!, $graphqlTagId: ID!) {
                updatePost(input: {
                    id: $postId
                    title: "Nested Mutations Guide v2"
                    published: false
                    comments: {
                        update: [{ id: $commentId, body: "Edited nested comment" }]
                    }
                    tags: {
                        sync: [{ id: $graphqlTagId, featured: 0 }]
                    }
                }) {
                    id
                    title
                    published
                    comments { body }
                    tags { name }
                }
            }"#,
            json!({
                "postId": created_id,
                "commentId": comment_id,
                "graphqlTagId": seeded.graphql_tag_id.to_string()
            }),
        )
        .header("authorization", "Bearer tok-editor")
        .await;
    updated.assert_graphql_ok();
    updated
        .assert_graphql_data_path("updatePost.title", "Nested Mutations Guide v2")
        .assert_graphql_data_path("updatePost.published", false)
        .assert_graphql_data_path("updatePost.comments.0.body", "Edited nested comment")
        .assert_graphql_data_path("updatePost.tags.0.name", "GraphQL");

    helper.assert_broadcasted_count(&channel, 1);

    // 5. `@delete` removes the post when called by the owner.
    let deleted = app
        .graphql_with_variables(
            "mutation($id: ID!) { deletePost(id: $id) { id title } }",
            json!({ "id": created_id }),
        )
        .header("authorization", "Bearer tok-editor")
        .await;
    deleted.assert_graphql_ok();
    deleted.assert_graphql_data_path("deletePost.title", "Nested Mutations Guide v2");
}
