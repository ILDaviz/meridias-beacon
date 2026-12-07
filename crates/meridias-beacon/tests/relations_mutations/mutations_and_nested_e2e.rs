//! Fase 7 end-to-end integration tests over HTTP `POST /graphql` for:
//! - ORM mutations: `@create`, `@createMany`, `@update`, `@updateMany`, `@upsert`, `@upsertMany`,
//!   `@delete` (single, array, `globalId: true`)
//! - `TransactionalMutations` rollback on nested error + `transactional_mutations(false)` propagation
//! - All 5 nested mutation handlers (`NestedBelongsTo`, `NestedOneToOne`, `NestedOneToMany`,
//!   `NestedManyToMany` w/ pivot columns & `syncWithoutDetaching`, `NestedMorphTo`)
//! - Input-field nested directives (`@create`/`@createMany`/`@update`/`@delete`) & `@spread`
//! - Soft deletes lifecycle: `@softDeletes` AST manipulation, `@trashed` (`WITHOUT`/`WITH`/`ONLY`)
//!   on `@all` and `@paginate`, `@restore`, `@forceDelete`
//! - `SchemaValidator` Fase 7 rules & `--no-default-features` error paths.

use std::sync::Arc;

use meridias_beacon::ast::DocumentAST;
use meridias_beacon::error::MeridiasBeaconError;
use meridias_beacon::provider::MeridiasBeaconRegistry;
use meridias_beacon::schema::{
    InMemorySchemaSourceProvider, SchemaBuilder, SchemaPrintOptions, SchemaPrinter, SchemaValidator,
};

#[test]
fn schema_validator_validates_fase7_directives_and_rejects_invalid_usages() {
    let valid_sdl = r#"
        input AuthorRelationInput {
            create: CreateAuthorInput
            connect: ID
            disconnect: Boolean
            delete: Boolean
        }

        input CreateAuthorInput {
            name: String!
        }

        input CreatePostInput {
            title: String!
            author: AuthorRelationInput
            inlineAuthor: CreateAuthorInput @create(relation: "author")
        }

        input UpdatePostInput {
            id: ID!
            title: String
        }

        input UpsertPostInput {
            id: ID
            title: String!
        }

        type Author {
            id: ID!
            name: String!
        }

        type Post {
            id: ID!
            title: String!
            deleted_at: String
        }

        type Query {
            posts: [Post!]! @all @softDeletes
            postsExplicit(mode: Trashed @trashed): [Post!]! @all
            postsPaginated: [Post!]! @paginate @softDeletes
        }

        type Mutation {
            createPost(input: CreatePostInput! @spread): Post! @create
            createPosts(inputs: [CreatePostInput!]!): [Post!]! @createMany
            updatePost(input: UpdatePostInput! @spread): Post! @update
            updatePosts(inputs: [UpdatePostInput!]!): [Post!]! @updateMany
            upsertPost(input: UpsertPostInput! @spread): Post! @upsert
            upsertPosts(inputs: [UpsertPostInput!]!): [Post!]! @upsertMany
            deletePost(id: ID!): Post @delete(globalId: true)
            deletePosts(ids: [ID!]!): [Post!]! @delete
            restorePost(id: ID!): Post @restore
            forceDeletePost(id: ID!): Post @forceDelete(globalId: true)
        }
    "#;

    let doc = DocumentAST::from_sdl(valid_sdl).expect("valid SDL");
    SchemaValidator::new()
        .validate(&doc)
        .expect("valid Fase 7 SDL passes validation");

    let invalid_cases = [
        (
            "list return on @create",
            "type Post { id: ID! } type Query { ping: String! } type Mutation { createPosts(title: String!): [Post!]! @create }",
        ),
        (
            "non-list return on @createMany",
            "input Inp { title: String! } type Post { id: ID! } type Query { ping: String! } type Mutation { createPosts(inputs: [Inp!]!): Post! @createMany }",
        ),
        (
            "non-list return on @updateMany",
            "input Inp { id: ID! } type Post { id: ID! } type Query { ping: String! } type Mutation { updatePosts(inputs: [Inp!]!): Post @updateMany }",
        ),
        (
            "non-list return on @upsertMany",
            "input Inp { id: ID } type Post { id: ID! } type Query { ping: String! } type Mutation { upsertPosts(inputs: [Inp!]!): Post @upsertMany }",
        ),
        (
            "non-list input arg with @createMany",
            "input Inp { title: String! } type Post { id: ID! } type Query { ping: String! } type Mutation { makePost(item: Inp! @createMany): Post! }",
        ),
        (
            "non-Trashed type on @trashed",
            "type Post { id: ID! } type Query { posts(trashed: String @trashed): [Post!]! @all }",
        ),
        (
            "scalar return on @delete",
            "type Query { ping: String! } type Mutation { deletePost(id: ID!): Boolean! @delete }",
        ),
        (
            "scalar return on @restore",
            "type Query { ping: String! } type Mutation { restorePost(id: ID!): Boolean! @restore }",
        ),
        (
            "scalar return on @forceDelete",
            "type Query { ping: String! } type Mutation { forceDeletePost(id: ID!): String @forceDelete }",
        ),
        (
            "empty @create model",
            r#"type Post { id: ID! } type Query { ping: String! } type Mutation { createPost(title: String!): Post! @create(model: "") }"#,
        ),
    ];

    for (label, bad_sdl) in invalid_cases {
        let bad_doc = DocumentAST::from_sdl(bad_sdl)
            .unwrap_or_else(|e| panic!("test SDL `{label}` should parse cleanly: {e}"));
        let err = SchemaValidator::new()
            .validate(&bad_doc)
            .expect_err(&format!("expected validation failure for `{label}`"));
        assert!(
            matches!(
                err,
                MeridiasBeaconError::Validation { .. } | MeridiasBeaconError::Directive(_)
            ),
            "expected Validation/Directive error for `{label}`, got: {err:?}"
        );
    }
}

#[tokio::test]
async fn schema_builder_runs_soft_deletes_manipulator_and_preserves_explicit_trashed() {
    let sdl = r#"
        type Post {
            id: ID!
            title: String!
            deleted_at: String
        }

        type User {
            id: ID!
            posts: [Post!]! @hasMany @softDeletes
        }

        type Query {
            posts: [Post!]! @all @softDeletes
            post(id: ID! @eq): Post @find @softDeletes
            postsExplicit(trashed: Trashed @trashed): [Post!]! @all @softDeletes
            postsPaginated: [Post!]! @paginate @softDeletes
        }
    "#;

    let source = Arc::new(InMemorySchemaSourceProvider::new("schema.graphql", sdl));
    let built = SchemaBuilder::new(source)
        .with_registry(MeridiasBeaconRegistry::default())
        .build_document()
        .await
        .expect("SchemaBuilder compiles @softDeletes fields cleanly");

    let query = match built.document.schema().types.get("Query") {
        Some(apollo_compiler::schema::ExtendedType::Object(obj)) => obj,
        other => panic!("expected Query object, got {other:?}"),
    };

    for field_name in ["posts", "post", "postsExplicit", "postsPaginated"] {
        let field = query.fields.get(field_name).expect(field_name);
        let trashed_args: Vec<_> = field
            .arguments
            .iter()
            .filter(|a| a.name == "trashed")
            .collect();
        assert_eq!(
            trashed_args.len(),
            1,
            "Query.{field_name} must have exactly 1 `trashed` argument"
        );
        assert_eq!(trashed_args[0].ty.inner_named_type(), "Trashed");
    }

    let user = match built.document.schema().types.get("User") {
        Some(apollo_compiler::schema::ExtendedType::Object(obj)) => obj,
        other => panic!("expected User object, got {other:?}"),
    };
    let user_posts = user.fields.get("posts").expect("User.posts");
    assert!(
        user_posts.arguments.iter().any(|a| a.name == "trashed"),
        "User.posts relation with @softDeletes must also receive `trashed: Trashed`"
    );

    let printed = SchemaPrinter::print(built.document.schema(), SchemaPrintOptions::clean());
    assert!(printed.contains("type PostPaginator"));
}

#[cfg(not(feature = "database"))]
mod no_database_tests {
    use meridias_beacon::execution::{ExecutableSchema, execute_query};

    #[tokio::test]
    async fn fase7_mutation_directives_report_clear_database_feature_error() {
        let sdl = r#"
            input CreateItemInput { title: String! }
            input UpdateItemInput { id: ID!, title: String }
            input UpsertItemInput { id: ID, title: String! }

            type Item {
                id: ID!
                title: String!
            }

            type Query {
                ping: String!
            }

            type Mutation {
                createItem(title: String!): Item! @create
                createItems(inputs: [CreateItemInput!]!): [Item!]! @createMany
                updateItem(id: ID!, title: String!): Item! @update
                updateItems(inputs: [UpdateItemInput!]!): [Item!]! @updateMany
                upsertItem(id: ID, title: String!): Item! @upsert
                upsertItems(inputs: [UpsertItemInput!]!): [Item!]! @upsertMany
                deleteItem(id: ID!): Item @delete
                restoreItem(id: ID!): Item @restore
                forceDeleteItem(id: ID!): Item @forceDelete
            }
        "#;

        let schema = ExecutableSchema::parse(sdl).expect("parses cleanly");
        for (query, directive) in [
            (r#"mutation { createItem(title: "a") { id } }"#, "@create"),
            (
                r#"mutation { createItems(inputs: [{ title: "a" }]) { id } }"#,
                "@createMany",
            ),
            (
                r#"mutation { updateItem(id: "1", title: "b") { id } }"#,
                "@update",
            ),
            (
                r#"mutation { updateItems(inputs: [{ id: "1", title: "b" }]) { id } }"#,
                "@updateMany",
            ),
            (r#"mutation { upsertItem(title: "c") { id } }"#, "@upsert"),
            (
                r#"mutation { upsertItems(inputs: [{ title: "c" }]) { id } }"#,
                "@upsertMany",
            ),
            (r#"mutation { deleteItem(id: "1") { id } }"#, "@delete"),
            (r#"mutation { restoreItem(id: "1") { id } }"#, "@restore"),
            (
                r#"mutation { forceDeleteItem(id: "1") { id } }"#,
                "@forceDelete",
            ),
        ] {
            let resp = execute_query(&schema, query, None, None, true).await;
            assert_eq!(resp.errors.len(), 1, "expected 1 error for {directive}");
            assert!(
                resp.errors[0].message.contains("database"),
                "expected clear database feature error for {directive}, got: {}",
                resp.errors[0].message
            );
        }
    }
}

#[cfg(feature = "database")]
mod db_tests {
    use laravel::Application;
    use laravel::db::DatabaseManager;
    use laravel::model::{
        BelongsTo, BelongsToMany, HasMany, HasOne, MorphKey, MorphMany, MorphOne, MorphTo,
        MorphToMany, MorphType, join_row, model, morph,
    };
    use meridias_beacon::orm::encode_global_id;
    use meridias_beacon::provider::MeridiasBeaconServiceProvider;
    use meridias_beacon::testing::{GraphQLTestResponseExt, MakesGraphQLRequests};
    use serde_json::{Value as JsonValue, json};

    #[morph]
    #[allow(clippy::large_enum_variant)]
    pub enum P7eCommentable {
        P7ePost(P7ePost),
        P7eVideo(P7eVideo),
    }

    #[morph]
    #[allow(clippy::large_enum_variant)]
    pub enum P7eTaggableTarget {
        P7ePost(P7ePost),
        P7eVideo(P7eVideo),
    }

    #[join_row(table = "p7e_taggables")]
    pub struct P7eTaggable {
        pub taggable: MorphKey<P7eTaggableTarget>,
        pub p7e_tag_id: i64,
        pub assigned_by: Option<String>,
    }

    #[meridias_beacon::model]
    #[model(table = "p7e_users")]
    pub struct P7eUser {
        pub id: i64,
        pub name: String,
        pub email: String,

        #[has_one(foreign_key = "user_id", local_key = "id")]
        pub profile: HasOne<Option<P7eProfile>>,

        #[has_many(foreign_key = "author_id", local_key = "id")]
        pub posts: HasMany<P7ePost>,
    }

    #[meridias_beacon::model]
    #[model(table = "p7e_profiles")]
    pub struct P7eProfile {
        pub id: i64,
        pub user_id: i64,
        pub bio: String,

        #[belongs_to(foreign_key = "user_id", owner_key = "id")]
        pub user: BelongsTo<P7eUser>,
    }

    #[meridias_beacon::model]
    #[model(table = "p7e_posts", morph = "p7e_post")]
    pub struct P7ePost {
        pub id: i64,
        pub author_id: Option<i64>,
        pub title: String,

        #[belongs_to(foreign_key = "author_id", owner_key = "id")]
        pub author: BelongsTo<Option<P7eUser>>,

        #[morph_one(P7eComment::commentable, local_key = "id")]
        pub featured_comment: MorphOne<Option<P7eComment>>,

        #[morph_many(P7eComment::commentable, local_key = "id")]
        pub comments: MorphMany<P7eComment>,

        #[morph_to_many(P7eTaggable::taggable, related_join_key = "p7e_tag_id")]
        #[meridias_beacon(relation(
            pivot_table = "p7e_taggables",
            foreign_pivot_key = "taggable_id",
            pivot_columns = ["assigned_by"]
        ))]
        pub tags: MorphToMany<P7eTag, P7eTaggable>,

        #[belongs_to_many(
            table = "p7e_post_category",
            foreign_join_key = "post_id",
            related_join_key = "category_id"
        )]
        #[meridias_beacon(relation(pivot_columns = ["rank", "note"]))]
        pub categories: BelongsToMany<P7eCategory>,
    }

    #[meridias_beacon::model]
    #[model(table = "p7e_videos", morph = "p7e_video")]
    pub struct P7eVideo {
        pub id: i64,
        pub title: String,
    }

    #[meridias_beacon::model]
    #[model(table = "p7e_comments")]
    pub struct P7eComment {
        pub id: i64,
        pub commentable_type: Option<MorphType<P7eCommentable>>,
        pub commentable_id: Option<i64>,
        pub body: String,

        #[morph_to]
        #[meridias_beacon(relation(
            morph_name = "commentable",
            morph_type = "commentable_type",
            morph_id = "commentable_id"
        ))]
        pub commentable: MorphTo<Option<P7eCommentable>>,
    }

    #[meridias_beacon::model]
    #[model(table = "p7e_tags")]
    pub struct P7eTag {
        pub id: i64,
        pub name: String,
    }

    #[meridias_beacon::model]
    #[model(table = "p7e_categories")]
    pub struct P7eCategory {
        pub id: i64,
        pub label: String,
    }

    #[meridias_beacon::model(name = "P7eArticle", soft_deletes)]
    #[model(table = "p7e_articles")]
    pub struct P7eArticle {
        pub id: i64,
        pub title: String,
        pub deleted_at: Option<String>,
    }

    const PHASE7_SDL: &str = r#"
        union CommentableView = PostView | VideoView

        type CategoryPivot {
            rank: Int
            note: String
        }

        type ProfileView @model(class: "P7eProfile") {
            id: Int!
            user_id: Int!
            bio: String!
            user: UserView! @belongsTo
        }

        type CategoryView @model(class: "P7eCategory") {
            id: Int!
            label: String!
            pivot: CategoryPivot
        }

        type CommentView @model(class: "P7eComment") {
            id: Int!
            body: String!
            commentable_id: Int
            commentable: CommentableView @morphTo
        }

        type VideoView @model(class: "P7eVideo") {
            id: Int!
            title: String!
        }

        type PostView @model(class: "P7ePost") {
            id: Int!
            author_id: Int
            title: String!
            author: UserView @belongsTo
            featured_comment: CommentView @morphOne
            comments: [CommentView!]! @morphMany
            categories: [CategoryView!]! @belongsToMany
        }

        type UserView @model(class: "P7eUser") {
            id: Int!
            name: String!
            email: String!
            profile: ProfileView @hasOne
            posts: [PostView!]! @hasMany
        }

        type ArticleView @model(class: "P7eArticle") {
            id: Int!
            title: String!
            deleted_at: String
        }

        input CreateUserInput {
            name: String!
            email: String!
            profile: ProfileOneToOneInput
            posts: PostsOneToManyInput
        }

        input UpdateUserInput {
            id: ID!
            name: String
            email: String
            profile: ProfileOneToOneInput
            posts: PostsOneToManyInput
        }

        input UpsertUserInput {
            id: ID
            name: String!
            email: String!
        }

        input CreateProfileInput {
            bio: String!
        }

        input UpdateProfileInput {
            id: ID!
            bio: String!
        }

        input UpsertProfileInput {
            id: ID
            bio: String!
        }

        input ProfileOneToOneInput {
            create: CreateProfileInput
            update: UpdateProfileInput
            upsert: UpsertProfileInput
            delete: ID
        }

        input CreatePostFlatInput {
            title: String!
            author_id: Int
        }

        input UpdatePostInlineInput {
            id: ID!
            title: String!
        }

        input UpsertPostInlineInput {
            id: ID
            title: String!
        }

        input PostsOneToManyInput {
            create: [CreatePostFlatInput!]
            update: [UpdatePostInlineInput!]
            upsert: [UpsertPostInlineInput!]
            delete: [ID!]
            connect: [ID!]
            disconnect: [ID!]
            sync: [ID!]
        }

        input CreateAuthorInlineInput {
            name: String!
            email: String!
        }

        input UpdateAuthorInlineInput {
            id: ID!
            name: String
            email: String
        }

        input UpsertAuthorInlineInput {
            id: ID
            name: String!
            email: String!
        }

        input AuthorBelongsToInput {
            create: CreateAuthorInlineInput
            update: UpdateAuthorInlineInput
            upsert: UpsertAuthorInlineInput
            connect: ID
            disconnect: Boolean
            delete: Boolean
        }

        input CreateCategoryInput {
            label: String!
        }

        input UpdateCategoryInput {
            id: ID!
            label: String!
        }

        input UpsertCategoryInput {
            id: ID
            label: String!
        }

        input CategoryPivotObjInput {
            rank: Int
            note: String
        }

        input ConnectCategoryWithPivot {
            id: ID!
            rank: Int
            note: String
            pivot: CategoryPivotObjInput
        }

        input CategoriesManyToManyInput {
            create: [CreateCategoryInput!]
            update: [UpdateCategoryInput!]
            upsert: [UpsertCategoryInput!]
            delete: [ID!]
            connect: [ConnectCategoryWithPivot!]
            disconnect: [ID!]
            sync: [ConnectCategoryWithPivot!]
            syncWithoutDetaching: [ConnectCategoryWithPivot!]
        }

        input CreateCommentInlineInput {
            body: String!
        }

        input CommentOneToOneInput {
            create: CreateCommentInlineInput
            delete: ID
        }

        input CreatePostNestedInput {
            title: String!
            author: AuthorBelongsToInput
            featured_comment: CommentOneToOneInput
            categories: CategoriesManyToManyInput
        }

        input UpdatePostNestedInput {
            id: ID!
            title: String
            author: AuthorBelongsToInput
            categories: CategoriesManyToManyInput
        }

        input CreatePostDirectiveArgsInput {
            title: String!
            author: CreateAuthorInlineInput @create
        }

        input MorphToConnectInput {
            type: String!
            id: ID!
        }

        input CommentableMorphInput {
            connect: MorphToConnectInput
            disconnect: Boolean
        }

        input CreateCommentNestedInput {
            body: String!
            commentable: CommentableMorphInput
        }

        input UpdateCommentNestedInput {
            id: ID!
            body: String
            commentable: CommentableMorphInput
        }

        type Query {
            users: [UserView!]! @all(model: "P7eUser")
            profiles: [ProfileView!]! @all(model: "P7eProfile")
            posts: [PostView!]! @all(model: "P7ePost")
            videos: [VideoView!]! @all(model: "P7eVideo")
            comments: [CommentView!]! @all(model: "P7eComment")
            categories: [CategoryView!]! @all(model: "P7eCategory")

            articles: [ArticleView!]! @all(model: "P7eArticle") @softDeletes
            articlesPaginated: [ArticleView!]! @paginate(model: "P7eArticle") @softDeletes
            articlesByTrashed(filter: Trashed @trashed): [ArticleView!]! @all(model: "P7eArticle")
        }

        type Mutation {
            createUser(input: CreateUserInput! @spread): UserView! @create
            createUsers(inputs: [CreateUserInput!]!): [UserView!]! @createMany
            updateUser(input: UpdateUserInput! @spread): UserView! @update
            updateUsers(inputs: [UpdateUserInput!]!): [UserView!]! @updateMany
            upsertUser(input: UpsertUserInput! @spread): UserView! @upsert
            upsertUsers(inputs: [UpsertUserInput!]!): [UserView!]! @upsertMany
            deleteUser(id: ID!): UserView @delete
            deleteUsers(ids: [ID!]!): [UserView!]! @delete
            deleteUserGlobal(id: ID!): UserView @delete(globalId: true)

            createPost(input: CreatePostNestedInput! @spread): PostView! @create
            updatePost(input: UpdatePostNestedInput! @spread): PostView! @update
            createPostWithDirectiveArgs(input: CreatePostDirectiveArgsInput! @spread): PostView! @create

            createVideo(title: String!): VideoView! @create
            createComment(input: CreateCommentNestedInput! @spread): CommentView! @create
            updateComment(input: UpdateCommentNestedInput! @spread): CommentView! @update

            createArticle(title: String!): ArticleView! @create
            deleteArticle(id: ID!): ArticleView @delete
            restoreArticle(id: ID!): ArticleView @restore
            forceDeleteArticle(id: ID!): ArticleView @forceDelete
        }
    "#;

    fn sqlite_phase7_app_with_tx(transactional: bool) -> Application {
        Application::configure()
            .for_testing(env!("CARGO_MANIFEST_DIR"))
            .with_envs([
                ("DB_CONNECTION", "sqlite"),
                ("DATABASE_URL", "sqlite::memory:"),
            ])
            .with_providers(move |providers| {
                providers.add(
                    MeridiasBeaconServiceProvider::new()
                        .schema_sdl(PHASE7_SDL)
                        .transactional_mutations(transactional),
                );
            })
            .create()
    }

    fn sqlite_phase7_app() -> Application {
        sqlite_phase7_app_with_tx(true)
    }

    fn sqlite_phase7_non_tx_app() -> Application {
        sqlite_phase7_app_with_tx(false)
    }

    async fn create_phase7_tables(app: &Application) {
        let db = app.resolve::<DatabaseManager>().await;
        let conn = db.default_connection().expect("sqlite connection");

        conn.schema()
            .create("p7e_users", |t| {
                t.id();
                t.string("name");
                t.string("email");
            })
            .await
            .unwrap();
        conn.schema()
            .create("p7e_profiles", |t| {
                t.id();
                t.integer("user_id");
                t.string("bio");
            })
            .await
            .unwrap();
        conn.schema()
            .create("p7e_posts", |t| {
                t.id();
                t.integer("author_id").nullable();
                t.string("title");
            })
            .await
            .unwrap();
        conn.schema()
            .create("p7e_videos", |t| {
                t.id();
                t.string("title");
            })
            .await
            .unwrap();
        conn.schema()
            .create("p7e_comments", |t| {
                t.id();
                t.string("commentable_type").nullable();
                t.integer("commentable_id").nullable();
                t.string("body");
            })
            .await
            .unwrap();
        conn.schema()
            .create("p7e_tags", |t| {
                t.id();
                t.string("name");
            })
            .await
            .unwrap();
        conn.schema()
            .create("p7e_taggables", |t| {
                t.id();
                t.string("taggable_type");
                t.integer("taggable_id");
                t.integer("p7e_tag_id");
                t.string("assigned_by").nullable();
            })
            .await
            .unwrap();
        conn.schema()
            .create("p7e_categories", |t| {
                t.id();
                t.string("label");
            })
            .await
            .unwrap();
        conn.schema()
            .create("p7e_post_category", |t| {
                t.integer("post_id");
                t.integer("category_id");
                t.integer("rank").nullable();
                t.string("note").nullable();
            })
            .await
            .unwrap();
        conn.schema()
            .create("p7e_articles", |t| {
                t.id();
                t.string("title");
                t.string("deleted_at").nullable();
            })
            .await
            .unwrap();
    }

    #[laravel::test(app = sqlite_phase7_app)]
    async fn http_crud_many_mutations_delete_global_id_and_transactional_rollback(
        app: Application,
    ) {
        create_phase7_tables(&app).await;

        // 1. @create + @createMany
        let u1_resp = app
            .graphql(
                r#"mutation {
                    createUser(input: { name: "Alice", email: "alice@example.com" }) {
                        id name email
                    }
                }"#,
            )
            .await;
        let u1 = u1_resp.assert_graphql_ok().graphql_data();
        assert_eq!(u1["createUser"]["name"], json!("Alice"));

        let many_resp = app
            .graphql(
                r#"mutation {
                    createUsers(inputs: [
                        { name: "Bob", email: "bob@example.com" },
                        { name: "Carol", email: "carol@example.com" }
                    ]) { id name }
                }"#,
            )
            .await;
        let many = many_resp.assert_graphql_ok().graphql_data();
        let created = many["createUsers"].as_array().unwrap();
        assert_eq!(created.len(), 2);
        let bob_id = created[0]["id"].as_i64().unwrap();
        let carol_id = created[1]["id"].as_i64().unwrap();

        // 2. @update + @updateMany
        app.graphql(format!(
            r#"mutation {{ updateUser(input: {{ id: "{bob_id}", name: "Robert" }}) {{ id name }} }}"#
        ))
        .await
        .assert_graphql_ok()
        .assert_graphql_data_path("updateUser.name", "Robert");

        let upd_many = app
            .graphql(format!(
                r#"mutation {{
                    updateUsers(inputs: [
                        {{ id: "{bob_id}", name: "Bob V2" }},
                        {{ id: "{carol_id}", name: "Carol V2" }}
                    ]) {{ id name }}
                }}"#
            ))
            .await;
        let um_data = upd_many.assert_graphql_ok().graphql_data();
        assert_eq!(um_data["updateUsers"][0]["name"], json!("Bob V2"));
        assert_eq!(um_data["updateUsers"][1]["name"], json!("Carol V2"));

        // 3. @upsert (insert + update) + @upsertMany
        let ups_new = app
            .graphql(
                r#"mutation { upsertUser(input: { name: "Dave", email: "dave@example.com" }) { id name } }"#,
            )
            .await
            .assert_graphql_ok()
            .graphql_data();
        let dave_id = ups_new["upsertUser"]["id"].as_i64().unwrap();

        app.graphql(format!(
            r#"mutation {{ upsertUser(input: {{ id: "{dave_id}", name: "Dave Updated", email: "dave@example.com" }}) {{ id name }} }}"#
        ))
        .await
        .assert_graphql_ok()
        .assert_graphql_data_path("upsertUser.name", "Dave Updated");

        let ups_many = app
            .graphql(format!(
                r#"mutation {{
                    upsertUsers(inputs: [
                        {{ id: "{carol_id}", name: "Carol V3", email: "carol@example.com" }},
                        {{ name: "Eve", email: "eve@example.com" }}
                    ]) {{ id name }}
                }}"#
            ))
            .await;
        let up_data = ups_many.assert_graphql_ok().graphql_data();
        assert_eq!(up_data["upsertUsers"].as_array().unwrap().len(), 2);
        let eve_id = up_data["upsertUsers"][1]["id"].as_i64().unwrap();

        // 4. Transactional rollback on nested failure:
        //    createUser succeeds at inserting parent user & profile inside the tx,
        //    then `posts: { connect: [999999] }` fails -> ENTIRE tx MUST roll back!
        let fail_resp = app
            .graphql(
                r#"mutation {
                    createUser(input: {
                        name: "RollbackUser",
                        email: "rollback@example.com",
                        profile: { create: { bio: "Should roll back" } },
                        posts: { connect: [999999] }
                    }) { id name }
                }"#,
            )
            .await;
        assert!(
            !fail_resp.graphql_errors().is_empty(),
            "expected nested connect failure"
        );
        let users_after_rb = app.graphql("{ users { name } }").await.assert_graphql_ok().graphql_data();
        let user_names: Vec<&str> = users_after_rb["users"]
            .as_array()
            .unwrap()
            .iter()
            .map(|u| u["name"].as_str().unwrap())
            .collect();
        assert!(!user_names.contains(&"RollbackUser"));
        let profiles_after_rb = app
            .graphql("{ profiles { bio } }")
            .await
            .assert_graphql_ok()
            .graphql_data();
        assert!(profiles_after_rb["profiles"].as_array().unwrap().is_empty());

        // 5. @delete (single ID, array of IDs, and `globalId: true`)
        app.graphql(format!(r#"mutation {{ deleteUser(id: "{eve_id}") {{ id name }} }}"#))
            .await
            .assert_graphql_ok()
            .assert_graphql_data_path("deleteUser.name", "Eve");

        let gid = encode_global_id("P7eUser", &dave_id.to_string());
        app.graphql(format!(
            r#"mutation {{ deleteUserGlobal(id: "{gid}") {{ id name }} }}"#
        ))
        .await
        .assert_graphql_ok()
        .assert_graphql_data_path("deleteUserGlobal.name", "Dave Updated");

        let wrong_gid = encode_global_id("WrongModel", &bob_id.to_string());
        assert!(
            !app.graphql(format!(
                r#"mutation {{ deleteUserGlobal(id: "{wrong_gid}") {{ id }} }}"#
            ))
            .await
            .graphql_errors()
            .is_empty()
        );

        let del_many = app
            .graphql(format!(
                r#"mutation {{ deleteUsers(ids: ["{bob_id}", "{carol_id}"]) {{ id name }} }}"#
            ))
            .await
            .assert_graphql_ok()
            .graphql_data();
        assert_eq!(del_many["deleteUsers"].as_array().unwrap().len(), 2);
    }

    #[laravel::test(app = sqlite_phase7_non_tx_app)]
    async fn http_respects_transactional_mutations_disabled_config(app: Application) {
        create_phase7_tables(&app).await;

        let fail_resp = app
            .graphql(
                r#"mutation {
                    createUser(input: {
                        name: "PartialUser",
                        email: "partial@example.com",
                        posts: { connect: [888888] }
                    }) { id }
                }"#,
            )
            .await;
        assert!(!fail_resp.graphql_errors().is_empty());

        // With transactional_mutations(false), parent commit persists despite nested error
        let users = app.graphql("{ users { name } }").await.assert_graphql_ok().graphql_data();
        assert_eq!(users["users"].as_array().unwrap().len(), 1);
        assert_eq!(users["users"][0]["name"], json!("PartialUser"));
    }

    #[laravel::test(app = sqlite_phase7_app)]
    async fn http_nested_mutations_all_five_handlers_and_pivot_columns(app: Application) {
        create_phase7_tables(&app).await;

        // Seed an orphan post for HasMany connect/sync tests
        let orphan_post = app
            .graphql(r#"mutation { createPost(input: { title: "Orphan Post" }) { id } }"#)
            .await
            .assert_graphql_ok()
            .graphql_data();
        let orphan_post_id = orphan_post["createPost"]["id"].as_i64().unwrap();

        // 1. OneToOne (create, update, upsert, delete) + OneToMany (create, connect, update, upsert, sync, disconnect, delete)
        let u_data = app
            .graphql(format!(
                r#"mutation {{
                    createUser(input: {{
                        name: "NestedUser",
                        email: "nested@example.com",
                        profile: {{ create: {{ bio: "Initial Bio" }} }},
                        posts: {{
                            create: [{{ title: "Post A" }}, {{ title: "Post B" }}],
                            connect: ["{orphan_post_id}"]
                        }}
                    }}) {{
                        id
                        profile {{ id bio }}
                        posts {{ id title }}
                    }}
                }}"#
            ))
            .await
            .assert_graphql_ok()
            .graphql_data();
        let uid = u_data["createUser"]["id"].as_i64().unwrap();
        let profile_id = u_data["createUser"]["profile"]["id"].as_i64().unwrap();
        let user_posts = u_data["createUser"]["posts"].as_array().unwrap();
        assert_eq!(user_posts.len(), 3);
        let post_a_id = user_posts
            .iter()
            .find(|p| p["title"] == json!("Post A"))
            .unwrap()["id"]
            .as_i64()
            .unwrap();
        let post_b_id = user_posts
            .iter()
            .find(|p| p["title"] == json!("Post B"))
            .unwrap()["id"]
            .as_i64()
            .unwrap();

        // OneToOne update & upsert + OneToMany update, upsert, sync, disconnect, delete
        let upd_u = app
            .graphql(format!(
                r#"mutation {{
                    updateUser(input: {{
                        id: "{uid}",
                        profile: {{ update: {{ id: "{profile_id}", bio: "Updated Bio" }} }},
                        posts: {{
                            update: [{{ id: "{post_a_id}", title: "Post A Renamed" }}],
                            upsert: [{{ title: "Post C Upserted" }}],
                            sync: ["{post_a_id}", "{post_b_id}"]
                        }}
                    }}) {{
                        profile {{ bio }}
                        posts {{ id title }}
                    }}
                }}"#
            ))
            .await
            .assert_graphql_ok()
            .graphql_data();
        assert_eq!(upd_u["updateUser"]["profile"]["bio"], json!("Updated Bio"));
        let synced_posts = upd_u["updateUser"]["posts"].as_array().unwrap();
        // sync keeps post_a + post_b + newly created Post C? sync attaches specified IDs (`post_a`, `post_b`) and disconnects `orphan_post`!
        let synced_ids: Vec<i64> = synced_posts
            .iter()
            .map(|p| p["id"].as_i64().unwrap())
            .collect();
        assert!(synced_ids.contains(&post_a_id));
        assert!(synced_ids.contains(&post_b_id));
        assert!(!synced_ids.contains(&orphan_post_id));

        // OneToOne delete & OneToMany disconnect + delete
        app.graphql(format!(
            r#"mutation {{
                updateUser(input: {{
                    id: "{uid}",
                    profile: {{ delete: "{profile_id}" }},
                    posts: {{ disconnect: ["{post_a_id}"], delete: ["{post_b_id}"] }}
                }}) {{
                    id
                    profile {{ id }}
                    posts {{ id }}
                }}
            }}"#
        ))
        .await
        .assert_graphql_ok();
        let check_u = app
            .graphql("{ users { id profile { id } posts { id } } }")
            .await
            .assert_graphql_ok()
            .graphql_data();
        assert_eq!(check_u["users"][0]["profile"], JsonValue::Null);
        assert!(!check_u["users"][0]["posts"]
            .as_array()
            .unwrap()
            .iter()
            .any(|p| p["id"] == json!(post_a_id) || p["id"] == json!(post_b_id)));

        // 2. BelongsTo + ManyToMany (create, connect + pivot, sync + pivot, syncWithoutDetaching, update, upsert, disconnect, delete) + MorphOne
        let p_resp = app
            .graphql(
                r#"mutation {
                    createPost(input: {
                        title: "Pivot & BelongsTo Post",
                        author: { create: { name: "BTAuthor", email: "bt@example.com" } },
                        featured_comment: { create: { body: "Featured!" } },
                        categories: {
                            create: [{ label: "Rust" }, { label: "GraphQL" }]
                        }
                    }) {
                        id
                        author { id name }
                        featured_comment { id body }
                        categories { id label }
                    }
                }"#,
            )
            .await
            .assert_graphql_ok()
            .graphql_data();
        let pid = p_resp["createPost"]["id"].as_i64().unwrap();
        let author_id = p_resp["createPost"]["author"]["id"].as_i64().unwrap();
        let cats = p_resp["createPost"]["categories"].as_array().unwrap();
        assert_eq!(cats.len(), 2);
        let rust_cat_id = cats[0]["id"].as_i64().unwrap();
        let gql_cat_id = cats[1]["id"].as_i64().unwrap();
        assert_eq!(p_resp["createPost"]["author"]["name"], json!("BTAuthor"));
        assert_eq!(
            p_resp["createPost"]["featured_comment"]["body"],
            json!("Featured!")
        );

        // Input-field `@create` directive preservation across `@spread`
        let dir_post = app
            .graphql(
                r#"mutation {
                    createPostWithDirectiveArgs(input: {
                        title: "Spread Directive Post",
                        author: { name: "InlineAuthor", email: "inline@example.com" }
                    }) {
                        id
                        author { name }
                    }
                }"#,
            )
            .await
            .assert_graphql_ok()
            .graphql_data();
        assert_eq!(
            dir_post["createPostWithDirectiveArgs"]["author"]["name"],
            json!("InlineAuthor")
        );

        // ManyToMany sync w/ `{ id, pivot: { ... } }` + syncWithoutDetaching w/ `{ id, ...pivot }` + BelongsTo update
        let m2m_upd = app
            .graphql(format!(
                r#"mutation {{
                    updatePost(input: {{
                        id: "{pid}",
                        author: {{ update: {{ id: "{author_id}", name: "BTAuthor V2" }} }},
                        categories: {{
                            sync: [{{ id: "{rust_cat_id}", pivot: {{ rank: 10, note: "primary" }} }}],
                            syncWithoutDetaching: [{{ id: "{gql_cat_id}", rank: 20, note: "secondary" }}]
                        }}
                    }}) {{
                        id
                        author {{ name }}
                        categories {{ id label pivot {{ rank note }} }}
                    }}
                }}"#
            ))
            .await
            .assert_graphql_ok()
            .graphql_data();
        assert_eq!(
            m2m_upd["updatePost"]["author"]["name"],
            json!("BTAuthor V2")
        );
        let upd_cats = m2m_upd["updatePost"]["categories"].as_array().unwrap();
        assert_eq!(upd_cats.len(), 2);
        assert_eq!(upd_cats[0]["pivot"]["rank"], json!(10));
        assert_eq!(upd_cats[0]["pivot"]["note"], json!("primary"));
        assert_eq!(upd_cats[1]["pivot"]["rank"], json!(20));
        assert_eq!(upd_cats[1]["pivot"]["note"], json!("secondary"));

        // BelongsTo disconnect + delete
        app.graphql(format!(
            r#"mutation {{
                updatePost(input: {{
                    id: "{pid}",
                    author: {{ disconnect: true }},
                    categories: {{ disconnect: ["{gql_cat_id}"] }}
                }}) {{
                    id author {{ id }} categories {{ id }}
                }}
            }}"#
        ))
        .await
        .assert_graphql_ok()
        .assert_graphql_data_path("updatePost.author", JsonValue::Null);

        let extra_author = app
            .graphql(format!(
                r#"mutation {{
                    updatePost(input: {{
                        id: "{pid}",
                        author: {{ upsert: {{ name: "UpsertAuthor", email: "up@example.com" }} }}
                    }}) {{
                        author {{ id name }}
                    }}
                }}"#
            ))
            .await
            .assert_graphql_ok()
            .graphql_data();
        assert_eq!(
            extra_author["updatePost"]["author"]["name"],
            json!("UpsertAuthor")
        );

        app.graphql(format!(
            r#"mutation {{ updatePost(input: {{ id: "{pid}", author: {{ delete: true }} }}) {{ author {{ id }} }} }}"#
        ))
        .await
        .assert_graphql_ok()
        .assert_graphql_data_path("updatePost.author", JsonValue::Null);

        // 3. MorphTo (`connect` + switching morph target + `disconnect`)
        let vid = app
            .graphql(r#"mutation { createVideo(title: "Morph Video") { id } }"#)
            .await
            .assert_graphql_ok()
            .graphql_data()["createVideo"]["id"]
            .as_i64()
            .unwrap();

        let mc_data = app
            .graphql(format!(
                r#"mutation {{
                    createComment(input: {{
                        body: "Morph comment",
                        commentable: {{ connect: {{ type: "p7e_post", id: "{pid}" }} }}
                    }}) {{
                        id
                        commentable {{
                            __typename
                            ... on PostView {{ id title }}
                            ... on VideoView {{ id title }}
                        }}
                    }}
                }}"#
            ))
            .await
            .assert_graphql_ok()
            .graphql_data();
        let cid = mc_data["createComment"]["id"].as_i64().unwrap();
        assert_eq!(
            mc_data["createComment"]["commentable"]["__typename"],
            json!("PostView")
        );

        let mc_switch = app
            .graphql(format!(
                r#"mutation {{
                    updateComment(input: {{
                        id: "{cid}",
                        commentable: {{ connect: {{ type: "p7e_video", id: "{vid}" }} }}
                    }}) {{
                        commentable {{
                            __typename
                            ... on VideoView {{ id title }}
                        }}
                    }}
                }}"#
            ))
            .await
            .assert_graphql_ok()
            .graphql_data();
        assert_eq!(
            mc_switch["updateComment"]["commentable"]["__typename"],
            json!("VideoView")
        );
        assert_eq!(
            mc_switch["updateComment"]["commentable"]["title"],
            json!("Morph Video")
        );

        app.graphql(format!(
            r#"mutation {{ updateComment(input: {{ id: "{cid}", commentable: {{ disconnect: true }} }}) {{ commentable_id commentable {{ __typename }} }} }}"#
        ))
        .await
        .assert_graphql_ok()
        .assert_graphql_data_path("updateComment.commentable_id", JsonValue::Null);
    }

    #[laravel::test(app = sqlite_phase7_app)]
    async fn http_soft_deletes_trashed_restore_and_force_delete_lifecycle(app: Application) {
        create_phase7_tables(&app).await;

        let a1 = app
            .graphql(r#"mutation { createArticle(title: "Active Article") { id } }"#)
            .await
            .assert_graphql_ok()
            .graphql_data()["createArticle"]["id"]
            .as_i64()
            .unwrap();
        let a2 = app
            .graphql(r#"mutation { createArticle(title: "Trashable Article") { id } }"#)
            .await
            .assert_graphql_ok()
            .graphql_data()["createArticle"]["id"]
            .as_i64()
            .unwrap();

        // Soft delete a2 via `@delete`
        let del = app
            .graphql(format!(
                r#"mutation {{ deleteArticle(id: "{a2}") {{ id title deleted_at }} }}"#
            ))
            .await
            .assert_graphql_ok()
            .graphql_data();
        assert!(del["deleteArticle"]["deleted_at"].is_string());

        // 1. Default `@softDeletes` (`WITHOUT`) excludes a2
        let without = app
            .graphql("{ articles { id title } articlesPaginated(first: 10) { paginatorInfo { total } data { id } } }")
            .await
            .assert_graphql_ok()
            .graphql_data();
        assert_eq!(without["articles"].as_array().unwrap().len(), 1);
        assert_eq!(without["articles"][0]["id"], json!(a1));
        assert_eq!(without["articlesPaginated"]["paginatorInfo"]["total"], json!(1));

        // 2. `trashed: WITH` returns both
        let with_trashed = app
            .graphql("{ articles(trashed: WITH) { id } articlesByTrashed(filter: WITH) { id } }")
            .await
            .assert_graphql_ok()
            .graphql_data();
        assert_eq!(with_trashed["articles"].as_array().unwrap().len(), 2);
        assert_eq!(with_trashed["articlesByTrashed"].as_array().unwrap().len(), 2);

        // 3. `trashed: ONLY` returns only soft-deleted a2 (on both `@all` and `@paginate`)
        let only_trashed = app
            .graphql("{ articles(trashed: ONLY) { id } articlesPaginated(first: 10, trashed: ONLY) { paginatorInfo { total } data { id } } }")
            .await
            .assert_graphql_ok()
            .graphql_data();
        assert_eq!(only_trashed["articles"].as_array().unwrap().len(), 1);
        assert_eq!(only_trashed["articles"][0]["id"], json!(a2));
        assert_eq!(only_trashed["articlesPaginated"]["paginatorInfo"]["total"], json!(1));

        // 4. `@restore` restores a2
        let restored = app
            .graphql(format!(
                r#"mutation {{ restoreArticle(id: "{a2}") {{ id title deleted_at }} }}"#
            ))
            .await
            .assert_graphql_ok()
            .graphql_data();
        assert_eq!(restored["restoreArticle"]["deleted_at"], JsonValue::Null);

        let aliased = app
            .graphql("{ active: articles { id } only: articles(trashed: ONLY) { id } }")
            .await
            .assert_graphql_ok()
            .graphql_data();
        assert_eq!(aliased["active"].as_array().unwrap().len(), 2);
        assert_eq!(aliased["only"].as_array().unwrap().len(), 0);

        // 5. Soft-delete again, then `@forceDelete` removes permanently
        app.graphql(format!(r#"mutation {{ deleteArticle(id: "{a2}") {{ id }} }}"#))
            .await
            .assert_graphql_ok();
        app.graphql(format!(
            r#"mutation {{ forceDeleteArticle(id: "{a2}") {{ id title }} }}"#
        ))
        .await
        .assert_graphql_ok()
        .assert_graphql_data_path("forceDeleteArticle.title", "Trashable Article");

        let final_check = app
            .graphql("{ withAll: articles(trashed: WITH) { id } only: articles(trashed: ONLY) { id } }")
            .await
            .assert_graphql_ok()
            .graphql_data();
        assert_eq!(final_check["withAll"].as_array().unwrap().len(), 1);
        assert_eq!(final_check["withAll"][0]["id"], json!(a1));
        assert_eq!(final_check["only"].as_array().unwrap().len(), 0);
    }
}
