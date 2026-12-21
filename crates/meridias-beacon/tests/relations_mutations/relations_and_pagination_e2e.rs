//! Fase 6 end-to-end integration tests for `@paginate`, all 11 relation directives,
//! cohort anti-N+1 batch loading (`QueryCounter`), `@with` / `@withCount` / `@withRelation` /
//! `@lazyLoad`, relation `@count` / `@aggregate`, `SchemaValidator` Fase 6 rules, and
//! `--no-default-features` behavior.

use std::sync::Arc;

use meridias_beacon::ast::DocumentAST;
use meridias_beacon::config::PaginationConfig;
use meridias_beacon::error::MeridiasBeaconError;
use meridias_beacon::provider::MeridiasBeaconRegistry;
use meridias_beacon::schema::{
    InMemorySchemaSourceProvider, SchemaBuilder, SchemaPrintOptions, SchemaPrinter, SchemaValidator,
};

#[test]
fn schema_validator_validates_fase6_directives_and_rejects_invalid_usages() {
    let valid_sdl = r#"
        union Commentable = Post | Video

        type RolePivot {
            assigned_at: String
            is_primary: Boolean
        }

        type CustomRoleEdge {
            cursor: String!
            node: Role!
            pivot: RolePivot
            assigned_at: String
        }

        type Profile @model(class: "UserProfile") {
            id: ID!
            bio: String!
            user: User! @belongsTo
            badge: Badge @hasOne
        }

        type Badge {
            id: ID!
            title: String!
        }

        type Role {
            id: ID!
            title: String!
            pivot: RolePivot
        }

        type Tag {
            id: ID!
            name: String!
            posts: [Post!]! @morphedByMany
        }

        type Comment {
            id: ID!
            body: String!
            commentable: Commentable @morphTo
        }

        type Video {
            id: ID!
            title: String!
        }

        type Post {
            id: ID!
            title: String!
            views: Int!
            author: User! @belongsTo
            featuredComment: Comment @morphOne
            comments: [Comment!]! @morphMany
            tags: [Tag!]! @morphToMany
        }

        type User {
            id: ID!
            name: String!
            posts_count: Int!
            profile: Profile @hasOne
            posts(published: Boolean @eq): [Post!]! @hasMany(scopes: ["published"])
            paginatedPosts: [Post!]! @hasMany(relation: "posts", type: PAGINATOR, defaultCount: 5, maxCount: 20)
            roles: [Role!]! @belongsToMany
            rolesConn: [Role!]! @belongsToMany(relation: "roles", type: CONNECTION, edgeType: "CustomRoleEdge")
            primaryBadge: Badge @hasOneThrough
            postComments: [Comment!]! @hasManyThrough
            postsCount: Int! @count(relation: "posts")
            postsViewsSum: Int! @aggregate(relation: "posts", column: "views", function: SUM)
        }

        type Query {
            users: [User!]! @paginate(defaultCount: 10, maxCount: 50)
            usersSimple: [User!]! @paginate(model: "User", type: SIMPLE)
            usersConn: [User!]! @paginate(model: "User", type: CONNECTION)
            eagerUsers: [User!]! @all(model: "User") @with(relation: "profile") @withCount(relation: "posts")
            scopedUsers: [User!]! @all(model: "User") @withRelation(relation: "posts", scopes: ["published"])
            lazyUsers: [User!]! @all(model: "User") @lazyLoad(relations: ["profile", "posts"])
        }
    "#;

    let doc = DocumentAST::from_sdl(valid_sdl).expect("valid SDL");
    SchemaValidator::new()
        .validate(&doc)
        .expect("valid Fase 6 SDL passes validation");

    let invalid_cases = [
        (
            "non-list @paginate without explicit Paginator object",
            "type User { id: ID! } type Query { user: User @paginate }",
        ),
        (
            "empty @paginate builder",
            r#"type User { id: ID! } type Query { users: [User!]! @paginate(builder: "") }"#,
        ),
        (
            "negative @paginate defaultCount",
            "type User { id: ID! } type Query { users: [User!]! @paginate(defaultCount: -1) }",
        ),
        (
            "maxCount < defaultCount",
            "type User { id: ID! } type Query { users: [User!]! @paginate(defaultCount: 20, maxCount: 5) }",
        ),
        (
            "@paginate allowUnlimited with maxCount",
            "type User { id: ID! } type Query { users: [User!]! @paginate(allowUnlimited: true, maxCount: 50) }",
        ),
        (
            "@hasMany allowUnlimited with maxCount",
            "type Post { id: ID! } type User { id: ID! posts: [Post!]! @hasMany(type: PAGINATOR, allowUnlimited: true, maxCount: 10) } type Query { ping: String! }",
        ),
        (
            "@belongsTo on list field",
            "type User { id: ID! } type Post { id: ID! users: [User!]! @belongsTo } type Query { ping: String! }",
        ),
        (
            "@hasOne on list field",
            "type Profile { id: ID! } type User { id: ID! profiles: [Profile!]! @hasOne } type Query { ping: String! }",
        ),
        (
            "@hasMany on singular object field without pagination",
            "type Post { id: ID! } type User { id: ID! post: Post @hasMany } type Query { ping: String! }",
        ),
        (
            "@morphTo on list field",
            "union Any = Post type Post { id: ID! } type Comment { id: ID! parents: [Any!]! @morphTo } type Query { ping: String! }",
        ),
        (
            "@hasManyThrough on singular field",
            "type Comment { id: ID! } type User { id: ID! c: Comment @hasManyThrough } type Query { ping: String! }",
        ),
        (
            "empty @with relation",
            r#"type User { id: ID! } type Query { users: [User!]! @all @with(relation: "") }"#,
        ),
        (
            "empty @withCount relation",
            r#"type User { id: ID! } type Query { users: [User!]! @all @withCount(relation: "") }"#,
        ),
        (
            "empty @withRelation relation",
            r#"type User { id: ID! } type Query { users: [User!]! @all @withRelation(relation: "") }"#,
        ),
        (
            "empty @lazyLoad relations list",
            "type User { id: ID! } type Query { users: [User!]! @all @lazyLoad(relations: []) }",
        ),
        (
            "empty string inside @lazyLoad relations",
            r#"type User { id: ID! } type Query { users: [User!]! @all @lazyLoad(relations: [""]) }"#,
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
async fn schema_builder_applies_pagination_manipulator_to_roots_and_relations() {
    let sdl = r#"
        type RolePivot {
            assigned_at: String
        }

        type CustomRoleEdge {
            cursor: String!
            node: Role!
            pivot: RolePivot
            assigned_at: String
        }

        type Role {
            id: ID!
            title: String!
        }

        type Post {
            id: ID!
            title: String!
        }

        type User {
            id: ID!
            name: String!
            posts: [Post!]! @hasMany(type: PAGINATOR, defaultCount: 4)
            roles: [Role!]! @belongsToMany(type: CONNECTION, edgeType: "CustomRoleEdge")
        }

        type Query {
            users: [User!]! @paginate(defaultCount: 10, maxCount: 25)
            usersSimple: [User!]! @paginate(type: SIMPLE)
            usersConn: [User!]! @paginate(type: CONNECTION)
        }
    "#;

    let reg = MeridiasBeaconRegistry {
        pagination: PaginationConfig {
            default_count: Some(10),
            max_count: Some(25),
            ..Default::default()
        },
        ..Default::default()
    };
    let source = Arc::new(InMemorySchemaSourceProvider::new("schema.graphql", sdl));
    let built = SchemaBuilder::new(source)
        .with_registry(reg)
        .build_document()
        .await
        .expect("SchemaBuilder compiles paginated roots and relations cleanly");

    let printed = SchemaPrinter::print(built.document.schema(), SchemaPrintOptions::clean());
    assert!(printed.contains("type UserPaginator"));
    assert!(printed.contains("type UserSimplePaginator"));
    assert!(printed.contains("type UserConnection"));
    assert!(printed.contains("type PostPaginator"));
    assert!(printed.contains("type RoleConnection"));
    assert!(printed.contains("type CustomRoleEdge"));
    assert!(printed.contains("type PaginatorInfo"));
    assert!(printed.contains("type SimplePaginatorInfo"));
    assert!(printed.contains("type PageInfo"));
}

#[cfg(not(feature = "database"))]
mod no_database_tests {
    use meridias_beacon::execution::{ExecutableSchema, execute_query};
    use serde_json::json;

    #[tokio::test]
    async fn paginate_and_relations_report_clear_database_feature_error() {
        let sdl = r#"
            type Post {
                id: Int!
                title: String!
            }
            type User {
                id: Int!
                name: String!
                posts: [Post!]! @hasMany
            }
            type Query {
                users: [User!]! @paginate
                user: User
            }
        "#;

        let mut schema = ExecutableSchema::parse(sdl).expect("parses cleanly");
        let resp = execute_query(&schema, "{ users(first: 5) { data { id } } }", None, None, true).await;
        assert_eq!(resp.errors.len(), 1);
        assert!(
            resp.errors[0].message.contains("database"),
            "unexpected @paginate error without database feature: {}",
            resp.errors[0].message
        );

        schema.register_resolver("Query.user", |_root, _info| async {
            Ok(meridias_beacon::execution::ResolvedValue::from_json(json!({
                "id": 1,
                "name": "Alice"
            })))
        });
        let rel_resp =
            execute_query(&schema, "{ user { id posts { id } } }", None, None, true).await;
        assert_eq!(rel_resp.errors.len(), 1);
        assert!(
            rel_resp.errors[0].message.contains("database"),
            "unexpected relation error without database feature: {}",
            rel_resp.errors[0].message
        );
    }
}

#[cfg(feature = "database")]
mod db_tests {
    use std::collections::BTreeMap;

    use laravel::Application;
    use laravel::db::{Builder, DatabaseManager, col};
    use laravel::model::{
        BelongsTo, BelongsToMany, HasMany, HasManyThrough, HasOne, HasOneThrough,
        MorphKey, MorphMany, MorphOne, MorphTo, MorphToMany, MorphType, MorphedByMany, create,
        join_row, model, morph,
    };
    use meridias_beacon::config::PaginationConfig;
    use meridias_beacon::execution::{ExecutableSchema, ResolvedValue, execute_query};
    use meridias_beacon::orm::{QueryCounter, RelationKind, RelationSpec};
    use meridias_beacon::pagination::{PaginationArgs, paginate_slice};
    use meridias_beacon::provider::MeridiasBeaconServiceProvider;
    use meridias_beacon::scope;
    use meridias_beacon::testing::{GraphQLTestResponseExt, MakesGraphQLRequests};
    use serde_json::{Value as JsonValue, json};

    // -------------------------------------------------------------------------
    // Models covering all 11 Laravel relation kinds
    // -------------------------------------------------------------------------

    #[morph]
    #[allow(clippy::large_enum_variant)]
    pub enum P6iCommentable {
        P6iPost(P6iPost),
        P6iVideo(P6iVideo),
    }

    #[morph]
    #[allow(clippy::large_enum_variant)]
    pub enum P6iTaggableTarget {
        P6iPost(P6iPost),
        P6iVideo(P6iVideo),
    }

    #[join_row(table = "p6i_taggables")]
    pub struct P6iTaggable {
        pub taggable: MorphKey<P6iTaggableTarget>,
        pub p6i_tag_id: i64,
        pub assigned_by: Option<String>,
    }

    #[meridias_beacon::model]
    #[model(table = "p6i_users")]
    pub struct P6iUser {
        pub id: i64,
        pub name: String,
        pub active: bool,

        #[has_one(foreign_key = "owner_id", local_key = "id")]
        pub profile: HasOne<Option<P6iProfile>>,

        #[has_many(foreign_key = "author_id", local_key = "id")]
        pub posts: HasMany<P6iPost>,

        #[belongs_to_many(
            table = "p6i_role_user",
            foreign_join_key = "user_id",
            related_join_key = "role_id"
        )]
        #[meridias_beacon(relation(pivot_columns = ["assigned_at", "is_primary"]))]
        pub roles: BelongsToMany<P6iRole>,

        #[has_one_through(P6iUser::profile, P6iProfile::badge)]
        #[meridias_beacon(relation(
            through = "p6i_profiles",
            first_key = "owner_id",
            second_key = "profile_id",
            second_local_key = "id"
        ))]
        pub primary_badge: HasOneThrough<Option<P6iBadge>>,

        #[has_many_through(P6iUser::posts, P6iPost::comments)]
        #[meridias_beacon(relation(
            through = "p6i_posts",
            first_key = "author_id",
            second_key = "commentable_id",
            second_local_key = "id"
        ))]
        pub post_comments: HasManyThrough<P6iComment>,
    }

    #[meridias_beacon::model]
    #[model(table = "p6i_profiles")]
    pub struct P6iProfile {
        pub id: i64,
        pub owner_id: i64,
        pub bio: String,

        #[belongs_to(foreign_key = "owner_id", owner_key = "id")]
        pub user: BelongsTo<P6iUser>,

        #[has_one(foreign_key = "profile_id", local_key = "id")]
        pub badge: HasOne<Option<P6iBadge>>,
    }

    #[meridias_beacon::model]
    #[model(table = "p6i_badges")]
    pub struct P6iBadge {
        pub id: i64,
        pub profile_id: i64,
        pub title: String,
    }

    #[meridias_beacon::model]
    #[model(table = "p6i_roles")]
    pub struct P6iRole {
        pub id: i64,
        pub title: String,
    }

    #[model(table = "p6i_role_user")]
    pub struct P6iRoleUser {
        pub id: i64,
        pub user_id: i64,
        pub role_id: i64,
        pub assigned_at: String,
        pub is_primary: bool,
    }

    #[model(table = "p6i_taggables")]
    pub struct P6iTaggableRow {
        pub id: i64,
        pub taggable_type: String,
        pub taggable_id: i64,
        pub p6i_tag_id: i64,
        pub assigned_by: String,
    }

    #[meridias_beacon::model]
    #[model(table = "p6i_posts", morph = "p6i_post")]
    pub struct P6iPost {
        pub id: i64,
        pub author_id: i64,
        pub title: String,
        pub views: i64,
        pub published: bool,

        #[belongs_to(foreign_key = "author_id", owner_key = "id")]
        pub author: BelongsTo<P6iUser>,

        #[morph_one(P6iComment::commentable, local_key = "id")]
        pub featured_comment: MorphOne<Option<P6iComment>>,

        #[morph_many(P6iComment::commentable, local_key = "id")]
        pub comments: MorphMany<P6iComment>,

        #[morph_to_many(P6iTaggable::taggable, related_join_key = "p6i_tag_id")]
        #[meridias_beacon(relation(
            pivot_table = "p6i_taggables",
            foreign_pivot_key = "taggable_id",
            pivot_columns = ["assigned_by"]
        ))]
        pub tags: MorphToMany<P6iTag, P6iTaggable>,
    }

    #[scope(model = P6iPost, name = "published")]
    pub fn published_posts(query: Builder<P6iPost>) -> Builder<P6iPost> {
        query.filter(col("published").eq(true))
    }

    #[scope(model = P6iUser, name = "active")]
    pub fn active_users(query: Builder<P6iUser>) -> Builder<P6iUser> {
        query.filter(col("active").eq(true))
    }

    #[meridias_beacon::model]
    #[model(table = "p6i_videos", morph = "p6i_video")]
    pub struct P6iVideo {
        pub id: i64,
        pub title: String,
    }

    #[meridias_beacon::model]
    #[model(table = "p6i_comments")]
    pub struct P6iComment {
        pub id: i64,
        pub post_id: Option<i64>,
        pub commentable_type: MorphType<P6iCommentable>,
        pub commentable_id: i64,
        pub body: String,

        #[morph_to]
        #[meridias_beacon(relation(
            morph_name = "commentable",
            morph_type = "commentable_type",
            morph_id = "commentable_id"
        ))]
        pub commentable: MorphTo<P6iCommentable>,
    }

    #[meridias_beacon::model]
    #[model(table = "p6i_tags")]
    pub struct P6iTag {
        pub id: i64,
        pub name: String,

        #[morphed_by_many(P6iTaggable::taggable, foreign_join_key = "p6i_tag_id")]
        #[meridias_beacon(relation(
            pivot_table = "p6i_taggables",
            related_pivot_key = "taggable_id",
            morph_type = "taggable_type",
            pivot_columns = ["assigned_by"]
        ))]
        pub posts: MorphedByMany<P6iPost, P6iTaggable>,
    }

    const PHASE6_SDL: &str = r#"
        union CommentableView = PostView | VideoView

        type RolePivot {
            assigned_at: String
            is_primary: Boolean
        }

        type TagPivot {
            assigned_by: String
        }

        type RoleEdge {
            cursor: String!
            node: RoleView!
            pivot: RolePivot
            assigned_at: String
            is_primary: Boolean
        }

        type BadgeView @model(class: "P6iBadge") {
            id: Int!
            profile_id: Int!
            title: String!
        }

        type ProfileView @model(class: "P6iProfile") {
            id: Int!
            owner_id: Int!
            bio: String!
            user: UserView! @belongsTo
            badge: BadgeView @hasOne
        }

        type RoleView @model(class: "P6iRole") {
            id: Int!
            title: String!
            pivot: RolePivot
        }

        type TagView @model(class: "P6iTag") {
            id: Int!
            name: String!
            pivot: TagPivot
            posts: [PostView!]! @morphedByMany
        }

        type VideoView @model(class: "P6iVideo") {
            id: Int!
            title: String!
        }

        type CommentView @model(class: "P6iComment") {
            id: Int!
            commentable_type: String!
            commentable_id: Int!
            body: String!
            commentable: CommentableView @morphTo
        }

        type PostView @model(class: "P6iPost") {
            id: Int!
            author_id: Int!
            title: String!
            views: Int!
            published: Boolean!
            author: UserView! @belongsTo
            featured_comment: CommentView @morphOne
            comments: [CommentView!]! @morphMany
            commentsPaginated: [CommentView!]! @morphMany(relation: "comments", type: PAGINATOR)
            tags: [TagView!]! @morphToMany
            pivot: TagPivot
        }

        type UserView @model(class: "P6iUser") {
            id: Int!
            name: String!
            active: Boolean!
            posts_count: Int
            profile: ProfileView @hasOne
            posts(published: Boolean @eq, limit: Int @limit): [PostView!]! @hasMany
            publishedPosts: [PostView!]! @hasMany(relation: "posts", scopes: ["published"])
            postsPaginated: [PostView!]! @hasMany(relation: "posts", type: PAGINATOR, defaultCount: 2, maxCount: 5)
            postsUnlimited: [PostView!]! @hasMany(relation: "posts", type: PAGINATOR, allowUnlimited: true, maxCount: null)
            postsConn: [PostView!]! @hasMany(relation: "posts", type: CONNECTION)
            roles: [RoleView!]! @belongsToMany
            rolesConn: [RoleView!]! @belongsToMany(relation: "roles", type: CONNECTION, edgeType: "RoleEdge")
            primary_badge: BadgeView @hasOneThrough
            post_comments: [CommentView!]! @hasManyThrough
            totalPosts: Int! @count(relation: "posts")
            publishedPostCount: Int! @count(relation: "posts", scopes: ["published"])
            totalViews: Int! @aggregate(relation: "posts", column: "views", function: SUM)
            avgViews: Float! @aggregate(relation: "posts", column: "views", function: AVG)
            maxViews: Int! @aggregate(relation: "posts", column: "views", function: MAX)
        }

        type Query {
            users(active: Boolean @eq): [UserView!]! @all(model: "P6iUser")
            usersWithProfile: [UserView!]! @all(model: "P6iUser") @with(relation: "profile")
            usersWithCount: [UserView!]! @all(model: "P6iUser") @withCount(relation: "posts")
            usersWithPublishedPosts: [UserView!]! @all(model: "P6iUser") @withRelation(relation: "posts", scopes: ["published"])
            usersLazyLoaded: [UserView!]! @all(model: "P6iUser") @lazyLoad(relations: ["profile", "posts"])

            usersPaginated(active: Boolean @eq): [UserView!]!
                @paginate(model: "P6iUser", defaultCount: 3, maxCount: 5)
            usersScopedPaginated: [UserView!]!
                @paginate(model: "P6iUser", scopes: ["active"], defaultCount: 2, maxCount: 5)
            usersSimple: [UserView!]!
                @paginate(model: "P6iUser", type: SIMPLE, defaultCount: 3, maxCount: 5)
            usersConn: [UserView!]!
                @paginate(model: "P6iUser", type: CONNECTION, defaultCount: 3, maxCount: 10)
            usersUnlimited: [UserView!]!
                @paginate(model: "P6iUser", allowUnlimited: true, maxCount: null)
            usersUnlimitedDefaulted: [UserView!]!
                @paginate(model: "P6iUser", allowUnlimited: true, maxCount: null, defaultCount: 3)
            usersSimpleUnlimited: [UserView!]!
                @paginate(model: "P6iUser", type: SIMPLE, allowUnlimited: true, maxCount: null)
            usersConnUnlimited: [UserView!]!
                @paginate(model: "P6iUser", type: CONNECTION, allowUnlimited: true, maxCount: null)
            customUsers: [UserView!]!
                @paginate(model: "P6iUser", builder: "p6_custom_users", defaultCount: 2, maxCount: 10)
            customUsersConn: [UserView!]!
                @paginate(model: "P6iUser", type: CONNECTION, builder: "p6_custom_users")

            comments: [CommentView!]! @all(model: "P6iComment")
            tags: [TagView!]! @all(model: "P6iTag")
        }
    "#;

    fn sqlite_phase6_app() -> Application {
        Application::configure()
            .for_testing(env!("CARGO_MANIFEST_DIR"))
            .with_envs([
                ("DB_CONNECTION", "sqlite"),
                ("DATABASE_URL", "sqlite::memory:"),
            ])
            .with_providers(|providers| {
                providers.add(
                    MeridiasBeaconServiceProvider::new()
                        .schema_sdl(PHASE6_SDL)
                        .pagination(PaginationConfig {
                            default_count: Some(3),
                            max_count: Some(10),
                            ..Default::default()
                        })
                        // Register clean non-morph HasManyThrough target on P6iUser
                        .register_relation::<P6iUser>(
                            RelationSpec::new("post_comments", RelationKind::HasManyThrough, "P6iComment")
                                .with_through_table("p6i_posts")
                                .with_first_key("author_id")
                                .with_second_key("post_id")
                                .with_second_local_key("id"),
                        )
                        .register_paginated_builder(
                            "p6_custom_users",
                            |_args: BTreeMap<String, JsonValue>, pag: PaginationArgs| async move {
                                let rows: Vec<ResolvedValue> = (101..=105)
                                    .map(|id| {
                                        ResolvedValue::from_json(json!({
                                            "id": id,
                                            "name": format!("Custom {id}"),
                                            "active": true
                                        }))
                                    })
                                    .collect();
                                paginate_slice(rows, &pag)
                            },
                        ),
                );
            })
            .create()
    }

    async fn setup_schema_and_seed(app: &Application) {
        let db = app.resolve::<DatabaseManager>().await;
        let conn = db.default_connection().expect("sqlite connection");

        conn.schema()
            .create("p6i_users", |t| {
                t.id();
                t.string("name");
                t.boolean("active");
            })
            .await
            .unwrap();
        conn.schema()
            .create("p6i_profiles", |t| {
                t.id();
                t.integer("owner_id");
                t.string("bio");
            })
            .await
            .unwrap();
        conn.schema()
            .create("p6i_badges", |t| {
                t.id();
                t.integer("profile_id");
                t.string("title");
            })
            .await
            .unwrap();
        conn.schema()
            .create("p6i_roles", |t| {
                t.id();
                t.string("title");
            })
            .await
            .unwrap();
        conn.schema()
            .create("p6i_role_user", |t| {
                t.id();
                t.integer("user_id");
                t.integer("role_id");
                t.string("assigned_at");
                t.boolean("is_primary");
            })
            .await
            .unwrap();
        conn.schema()
            .create("p6i_posts", |t| {
                t.id();
                t.integer("author_id");
                t.string("title");
                t.integer("views");
                t.boolean("published");
            })
            .await
            .unwrap();
        conn.schema()
            .create("p6i_videos", |t| {
                t.id();
                t.string("title");
            })
            .await
            .unwrap();
        conn.schema()
            .create("p6i_comments", |t| {
                t.id();
                t.integer("post_id").nullable();
                t.string("commentable_type");
                t.integer("commentable_id");
                t.string("body");
            })
            .await
            .unwrap();
        conn.schema()
            .create("p6i_tags", |t| {
                t.id();
                t.string("name");
            })
            .await
            .unwrap();
        conn.schema()
            .create("p6i_taggables", |t| {
                t.id();
                t.string("taggable_type");
                t.integer("taggable_id");
                t.integer("p6i_tag_id");
                t.string("assigned_by");
            })
            .await
            .unwrap();

        // Roles & tags
        let admin_role = create!(P6iRole {
            title: "Admin".to_owned(),
        })
        .await
        .unwrap();
        let editor_role = create!(P6iRole {
            title: "Editor".to_owned(),
        })
        .await
        .unwrap();
        let viewer_role = create!(P6iRole {
            title: "Viewer".to_owned(),
        })
        .await
        .unwrap();

        let tag_rust = create!(P6iTag {
            name: "rust".to_owned(),
        })
        .await
        .unwrap();
        let tag_gql = create!(P6iTag {
            name: "graphql".to_owned(),
        })
        .await
        .unwrap();

        let video1 = create!(P6iVideo {
            title: "Async Deep Dive".to_owned(),
        })
        .await
        .unwrap();
        create!(P6iComment {
            post_id: None,
            commentable_type: MorphType::of::<P6iVideo>(),
            commentable_id: video1.id,
            body: "Great video!".to_owned(),
        })
        .await
        .unwrap();

        // 10 users -> 3 posts each (30 posts) -> 2 comments each (60 post comments)
        for u in 1..=10_i64 {
            let user = create!(P6iUser {
                name: format!("User {u}"),
                active: u <= 7,
            })
            .await
            .unwrap();

            let profile = create!(P6iProfile {
                owner_id: user.id,
                bio: format!("Bio for User {u}"),
            })
            .await
            .unwrap();

            if u <= 5 {
                create!(P6iBadge {
                    profile_id: profile.id,
                    title: format!("Gold Badge {u}"),
                })
                .await
                .unwrap();
            }

            // Pivot rows in p6i_role_user for first few users
            create!(P6iRoleUser {
                user_id: user.id,
                role_id: admin_role.id,
                assigned_at: "2026-01-01".to_owned(),
                is_primary: true,
            })
            .await
            .unwrap();
            if u == 1 {
                for (r_id, date) in [(editor_role.id, "2026-01-02"), (viewer_role.id, "2026-01-03")] {
                    create!(P6iRoleUser {
                        user_id: user.id,
                        role_id: r_id,
                        assigned_at: date.to_owned(),
                        is_primary: false,
                    })
                    .await
                    .unwrap();
                }
            }

            for p in 1..=3_i64 {
                let post = create!(P6iPost {
                    author_id: user.id,
                    title: format!("Post {u}-{p}"),
                    views: p * 10, // per user: 10 + 20 + 30 = 60
                    published: p != 3,
                })
                .await
                .unwrap();

                if u == 1 && p == 1 {
                    for (t_id, who) in [(tag_rust.id, "alice"), (tag_gql.id, "bob")] {
                        create!(P6iTaggableRow {
                            taggable_type: "p6i_post".to_owned(),
                            taggable_id: post.id,
                            p6i_tag_id: t_id,
                            assigned_by: who.to_owned(),
                        })
                        .await
                        .unwrap();
                    }
                }

                for c in 1..=2_i64 {
                    create!(P6iComment {
                        post_id: Some(post.id),
                        commentable_type: MorphType::of::<P6iPost>(),
                        commentable_id: post.id,
                        body: format!("Comment {u}-{p}-{c}"),
                    })
                    .await
                    .unwrap();
                }
            }
        }
    }

    #[laravel::test(app = sqlite_phase6_app)]
    async fn anti_n_plus_one_cohort_batching_enforces_strict_sql_query_counts(app: Application) {
        setup_schema_and_seed(&app).await;
        let counter = QueryCounter::attach_app(&app).await;

        // 1. 2-level batching: 10 users + 30 posts in STRICTLY 2 SQL queries
        counter.reset();
        let resp2 = app
            .graphql("{ users { id name posts { id title } } }")
            .await;
        let resp2_data = resp2.assert_graphql_ok().graphql_data();
        let users_json = resp2_data["users"].as_array().unwrap();
        assert_eq!(users_json.len(), 10);
        for (idx, user) in users_json.iter().enumerate() {
            let posts = user["posts"].as_array().unwrap();
            assert_eq!(posts.len(), 3, "user {} should have 3 posts", idx + 1);
        }
        assert_eq!(
            counter.count(),
            2,
            "expected strictly 2 SQL queries (1 users + 1 batched posts), got {:?}",
            counter.queries()
        );

        // 2. 3-level cohort batching: 10 users -> 30 posts -> 60 comments in STRICTLY 3 SQL queries
        counter.reset();
        let resp3 = app
            .graphql("{ users { id posts { id title comments { id body } } } }")
            .await;
        let resp3_data = resp3.assert_graphql_ok().graphql_data();
        let users3 = resp3_data["users"].as_array().unwrap();
        assert_eq!(users3.len(), 10);
        let mut total_comments = 0usize;
        for u in users3 {
            let posts = u["posts"].as_array().unwrap();
            assert_eq!(posts.len(), 3);
            for p in posts {
                let comments = p["comments"].as_array().unwrap();
                assert_eq!(comments.len(), 2);
                total_comments += comments.len();
            }
        }
        assert_eq!(total_comments, 60);
        assert_eq!(
            counter.count(),
            3,
            "expected strictly 3 SQL queries (1 per tree level), got {:?}",
            counter.queries()
        );

        // 3. Nested paginated relation batching: 10 users -> postsPaginated (2 per user) -> 1+1 = 2 SQL queries
        counter.reset();
        let resp_pag = app
            .graphql("{ users { id postsPaginated(first: 2, page: 1) { paginatorInfo { total count hasMorePages } data { id title } } } }")
            .await;
        let resp_pag_data = resp_pag.assert_graphql_ok().graphql_data();
        let users_pag = resp_pag_data["users"].as_array().unwrap();
        assert_eq!(users_pag.len(), 10);
        assert_eq!(users_pag[0]["postsPaginated"]["paginatorInfo"]["total"], json!(3));
        assert_eq!(users_pag[0]["postsPaginated"]["paginatorInfo"]["count"], json!(2));
        assert_eq!(users_pag[0]["postsPaginated"]["paginatorInfo"]["hasMorePages"], json!(true));
        assert_eq!(
            counter.count(),
            2,
            "expected strictly 2 SQL queries for batched paginated relation, got {:?}",
            counter.queries()
        );

        // 4. Disabling batchload_relations proves N+1 (1 + 10 = 11 SQL queries) vs 2 batched
        let mut unbatched_schema = ExecutableSchema::parse(PHASE6_SDL).expect("valid SDL");
        unbatched_schema.set_batchload_relations(false);
        counter.reset();
        let unbatched = execute_query(
            &unbatched_schema,
            "{ users { id posts { id } } }",
            None,
            None,
            false,
        )
        .await;
        assert!(unbatched.errors.is_empty());
        assert_eq!(
            counter.count(),
            11,
            "with batchload_relations=false expected 1 + 10 = 11 SQL queries, got {:?}",
            counter.queries()
        );
    }

    #[laravel::test(app = sqlite_phase6_app)]
    async fn all_eleven_relation_directives_and_filters_execute_cleanly(app: Application) {
        setup_schema_and_seed(&app).await;

        let resp = app
            .graphql(
                r#"{
                    users {
                        id
                        name
                        profile {
                            id
                            bio
                            user { id name }
                            badge { title }
                        }
                        posts(published: true, limit: 1) {
                            id
                            title
                            author { id name }
                            featured_comment { id body }
                            comments { id body }
                            tags {
                                id
                                name
                                pivot { assigned_by }
                            }
                        }
                        roles {
                            id
                            title
                            pivot { assigned_at is_primary }
                        }
                        rolesConn(first: 2) {
                            pageInfo { total count hasNextPage }
                            edges {
                                cursor
                                assigned_at
                                is_primary
                                pivot { assigned_at is_primary }
                                node { id title }
                            }
                        }
                        primary_badge { id title }
                        post_comments { id body }
                    }
                }"#,
            )
            .await;

        let resp_data = resp.assert_graphql_ok().graphql_data();
        let users = resp_data["users"].as_array().unwrap();
        assert_eq!(users.len(), 10);

        let u1 = &users[0];
        // @hasOne + nested @belongsTo
        assert_eq!(u1["profile"]["bio"], json!("Bio for User 1"));
        assert_eq!(u1["profile"]["user"]["name"], json!("User 1"));
        assert_eq!(u1["profile"]["badge"]["title"], json!("Gold Badge 1"));
        // @hasMany + filter + @limit + @belongsTo + @morphOne + @morphMany + @morphToMany
        let u1_posts = u1["posts"].as_array().unwrap();
        assert_eq!(u1_posts.len(), 1);
        assert_eq!(u1_posts[0]["author"]["name"], json!("User 1"));
        assert_eq!(u1_posts[0]["featured_comment"]["body"], json!("Comment 1-1-1"));
        assert_eq!(u1_posts[0]["comments"].as_array().unwrap().len(), 2);
        let tags = u1_posts[0]["tags"].as_array().unwrap();
        assert_eq!(tags.len(), 2);
        assert_eq!(tags[0]["name"], json!("rust"));
        assert_eq!(tags[0]["pivot"]["assigned_by"], json!("alice"));
        // @belongsToMany with pivot + Connection edge
        let roles = u1["roles"].as_array().unwrap();
        assert_eq!(roles.len(), 3);
        assert_eq!(roles[0]["title"], json!("Admin"));
        assert!(
            roles[0]["pivot"]["is_primary"] == json!(true)
                || roles[0]["pivot"]["is_primary"] == json!(1)
        );
        let roles_conn = &u1["rolesConn"];
        assert_eq!(roles_conn["pageInfo"]["total"], json!(3));
        assert_eq!(roles_conn["pageInfo"]["count"], json!(2));
        assert_eq!(roles_conn["pageInfo"]["hasNextPage"], json!(true));
        assert_eq!(roles_conn["edges"][0]["assigned_at"], json!("2026-01-01"));
        assert!(
            roles_conn["edges"][0]["pivot"]["is_primary"] == json!(true)
                || roles_conn["edges"][0]["pivot"]["is_primary"] == json!(1)
        );
        assert_eq!(roles_conn["edges"][0]["node"]["title"], json!("Admin"));
        // @hasOneThrough & @hasManyThrough
        assert_eq!(u1["primary_badge"]["title"], json!("Gold Badge 1"));
        assert_eq!(users[7]["primary_badge"], JsonValue::Null);
        assert_eq!(u1["post_comments"].as_array().unwrap().len(), 6);

        // @morphTo across P6iPost and P6iVideo + @morphedByMany inverse
        let morph_resp = app
            .graphql(
                r#"{
                    comments {
                        id
                        commentable_type
                        commentable {
                            __typename
                            ... on PostView { id title }
                            ... on VideoView { id title }
                        }
                    }
                    tags {
                        id
                        name
                        posts { id title pivot { assigned_by } }
                    }
                }"#,
            )
            .await;

        let morph_data = morph_resp.assert_graphql_ok().graphql_data();
        let comments = morph_data["comments"].as_array().unwrap();
        assert_eq!(comments[0]["commentable"]["__typename"], json!("VideoView"));
        assert_eq!(
            comments[0]["commentable"]["title"],
            json!("Async Deep Dive")
        );
        assert_eq!(comments[1]["commentable"]["__typename"], json!("PostView"));
        assert_eq!(comments[1]["commentable"]["title"], json!("Post 1-1"));

        let tags_list = morph_data["tags"].as_array().unwrap();
        assert_eq!(tags_list[0]["posts"].as_array().unwrap().len(), 1);
        assert_eq!(tags_list[0]["posts"][0]["title"], json!("Post 1-1"));
        assert_eq!(
            tags_list[0]["posts"][0]["pivot"]["assigned_by"],
            json!("alice")
        );
    }

    #[laravel::test(app = sqlite_phase6_app)]
    async fn eager_loading_and_relation_count_aggregate_work_with_batching(app: Application) {
        setup_schema_and_seed(&app).await;
        let counter = QueryCounter::attach_app(&app).await;

        // @with(relation: "profile") primes profile so querying profile issues no extra SQL query!
        counter.reset();
        let with_resp = app
            .graphql("{ usersWithProfile { id profile { id bio } } }")
            .await;
        assert_eq!(with_resp.assert_graphql_ok().graphql_data()["usersWithProfile"].as_array().unwrap().len(), 10);
        assert_eq!(counter.count(), 2, "queries: {:?}", counter.queries());

        // @withCount(relation: "posts") populates `posts_count` in 2 SQL queries (users + grouped count)
        counter.reset();
        let wc_resp = app
            .graphql("{ usersWithCount { id posts_count } }")
            .await;
        let wc_data = wc_resp.assert_graphql_ok().graphql_data();
        let wc_users = wc_data["usersWithCount"].as_array().unwrap();
        assert_eq!(wc_users[0]["posts_count"], json!(3));
        assert_eq!(counter.count(), 2, "queries: {:?}", counter.queries());

        // @withRelation(relation: "posts", scopes: ["published"]) respects scopes
        counter.reset();
        let wr_resp = app
            .graphql("{ usersWithPublishedPosts { id posts { id published } } }")
            .await;
        let wr_data = wr_resp.assert_graphql_ok().graphql_data();
        let wr_users = wr_data["usersWithPublishedPosts"].as_array().unwrap();
        assert_eq!(wr_users[0]["posts"].as_array().unwrap().len(), 2);
        assert_eq!(counter.count(), 2, "queries: {:?}", counter.queries());

        // @lazyLoad(relations: ["profile", "posts"]) primes both in 1 + 2 = 3 SQL queries
        counter.reset();
        let ll_resp = app
            .graphql("{ usersLazyLoaded { id profile { bio } posts { id } } }")
            .await;
        let ll_data = ll_resp.assert_graphql_ok().graphql_data();
        let ll_users = ll_data["usersLazyLoaded"].as_array().unwrap();
        assert_eq!(ll_users[0]["profile"]["bio"], json!("Bio for User 1"));
        assert_eq!(ll_users[0]["posts"].as_array().unwrap().len(), 3);
        assert_eq!(counter.count(), 3, "queries: {:?}", counter.queries());

        // @count(relation: ...) & @aggregate(relation: ...) batched in 1 SQL query each
        counter.reset();
        let agg_resp = app
            .graphql(
                r#"{
                    users {
                        id
                        totalPosts
                        publishedPostCount
                        totalViews
                        avgViews
                        maxViews
                    }
                }"#,
            )
            .await;
        let agg_data = agg_resp.assert_graphql_ok().graphql_data();
        let agg_users = agg_data["users"].as_array().unwrap();
        assert_eq!(agg_users[0]["totalPosts"], json!(3));
        assert_eq!(agg_users[0]["publishedPostCount"], json!(2));
        assert_eq!(agg_users[0]["totalViews"], json!(60));
        assert_eq!(agg_users[0]["avgViews"], json!(20.0));
        assert_eq!(agg_users[0]["maxViews"], json!(30));
        // 1 query for users + 5 batched queries (totalPosts, publishedPostCount, totalViews, avgViews, maxViews) = 6 queries
        assert_eq!(counter.count(), 6, "queries: {:?}", counter.queries());
    }

    #[laravel::test(app = sqlite_phase6_app)]
    async fn root_pagination_all_modes_fast_paths_and_custom_builder(app: Application) {
        setup_schema_and_seed(&app).await;
        let counter = QueryCounter::attach_app(&app).await;

        // 1. PAGINATOR with defaultCount=3, page 2
        counter.reset();
        let pag_resp = app
            .graphql(
                r#"{
                    usersPaginated(page: 2) {
                        paginatorInfo { total count currentPage perPage lastPage hasMorePages }
                        data { id name }
                    }
                }"#,
            )
            .await;
        let p = &pag_resp.assert_graphql_ok().graphql_data()["usersPaginated"];
        assert_eq!(p["paginatorInfo"]["total"], json!(10));
        assert_eq!(p["paginatorInfo"]["count"], json!(3));
        assert_eq!(p["paginatorInfo"]["currentPage"], json!(2));
        assert_eq!(p["paginatorInfo"]["perPage"], json!(3));
        assert_eq!(p["paginatorInfo"]["lastPage"], json!(4));
        assert_eq!(p["paginatorInfo"]["hasMorePages"], json!(true));
        assert_eq!(p["data"][0]["name"], json!("User 4"));
        assert_eq!(counter.count(), 2); // COUNT + rows

        // 2. PAGINATOR first: 0 -> 1 SQL COUNT query only (empty data)
        counter.reset();
        let zero_pag = app
            .graphql("{ usersPaginated(first: 0) { paginatorInfo { total count } data { id } } }")
            .await;
        assert_eq!(zero_pag.assert_graphql_ok().graphql_data()["usersPaginated"]["paginatorInfo"]["total"], json!(10));
        assert_eq!(zero_pag.assert_graphql_ok().graphql_data()["usersPaginated"]["paginatorInfo"]["count"], json!(0));
        assert_eq!(zero_pag.assert_graphql_ok().graphql_data()["usersPaginated"]["data"], json!([]));
        assert_eq!(counter.count(), 1);

        // 3. Scoped + filtered PAGINATOR + exceeding maxCount error
        let scoped_pag = app
            .graphql("{ usersScopedPaginated { paginatorInfo { total } data { id } } }")
            .await;
        assert_eq!(
            scoped_pag.assert_graphql_ok().graphql_data()["usersScopedPaginated"]["paginatorInfo"]["total"],
            json!(7)
        );
        assert!(
            !app.graphql("{ usersPaginated(first: 99) { data { id } } }")
                .await
                .graphql_errors()
                .is_empty()
        );

        // 4. SIMPLE paginator + first: 0 -> STRICTLY 0 SQL queries!
        let simple_resp = app
            .graphql(
                "{ usersSimple(first: 4, page: 2) { paginatorInfo { count currentPage perPage hasMorePages } data { id name } } }",
            )
            .await;
        let s = &simple_resp.assert_graphql_ok().graphql_data()["usersSimple"];
        assert_eq!(s["paginatorInfo"]["count"], json!(4));
        assert_eq!(s["paginatorInfo"]["hasMorePages"], json!(true));
        assert_eq!(s["data"][0]["name"], json!("User 5"));

        counter.reset();
        let zero_simple = app
            .graphql("{ usersSimple(first: 0) { paginatorInfo { count hasMorePages } data { id } } }")
            .await;
        assert_eq!(zero_simple.assert_graphql_ok().graphql_data()["usersSimple"]["data"], json!([]));
        assert_eq!(counter.count(), 0);

        // 5. CONNECTION forward (`first`/`after`) and backward (`last`/`before`)
        let conn1 = app
            .graphql(
                "{ usersConn(first: 3) { pageInfo { total count hasNextPage hasPreviousPage endCursor } edges { cursor node { id } } } }",
            )
            .await;
        let c1 = &conn1.assert_graphql_ok().graphql_data()["usersConn"];
        assert_eq!(c1["pageInfo"]["total"], json!(10));
        assert_eq!(c1["pageInfo"]["count"], json!(3));
        assert_eq!(c1["pageInfo"]["hasNextPage"], json!(true));
        assert_eq!(c1["pageInfo"]["hasPreviousPage"], json!(false));
        let end_cursor = c1["pageInfo"]["endCursor"].as_str().unwrap().to_owned();

        let conn_after_query = format!(
            r#"{{ usersConn(first: 2, after: "{end_cursor}") {{ pageInfo {{ hasPreviousPage }} edges {{ node {{ id }} }} }} }}"#
        );
        let conn2 = app.graphql(&conn_after_query).await;
        conn2.assert_graphql_ok();
        let c2 = &conn2.assert_graphql_ok().graphql_data()["usersConn"];
        assert_eq!(c2["pageInfo"]["hasPreviousPage"], json!(true));
        assert_eq!(c2["edges"][0]["node"]["id"], json!(4));

        let conn3 = app
            .graphql("{ usersConn(last: 2) { pageInfo { hasPreviousPage hasNextPage } edges { node { id } } } }")
            .await;
        let c3 = &conn3.assert_graphql_ok().graphql_data()["usersConn"];
        assert_eq!(c3["pageInfo"]["hasPreviousPage"], json!(true));
        assert_eq!(c3["pageInfo"]["hasNextPage"], json!(false));
        assert_eq!(c3["edges"][0]["node"]["id"], json!(9));
        assert_eq!(c3["edges"][1]["node"]["id"], json!(10));

        // Ambiguous first + last errors
        assert!(
            !app.graphql("{ usersConn(first: 2, last: 2) { edges { cursor } } }")
                .await
                .graphql_errors()
                .is_empty()
        );

        // 6. Custom @paginate(builder: "p6_custom_users") in PAGINATOR and CONNECTION modes
        let custom_pag = app
            .graphql("{ customUsers(first: 2, page: 2) { paginatorInfo { total count currentPage } data { id name } } }")
            .await;
        let cp = &custom_pag.assert_graphql_ok().graphql_data()["customUsers"];
        assert_eq!(cp["paginatorInfo"]["total"], json!(5));
        assert_eq!(cp["paginatorInfo"]["currentPage"], json!(2));
        assert_eq!(cp["data"][0]["id"], json!(103));
        assert_eq!(cp["data"][1]["name"], json!("Custom 104"));

        let custom_conn = app
            .graphql("{ customUsersConn(last: 2) { pageInfo { total count hasPreviousPage } edges { node { id name } } } }")
            .await;
        let cc = &custom_conn.assert_graphql_ok().graphql_data()["customUsersConn"];
        assert_eq!(cc["pageInfo"]["total"], json!(5));
        assert_eq!(cc["pageInfo"]["count"], json!(2));
        assert_eq!(cc["edges"][0]["node"]["id"], json!(104));
        assert_eq!(cc["edges"][1]["node"]["id"], json!(105));
    }

    #[laravel::test(app = sqlite_phase6_app)]
    async fn allow_unlimited_returns_all_items_without_count_or_window_and_enforces_cached_max_count(
        app: Application,
    ) {
        setup_schema_and_seed(&app).await;
        let counter = QueryCounter::attach_app(&app).await;

        // 1. Root PAGINATOR with `first: null` -> 1 SQL query, no COUNT(*), all 10 users on page 1
        counter.reset();
        let pag_resp = app
            .graphql(
                r#"{
                    usersUnlimited(first: null) {
                        paginatorInfo { total count currentPage perPage lastPage firstItem lastItem hasMorePages }
                        data { id name }
                    }
                }"#,
            )
            .await;
        let p = &pag_resp.assert_graphql_ok().graphql_data()["usersUnlimited"];
        assert_eq!(p["data"].as_array().unwrap().len(), 10);
        assert_eq!(
            p["paginatorInfo"],
            json!({
                "total": 10,
                "count": 10,
                "currentPage": 1,
                "perPage": 10,
                "lastPage": 1,
                "firstItem": 1,
                "lastItem": 10,
                "hasMorePages": false
            })
        );
        assert_eq!(counter.count(), 1, "queries: {:?}", counter.queries());
        let sql = counter.queries()[0].to_ascii_uppercase();
        assert!(!sql.contains("COUNT("), "unexpected count query: {sql}");
        assert!(!sql.contains("LIMIT"), "unexpected limit query: {sql}");

        // 2. Omitted `first` on `allowUnlimited` field with `defaultCount: 3` uses default; explicit `first: null` fetches all
        let defaulted = app
            .graphql("{ usersUnlimitedDefaulted { paginatorInfo { count perPage hasMorePages } data { id } } }")
            .await;
        let d = &defaulted.assert_graphql_ok().graphql_data()["usersUnlimitedDefaulted"];
        assert_eq!(d["data"].as_array().unwrap().len(), 3);
        assert_eq!(d["paginatorInfo"]["hasMorePages"], json!(true));

        counter.reset();
        let overridden = app
            .graphql("{ usersUnlimitedDefaulted(first: null) { paginatorInfo { total count hasMorePages } data { id } } }")
            .await;
        let o = &overridden.assert_graphql_ok().graphql_data()["usersUnlimitedDefaulted"];
        assert_eq!(o["data"].as_array().unwrap().len(), 10);
        assert_eq!(o["paginatorInfo"]["total"], json!(10));
        assert_eq!(o["paginatorInfo"]["hasMorePages"], json!(false));
        assert_eq!(counter.count(), 1, "queries: {:?}", counter.queries());

        // 3. SIMPLE & CONNECTION with `first: null` -> 1 SQL query each
        counter.reset();
        let simple_resp = app
            .graphql("{ usersSimpleUnlimited(first: null) { paginatorInfo { count perPage hasMorePages } data { id } } }")
            .await;
        let s = &simple_resp.assert_graphql_ok().graphql_data()["usersSimpleUnlimited"];
        assert_eq!(s["data"].as_array().unwrap().len(), 10);
        assert_eq!(s["paginatorInfo"]["hasMorePages"], json!(false));
        assert_eq!(counter.count(), 1, "queries: {:?}", counter.queries());

        counter.reset();
        let conn_resp = app
            .graphql("{ usersConnUnlimited(first: null) { pageInfo { total count lastPage hasNextPage hasPreviousPage } edges { node { id } } } }")
            .await;
        let c = &conn_resp.assert_graphql_ok().graphql_data()["usersConnUnlimited"];
        assert_eq!(c["edges"].as_array().unwrap().len(), 10);
        assert_eq!(c["pageInfo"]["total"], json!(10));
        assert_eq!(c["pageInfo"]["lastPage"], json!(1));
        assert_eq!(c["pageInfo"]["hasNextPage"], json!(false));
        assert_eq!(c["pageInfo"]["hasPreviousPage"], json!(false));
        assert_eq!(counter.count(), 1, "queries: {:?}", counter.queries());

        // 4. Nested relation `@hasMany(type: PAGINATOR, allowUnlimited: true, maxCount: null)` with `first: null`
        //    -> strictly 2 SQL queries (1 users + 1 batched unwindowed posts query, no COUNT/ROW_NUMBER)
        counter.reset();
        let rel_resp = app
            .graphql(
                r#"{
                    users {
                        id
                        postsUnlimited(first: null) {
                            paginatorInfo { total count perPage lastPage hasMorePages }
                            data { id }
                        }
                    }
                }"#,
            )
            .await;
        let users = rel_resp.assert_graphql_ok().graphql_data()["users"]
            .as_array()
            .unwrap()
            .clone();
        assert_eq!(users.len(), 10);
        assert_eq!(users[0]["postsUnlimited"]["paginatorInfo"]["total"], json!(3));
        assert_eq!(users[0]["postsUnlimited"]["paginatorInfo"]["hasMorePages"], json!(false));
        assert_eq!(users[0]["postsUnlimited"]["data"].as_array().unwrap().len(), 3);
        assert_eq!(counter.count(), 2, "queries: {:?}", counter.queries());
        let rel_sql = counter.queries()[1].to_ascii_uppercase();
        assert!(!rel_sql.contains("ROW_NUMBER"), "unexpected window query: {rel_sql}");
        assert!(!rel_sql.contains("COUNT("), "unexpected count query: {rel_sql}");

        // 5. Runtime rejection when config `max_count` is set after schema build/caching
        let sdl = r#"
            type UserView @model(class: "P6iUser") { id: Int! name: String! }
            type Query { users: [UserView!]! @paginate(model: "P6iUser") }
        "#;
        let reg = app
            .resolve::<meridias_beacon::provider::MeridiasBeaconRegistry>()
            .await;
        let mut build_reg = (*reg).clone();
        build_reg.pagination = PaginationConfig {
            default_count: None,
            max_count: None,
            allow_unlimited: true,
            ..Default::default()
        };
        let source = std::sync::Arc::new(
            meridias_beacon::schema::InMemorySchemaSourceProvider::new("cached.graphql", sdl),
        );
        let mut cached_schema = meridias_beacon::schema::SchemaBuilder::new(source)
            .with_registry(build_reg)
            .build()
            .await
            .expect("build schema allowing unlimited");
        // Simulate config change after schema caching: enforce max_count = 5 at runtime.
        cached_schema.set_pagination(PaginationConfig {
            default_count: None,
            max_count: Some(5),
            allow_unlimited: true,
            ..Default::default()
        });
        let exec_res = meridias_beacon::execution::execute_query(
            &cached_schema,
            "{ users(first: null) { data { id } } }",
            None,
            None,
            false,
        )
        .await;
        assert!(
            !exec_res.errors.is_empty(),
            "expected runtime rejection for first: null when max_count is set after schema caching, got: {exec_res:?}"
        );
        let msg = exec_res.errors[0].message.as_str();
        assert!(
            msg.contains("Maximum count of 5") && msg.contains("unlimited"),
            "unexpected error message: {msg}"
        );
    }
}
