//! Fase 7 integration tests for the Nested Mutations engine (`orm/nested.rs`):
//! - `ResolveNested` (`create`, `update`, `upsert`, `*_many`, `normalize_argument_set`, deep recursive nesting)
//! - `DelegatesPreSaveArguments` (`partition`, `apply_pre_save`)
//! - `NestedBelongsTo` (`create`, `update`, `upsert`, `connect`, `disconnect`, `delete`)
//! - `NestedOneToOne` (`HasOne` & `MorphOne`: `create`, `update`, `upsert`, `delete`)
//! - `NestedOneToMany` (`HasMany` & `MorphMany`: `create`, `update`, `upsert`, `delete`, `connect`, `disconnect`, `sync`)
//! - `NestedManyToMany` (`BelongsToMany`, `MorphToMany`, `MorphedByMany`: `create`, `update`, `upsert`, `delete`,
//!   `connect`, `disconnect`, `sync`, `syncWithoutDetaching`, flat `{ id, ...pivot }` and nested `{ id, pivot: { ... } }` pivot shapes)
//! - `NestedMorphTo` (`connect` via `ModelRegistry` morph map + target validation, `disconnect`)
//! - Transactional rollback proving zero partial rows are committed when any nested step fails.

use laravel::Application;
use laravel::db::{Builder, DatabaseManager, col, table};
use laravel::model::{
    BelongsTo, BelongsToMany, HasMany, HasOne, Model, MorphKey, MorphMany, MorphOne, MorphTo,
    MorphToMany, MorphType, MorphedByMany, join_row, model, morph,
};
use meridias_beacon::error::MeridiasBeaconError;
use meridias_beacon::execution::{
    Argument, ArgumentSet, ArgumentType, GraphQLObject, NamedType, ResolvedValue,
};
use meridias_beacon::orm::{
    DelegatesPreSaveArguments, ModelRegistry, RelationKind, RelationSpec, ResolveNested,
    TransactionalMutations,
};
use meridias_beacon::provider::MeridiasBeaconServiceProvider;
use serde_json::{Map as JsonMap, Value as JsonValue, json};

fn query<M: Model>() -> Builder<M> {
    laravel::model::__query::<M>()
}

/// Test morph enum for comments.
#[morph]
#[allow(clippy::large_enum_variant)]
pub enum P7Commentable {
    /// Post variant.
    P7Post(P7Post),
    /// Video variant.
    P7Video(P7Video),
}

/// Test morph enum for taggables.
#[morph]
#[allow(clippy::large_enum_variant)]
pub enum P7TaggableTarget {
    /// Post variant.
    P7Post(P7Post),
    /// Video variant.
    P7Video(P7Video),
}

/// Test join row for `p7_taggables`.
#[join_row(table = "p7_taggables")]
pub struct P7Taggable {
    /// Polymorphic target key.
    pub taggable: MorphKey<P7TaggableTarget>,
    /// Foreign tag ID.
    pub p7_tag_id: i64,
    /// Optional pivot column.
    pub assigned_by: Option<String>,
}

/// Test user model.
#[meridias_beacon::model]
#[model(table = "p7_users", morph = "p7_user")]
pub struct P7User {
    /// Primary key.
    pub id: i64,
    /// User name.
    pub name: String,
    /// User email.
    pub email: String,

    /// One-to-one profile.
    #[has_one(foreign_key = "user_id", local_key = "id")]
    pub profile: HasOne<Option<P7Profile>>,

    /// One-to-many posts.
    #[has_many(foreign_key = "author_id", local_key = "id")]
    pub posts: HasMany<P7Post>,

    /// Many-to-many roles with pivot columns.
    #[belongs_to_many(
        table = "p7_role_user",
        foreign_join_key = "user_id",
        related_join_key = "role_id"
    )]
    #[meridias_beacon(relation(pivot_columns = ["assigned_at", "is_primary"]))]
    pub roles: BelongsToMany<P7Role>,
}

/// Test profile model.
#[meridias_beacon::model]
#[model(table = "p7_profiles", morph = "p7_profile")]
pub struct P7Profile {
    /// Primary key.
    pub id: i64,
    /// Owner user ID.
    pub user_id: i64,
    /// Profile bio.
    pub bio: String,

    /// Belongs-to user.
    #[belongs_to(foreign_key = "user_id", owner_key = "id")]
    pub user: BelongsTo<P7User>,

    /// Nested badge.
    #[has_one(foreign_key = "profile_id", local_key = "id")]
    pub badge: HasOne<Option<P7Badge>>,
}

/// Test badge model.
#[meridias_beacon::model]
#[model(table = "p7_badges")]
pub struct P7Badge {
    /// Primary key.
    pub id: i64,
    /// Owner profile ID.
    pub profile_id: i64,
    /// Badge label.
    pub label: String,
}

/// Test role model.
#[meridias_beacon::model]
#[model(table = "p7_roles")]
pub struct P7Role {
    /// Primary key.
    pub id: i64,
    /// Role title.
    pub title: String,
}

/// Test post model.
#[meridias_beacon::model]
#[model(table = "p7_posts", morph = "p7_post")]
pub struct P7Post {
    /// Primary key.
    pub id: i64,
    /// Optional author ID.
    pub author_id: Option<i64>,
    /// Post title.
    pub title: String,

    /// Nullable belongs-to author.
    #[belongs_to(foreign_key = "author_id", owner_key = "id")]
    pub author: BelongsTo<Option<P7User>>,

    /// Morph-one featured comment.
    #[morph_one(P7Comment::commentable, local_key = "id")]
    #[meridias_beacon(relation(
        morph_name = "commentable",
        morph_type = "commentable_type",
        morph_id = "commentable_id"
    ))]
    pub featured_comment: MorphOne<Option<P7Comment>>,

    /// Morph-many comments.
    #[morph_many(P7Comment::commentable, local_key = "id")]
    #[meridias_beacon(relation(
        morph_name = "commentable",
        morph_type = "commentable_type",
        morph_id = "commentable_id"
    ))]
    pub comments: MorphMany<P7Comment>,

    /// Morph-to-many tags.
    #[morph_to_many(P7Taggable::taggable, related_join_key = "p7_tag_id")]
    #[meridias_beacon(relation(
        pivot_table = "p7_taggables",
        morph_name = "taggable",
        morph_type = "taggable_type",
        foreign_pivot_key = "taggable_id",
        related_pivot_key = "p7_tag_id",
        pivot_columns = ["assigned_by"]
    ))]
    pub tags: MorphToMany<P7Tag, P7Taggable>,
}

/// Test video model.
#[meridias_beacon::model]
#[model(table = "p7_videos", morph = "p7_video")]
pub struct P7Video {
    /// Primary key.
    pub id: i64,
    /// Video title.
    pub title: String,
}

/// Test comment model.
#[meridias_beacon::model]
#[model(table = "p7_comments", morph = "p7_comment")]
pub struct P7Comment {
    /// Primary key.
    pub id: i64,
    /// Optional direct post ID.
    pub post_id: Option<i64>,
    /// Polymorphic parent type.
    pub commentable_type: Option<MorphType<P7Commentable>>,
    /// Polymorphic parent ID.
    pub commentable_id: Option<i64>,
    /// Comment body.
    pub body: String,

    /// Polymorphic parent relation.
    #[morph_to]
    #[meridias_beacon(relation(
        morph_name = "commentable",
        morph_type = "commentable_type",
        morph_id = "commentable_id"
    ))]
    pub commentable: MorphTo<Option<P7Commentable>>,
}

/// Test tag model.
#[meridias_beacon::model]
#[model(table = "p7_tags", morph = "p7_tag")]
pub struct P7Tag {
    /// Primary key.
    pub id: i64,
    /// Tag name.
    pub name: String,

    /// Morphed-by-many posts.
    #[morphed_by_many(P7Taggable::taggable, foreign_join_key = "p7_tag_id")]
    #[meridias_beacon(relation(
        pivot_table = "p7_taggables",
        morph_name = "taggable",
        morph_type = "taggable_type",
        foreign_pivot_key = "p7_tag_id",
        related_pivot_key = "taggable_id",
        pivot_columns = ["assigned_by"]
    ))]
    pub posts: MorphedByMany<P7Post, P7Taggable>,
}

#[derive(Debug, Clone, laravel::db::FromRow)]
struct RoleUserRow {
    user_id: i64,
    role_id: i64,
    assigned_at: Option<String>,
    is_primary: Option<bool>,
}

#[derive(Debug, Clone, laravel::db::FromRow)]
struct TaggableRow {
    taggable_type: String,
    taggable_id: i64,
    p7_tag_id: i64,
    assigned_by: Option<String>,
}

fn sqlite_nested_app() -> Application {
    Application::configure()
        .for_testing(env!("CARGO_MANIFEST_DIR"))
        .with_envs([
            ("DB_CONNECTION", "sqlite"),
            ("DATABASE_URL", "sqlite::memory:"),
        ])
        .with_providers(|providers| {
            providers.add(
                MeridiasBeaconServiceProvider::new()
                    .schema_sdl("type Query { ping: String! }")
                    .register_model::<P7User>()
                    .register_model::<P7Profile>()
                    .register_model::<P7Badge>()
                    .register_model::<P7Role>()
                    .register_model::<P7Post>()
                    .register_model::<P7Video>()
                    .register_model::<P7Comment>()
                    .register_model::<P7Tag>()
                    .register_relation::<P7Post>(
                        RelationSpec::new("direct_comments", RelationKind::HasMany, "P7Comment")
                            .with_foreign_key("post_id")
                            .with_local_key("id"),
                    ),
            );
        })
        .create()
}

fn test_registry() -> ModelRegistry {
    let mut reg = ModelRegistry::new();
    reg.register::<P7User>();
    reg.register::<P7Profile>();
    reg.register::<P7Badge>();
    reg.register::<P7Role>();
    reg.register::<P7Post>();
    reg.register::<P7Video>();
    reg.register::<P7Comment>();
    reg.register::<P7Tag>();
    if let Some(post) = reg.get("P7Post").cloned() {
        let mut extra = std::collections::BTreeMap::new();
        extra.insert(
            "direct_comments".to_owned(),
            RelationSpec::new("direct_comments", RelationKind::HasMany, "P7Comment")
                .with_foreign_key("post_id")
                .with_local_key("id"),
        );
        reg.register_adapter(post.with_relations(extra));
    }
    reg
}

async fn setup_tables(app: &Application) {
    let db = app.resolve::<DatabaseManager>().await;
    let conn = db.default_connection().expect("sqlite connection");

    conn.schema()
        .create("p7_users", |t| {
            t.id();
            t.string("name");
            t.string("email");
        })
        .await
        .unwrap();
    conn.schema()
        .create("p7_profiles", |t| {
            t.id();
            t.integer("user_id");
            t.string("bio");
        })
        .await
        .unwrap();
    conn.schema()
        .create("p7_badges", |t| {
            t.id();
            t.integer("profile_id");
            t.string("label");
        })
        .await
        .unwrap();
    conn.schema()
        .create("p7_roles", |t| {
            t.id();
            t.string("title");
        })
        .await
        .unwrap();
    conn.schema()
        .create("p7_role_user", |t| {
            t.id();
            t.integer("user_id");
            t.integer("role_id");
            t.string("assigned_at").nullable();
            t.boolean("is_primary").nullable();
        })
        .await
        .unwrap();
    conn.schema()
        .create("p7_posts", |t| {
            t.id();
            t.integer("author_id").nullable();
            t.string("title");
        })
        .await
        .unwrap();
    conn.schema()
        .create("p7_videos", |t| {
            t.id();
            t.string("title");
        })
        .await
        .unwrap();
    conn.schema()
        .create("p7_comments", |t| {
            t.id();
            t.integer("post_id").nullable();
            t.string("commentable_type").nullable();
            t.integer("commentable_id").nullable();
            t.string("body");
        })
        .await
        .unwrap();
    conn.schema()
        .create("p7_tags", |t| {
            t.id();
            t.string("name");
        })
        .await
        .unwrap();
    conn.schema()
        .create("p7_taggables", |t| {
            t.id();
            t.string("taggable_type");
            t.integer("taggable_id");
            t.integer("p7_tag_id");
            t.string("assigned_by").nullable();
        })
        .await
        .unwrap();
}

fn json_map(val: JsonValue) -> JsonMap<String, JsonValue> {
    match val {
        JsonValue::Object(m) => m,
        other => panic!("expected JSON object, got {other}"),
    }
}

fn field_i64(obj: &dyn GraphQLObject, name: &str) -> i64 {
    match obj.resolve_field(name).unwrap().unwrap() {
        ResolvedValue::Scalar(v) => v.as_i64().unwrap(),
        other => panic!("expected i64 for `{name}`, got {other:?}"),
    }
}

#[test]
fn delegates_pre_save_partitions_pre_scalar_and_post_save_inputs() {
    let models = test_registry();
    let post = models.get("P7Post").unwrap();

    let input = json_map(json!({
        "title": "Hello",
        "author": { "connect": 1 },
        "featured_comment": { "create": { "body": "Featured" } },
        "comments": { "create": [{ "body": "First" }] },
        "tags": { "connect": [1, 2] },
        "ignored_null_rel": null
    }));

    let partitioned = DelegatesPreSaveArguments::partition(post.as_ref(), &input).unwrap();
    assert_eq!(partitioned.scalar_values.get("title"), Some(&json!("Hello")));
    assert_eq!(partitioned.pre_save.len(), 1);
    assert_eq!(partitioned.pre_save[0].spec.name, "author");
    assert_eq!(partitioned.post_save.len(), 3);
    let post_names: Vec<&str> = partitioned
        .post_save
        .iter()
        .map(|p| p.spec.name.as_str())
        .collect();
    assert!(post_names.contains(&"featured_comment"));
    assert!(post_names.contains(&"comments"));
    assert!(post_names.contains(&"tags"));
}

#[test]
fn normalize_argument_set_handles_nested_directives_with_relation_override() {
    let mut args = ArgumentSet::new();
    args.insert(Argument::simple(
        "name",
        json!("Alice"),
        ArgumentType::Named(NamedType {
            name: "String".to_owned(),
            non_null: true,
        }),
    ));

    let dir: apollo_compiler::Node<apollo_compiler::ast::Directive> =
        apollo_compiler::ast::Directive {
            name: apollo_compiler::Name::new("create").unwrap(),
            arguments: vec![apollo_compiler::Node::new(apollo_compiler::ast::Argument {
                name: apollo_compiler::Name::new("relation").unwrap(),
                value: apollo_compiler::Node::new(apollo_compiler::ast::Value::String(
                    "profile".into(),
                )),
            })],
        }
        .into();

    let mut nested_profile = ArgumentSet::new();
    nested_profile.insert(Argument::simple(
        "bio",
        json!("Rustacean"),
        ArgumentType::Named(NamedType {
            name: "String".to_owned(),
            non_null: true,
        }),
    ));
    let mut profile_arg = Argument::simple(
        "userProfile",
        json!({ "bio": "Rustacean" }),
        ArgumentType::Named(NamedType {
            name: "CreateProfileInput".to_owned(),
            non_null: false,
        }),
    );
    profile_arg.directives.push(dir);
    profile_arg.nested = Some(Box::new(nested_profile));
    args.insert(profile_arg);

    let normalized = ResolveNested::normalize_argument_set(&args);
    assert_eq!(normalized.get("name"), Some(&json!("Alice")));
    assert_eq!(
        normalized.get("profile"),
        Some(&json!({ "create": { "bio": "Rustacean" } }))
    );
    assert!(!normalized.contains_key("userProfile"));
}

#[laravel::test(app = sqlite_nested_app)]
async fn nested_belongs_to_and_morph_to_all_operations(app: Application) {
    setup_tables(&app).await;

    let models = test_registry();
    let post_model = models.get("P7Post").unwrap().as_ref();
    let comment_model = models.get("P7Comment").unwrap().as_ref();
    let user_model = models.get("P7User").unwrap().as_ref();
    let tx = TransactionalMutations::new(true);

    // 1. BelongsTo::create
    let created_post = ResolveNested::create(
        &models,
        post_model,
        &json_map(json!({
            "title": "Post 1",
            "author": {
                "create": { "name": "Alice", "email": "alice@example.com" }
            }
        })),
        &tx,
    )
    .await
    .unwrap();
    let post_id = field_i64(created_post.as_ref(), "id");
    let author_id = field_i64(created_post.as_ref(), "author_id");
    let alice = query::<P7User>().find(author_id).await.unwrap().unwrap();
    assert_eq!(alice.name, "Alice");

    // 2. BelongsTo::update (with omitted target PK falling back to parent's existing FK)
    ResolveNested::update(
        &models,
        post_model,
        &json_map(json!({
            "id": post_id,
            "author": {
                "update": { "name": "Alice Updated" }
            }
        })),
        &tx,
    )
    .await
    .unwrap();
    let alice_reloaded = query::<P7User>().find(author_id).await.unwrap().unwrap();
    assert_eq!(alice_reloaded.name, "Alice Updated");

    // 3. BelongsTo::upsert (create new user via upsert and bind)
    let upserted_post = ResolveNested::upsert(
        &models,
        post_model,
        &json_map(json!({
            "id": post_id,
            "title": "Post 1 Upserted",
            "author": {
                "upsert": { "name": "Bob", "email": "bob@example.com" }
            }
        })),
        None,
        &tx,
    )
    .await
    .unwrap();
    let bob_id = field_i64(upserted_post.as_ref(), "author_id");
    assert_ne!(bob_id, author_id);
    let bob = query::<P7User>().find(bob_id).await.unwrap().unwrap();
    assert_eq!(bob.name, "Bob");

    // 4. BelongsTo::connect (existing user + missing user failure)
    let connected_post = ResolveNested::update(
        &models,
        post_model,
        &json_map(json!({
            "id": post_id,
            "author": { "connect": author_id }
        })),
        &tx,
    )
    .await
    .unwrap();
    assert_eq!(field_i64(connected_post.as_ref(), "author_id"), author_id);

    let err = ResolveNested::update(
        &models,
        post_model,
        &json_map(json!({
            "id": post_id,
            "author": { "connect": 9999 }
        })),
        &tx,
    )
    .await
    .unwrap_err();
    assert!(matches!(err, MeridiasBeaconError::ClientSafeModelNotFound { .. }));

    // 5. BelongsTo::disconnect
    ResolveNested::update(
        &models,
        post_model,
        &json_map(json!({
            "id": post_id,
            "author": { "disconnect": true }
        })),
        &tx,
    )
    .await
    .unwrap();
    let p_after_disconnect = query::<P7Post>().find(post_id).await.unwrap().unwrap();
    assert_eq!(p_after_disconnect.author_id, None);
    // Reconnect Bob then BelongsTo::delete
    ResolveNested::update(
        &models,
        post_model,
        &json_map(json!({
            "id": post_id,
            "author": { "connect": bob_id }
        })),
        &tx,
    )
    .await
    .unwrap();
    ResolveNested::update(
        &models,
        post_model,
        &json_map(json!({
            "id": post_id,
            "author": { "delete": true }
        })),
        &tx,
    )
    .await
    .unwrap();
    let p_after_delete = query::<P7Post>().find(post_id).await.unwrap().unwrap();
    assert_eq!(p_after_delete.author_id, None);
    assert!(query::<P7User>().find(bob_id).await.unwrap().is_none());
    // Alice still exists
    assert!(user_model.find_by_pk_with_trashed(&json!(author_id), meridias_beacon::TrashedMode::Without).await.unwrap().is_some());

    // 6. MorphTo::connect & MorphTo::disconnect (also testing morph alias + missing target error)
    let video = ResolveNested::create(
        &models,
        models.get("P7Video").unwrap().as_ref(),
        &json_map(json!({ "title": "Rust Conf" })),
        &tx,
    )
    .await
    .unwrap();
    let video_id = field_i64(video.as_ref(), "id");

    let comment = ResolveNested::create(
        &models,
        comment_model,
        &json_map(json!({
            "body": "Nice talk!",
            "commentable": {
                "connect": { "type": "P7Video", "id": video_id }
            }
        })),
        &tx,
    )
    .await
    .unwrap();
    let comment_id = field_i64(comment.as_ref(), "id");
    let c_loaded = query::<P7Comment>().find(comment_id).await.unwrap().unwrap();
    assert_eq!(c_loaded.commentable_type, Some(MorphType::of::<P7Video>()));
    assert_eq!(c_loaded.commentable_id, Some(video_id));

    // Reconnect to P7Post via its morph name "p7_post"
    ResolveNested::update(
        &models,
        comment_model,
        &json_map(json!({
            "id": comment_id,
            "commentable": {
                "connect": { "type": "p7_post", "id": post_id }
            }
        })),
        &tx,
    )
    .await
    .unwrap();
    let c_reloaded = query::<P7Comment>().find(comment_id).await.unwrap().unwrap();
    assert_eq!(c_reloaded.commentable_type, Some(MorphType::of::<P7Post>()));
    assert_eq!(c_reloaded.commentable_id, Some(post_id));

    // Missing MorphTo target returns ClientSafeModelNotFound
    let morph_err = ResolveNested::update(
        &models,
        comment_model,
        &json_map(json!({
            "id": comment_id,
            "commentable": {
                "connect": { "type": "P7Post", "id": 99999 }
            }
        })),
        &tx,
    )
    .await
    .unwrap_err();
    assert!(matches!(
        morph_err,
        MeridiasBeaconError::ClientSafeModelNotFound { .. }
    ));

    // MorphTo::disconnect sets both columns to NULL
    ResolveNested::update(
        &models,
        comment_model,
        &json_map(json!({
            "id": comment_id,
            "commentable": { "disconnect": true }
        })),
        &tx,
    )
    .await
    .unwrap();
    let c_disconnected = query::<P7Comment>().find(comment_id).await.unwrap().unwrap();
    assert_eq!(c_disconnected.commentable_type, None);
    assert_eq!(c_disconnected.commentable_id, None);
}

#[laravel::test(app = sqlite_nested_app)]
async fn nested_one_to_one_has_one_and_morph_one_with_deep_recursion(app: Application) {
    setup_tables(&app).await;

    let models = test_registry();
    let user_model = models.get("P7User").unwrap().as_ref();
    let post_model = models.get("P7Post").unwrap().as_ref();
    let tx = TransactionalMutations::new(true);

    // HasOne recursive create: User -> Profile -> Badge (3 levels)
    let created_user = ResolveNested::create(
        &models,
        user_model,
        &json_map(json!({
            "name": "Carol",
            "email": "carol@example.com",
            "profile": {
                "create": {
                    "bio": "Initial bio",
                    "badge": {
                        "create": { "label": "Founder" }
                    }
                }
            }
        })),
        &tx,
    )
    .await
    .unwrap();
    let user_id = field_i64(created_user.as_ref(), "id");
    let profiles: Vec<P7Profile> = query::<P7Profile>()
        .filter(col("user_id").eq(user_id))
        .get()
        .await
        .unwrap();
    assert_eq!(profiles.len(), 1);
    assert_eq!(profiles[0].bio, "Initial bio");
    let badges: Vec<P7Badge> = query::<P7Badge>()
        .filter(col("profile_id").eq(profiles[0].id))
        .get()
        .await
        .unwrap();
    assert_eq!(badges.len(), 1);
    assert_eq!(badges[0].label, "Founder");

    // HasOne::update (without explicit profile.id, plus nested badge update)
    ResolveNested::update(
        &models,
        user_model,
        &json_map(json!({
            "id": user_id,
            "profile": {
                "update": {
                    "bio": "Updated bio",
                    "badge": {
                        "update": { "label": "Core Maintainer" }
                    }
                }
            }
        })),
        &tx,
    )
    .await
    .unwrap();
    let prof_after_update = query::<P7Profile>()
        .find(profiles[0].id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(prof_after_update.bio, "Updated bio");
    let badge_after_update = query::<P7Badge>()
        .find(badges[0].id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(badge_after_update.label, "Core Maintainer");

    // HasOne::upsert (updates existing profile when id omitted)
    ResolveNested::update(
        &models,
        user_model,
        &json_map(json!({
            "id": user_id,
            "profile": {
                "upsert": { "bio": "Upserted bio" }
            }
        })),
        &tx,
    )
    .await
    .unwrap();
    let prof_after_upsert = query::<P7Profile>()
        .find(profiles[0].id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(prof_after_upsert.bio, "Upserted bio");

    // HasOne::delete
    ResolveNested::update(
        &models,
        user_model,
        &json_map(json!({
            "id": user_id,
            "profile": { "delete": true }
        })),
        &tx,
    )
    .await
    .unwrap();
    assert!(query::<P7Profile>().find(profiles[0].id).await.unwrap().is_none());

    // HasOne::upsert when no profile exists -> inserts a new one
    ResolveNested::update(
        &models,
        user_model,
        &json_map(json!({
            "id": user_id,
            "profile": {
                "upsert": { "bio": "Reborn bio" }
            }
        })),
        &tx,
    )
    .await
    .unwrap();
    let reborn_profiles: Vec<P7Profile> = query::<P7Profile>()
        .filter(col("user_id").eq(user_id))
        .get()
        .await
        .unwrap();
    assert_eq!(reborn_profiles.len(), 1);
    assert_eq!(reborn_profiles[0].bio, "Reborn bio");

    // MorphOne: create, update, upsert, delete on Post.featured_comment
    let post = ResolveNested::create(
        &models,
        post_model,
        &json_map(json!({
            "title": "MorphOne Post",
            "author_id": user_id,
            "featured_comment": {
                "create": { "body": "Pinned!" }
            }
        })),
        &tx,
    )
    .await
    .unwrap();
    let post_id = field_i64(post.as_ref(), "id");
    let comments: Vec<P7Comment> = query::<P7Comment>()
        .filter(col("commentable_type").eq("p7_post"))
        .filter(col("commentable_id").eq(post_id))
        .get()
        .await
        .unwrap();
    assert_eq!(comments.len(), 1);
    assert_eq!(comments[0].body, "Pinned!");

    ResolveNested::update(
        &models,
        post_model,
        &json_map(json!({
            "id": post_id,
            "featured_comment": {
                "update": { "body": "Pinned v2" }
            }
        })),
        &tx,
    )
    .await
    .unwrap();
    let c_upd = query::<P7Comment>().find(comments[0].id).await.unwrap().unwrap();
    assert_eq!(c_upd.body, "Pinned v2");

    ResolveNested::update(
        &models,
        post_model,
        &json_map(json!({
            "id": post_id,
            "featured_comment": {
                "upsert": { "id": comments[0].id, "body": "Pinned v3" }
            }
        })),
        &tx,
    )
    .await
    .unwrap();
    let c_ups = query::<P7Comment>().find(comments[0].id).await.unwrap().unwrap();
    assert_eq!(c_ups.body, "Pinned v3");

    ResolveNested::update(
        &models,
        post_model,
        &json_map(json!({
            "id": post_id,
            "featured_comment": { "delete": comments[0].id }
        })),
        &tx,
    )
    .await
    .unwrap();
    assert!(query::<P7Comment>().find(comments[0].id).await.unwrap().is_none());
}

#[laravel::test(app = sqlite_nested_app)]
async fn nested_one_to_many_has_many_and_morph_many_all_operations(app: Application) {
    setup_tables(&app).await;

    let models = test_registry();
    let user_model = models.get("P7User").unwrap().as_ref();
    let post_model = models.get("P7Post").unwrap().as_ref();
    let comment_model = models.get("P7Comment").unwrap().as_ref();
    let tx = TransactionalMutations::new(true);

    // Pre-existing orphan post & comment for connect / sync
    let orphan_post = ResolveNested::create(
        &models,
        post_model,
        &json_map(json!({ "title": "Orphan Post" })),
        &tx,
    )
    .await
    .unwrap();
    let orphan_post_id = field_i64(orphan_post.as_ref(), "id");

    // HasMany: create
    let user = ResolveNested::create(
        &models,
        user_model,
        &json_map(json!({
            "name": "Dave",
            "email": "dave@example.com",
            "posts": {
                "create": [
                    { "title": "Post A" },
                    { "title": "Post B" }
                ]
            }
        })),
        &tx,
    )
    .await
    .unwrap();
    let user_id = field_i64(user.as_ref(), "id");
    let dave_posts: Vec<P7Post> = query::<P7Post>()
        .filter(col("author_id").eq(user_id))
        .get()
        .await
        .unwrap();
    assert_eq!(dave_posts.len(), 2);
    let post_a_id = dave_posts[0].id;
    let post_b_id = dave_posts[1].id;

    // HasMany: update, upsert, connect, disconnect
    ResolveNested::update(
        &models,
        user_model,
        &json_map(json!({
            "id": user_id,
            "posts": {
                "update": [{ "id": post_a_id, "title": "Post A Updated" }],
                "upsert": [
                    { "id": post_b_id, "title": "Post B Upserted" },
                    { "title": "Post C Upserted" }
                ],
                "connect": [orphan_post_id],
                "disconnect": [post_a_id]
            }
        })),
        &tx,
    )
    .await
    .unwrap();

    let post_a = query::<P7Post>().find(post_a_id).await.unwrap().unwrap();
    assert_eq!(post_a.title, "Post A Updated");
    assert_eq!(post_a.author_id, None); // disconnected

    let post_b = query::<P7Post>().find(post_b_id).await.unwrap().unwrap();
    assert_eq!(post_b.title, "Post B Upserted");

    let connected_orphan = query::<P7Post>().find(orphan_post_id).await.unwrap().unwrap();
    assert_eq!(connected_orphan.author_id, Some(user_id));

    // HasMany: sync (keeps only [post_a_id, orphan_post_id], disconnects Post B & Post C)
    ResolveNested::update(
        &models,
        user_model,
        &json_map(json!({
            "id": user_id,
            "posts": {
                "sync": [post_a_id, orphan_post_id]
            }
        })),
        &tx,
    )
    .await
    .unwrap();
    let synced_posts: Vec<P7Post> = query::<P7Post>()
        .filter(col("author_id").eq(user_id))
        .get()
        .await
        .unwrap();
    assert_eq!(synced_posts.len(), 2);
    let post_b_after_sync = query::<P7Post>().find(post_b_id).await.unwrap().unwrap();
    assert_eq!(post_b_after_sync.author_id, None);

    // HasMany: delete
    ResolveNested::update(
        &models,
        user_model,
        &json_map(json!({
            "id": user_id,
            "posts": { "delete": [post_a_id] }
        })),
        &tx,
    )
    .await
    .unwrap();
    assert!(query::<P7Post>().find(post_a_id).await.unwrap().is_none());

    // MorphMany: create, update, upsert, connect, disconnect, sync, delete on P7Post.comments
    let extra_comment = ResolveNested::create(
        &models,
        comment_model,
        &json_map(json!({ "body": "Loose comment" })),
        &tx,
    )
    .await
    .unwrap();
    let extra_comment_id = field_i64(extra_comment.as_ref(), "id");

    ResolveNested::update(
        &models,
        post_model,
        &json_map(json!({
            "id": orphan_post_id,
            "comments": {
                "create": [{ "body": "C1" }, { "body": "C2" }],
                "connect": [extra_comment_id]
            }
        })),
        &tx,
    )
    .await
    .unwrap();
    let post_comments: Vec<P7Comment> = query::<P7Comment>()
        .filter(col("commentable_type").eq("p7_post"))
        .filter(col("commentable_id").eq(orphan_post_id))
        .get()
        .await
        .unwrap();
    assert_eq!(post_comments.len(), 3);
    let c1_id = post_comments[0].id;
    let c2_id = post_comments[1].id;

    // MorphMany sync -> keeps only [c1_id, extra_comment_id], disconnects c2_id
    ResolveNested::update(
        &models,
        post_model,
        &json_map(json!({
            "id": orphan_post_id,
            "comments": {
                "update": [{ "id": c1_id, "body": "C1 Edited" }],
                "sync": [c1_id, extra_comment_id]
            }
        })),
        &tx,
    )
    .await
    .unwrap();
    let c2_reloaded = query::<P7Comment>().find(c2_id).await.unwrap().unwrap();
    assert_eq!(c2_reloaded.commentable_type, None);
    assert_eq!(c2_reloaded.commentable_id, None);
    let c1_reloaded = query::<P7Comment>().find(c1_id).await.unwrap().unwrap();
    assert_eq!(c1_reloaded.body, "C1 Edited");

    // MorphMany delete
    ResolveNested::update(
        &models,
        post_model,
        &json_map(json!({
            "id": orphan_post_id,
            "comments": { "delete": [c1_id] }
        })),
        &tx,
    )
    .await
    .unwrap();
    assert!(query::<P7Comment>().find(c1_id).await.unwrap().is_none());
}

#[laravel::test(app = sqlite_nested_app)]
async fn nested_many_to_many_belongs_to_many_morph_to_many_and_morphed_by_many_with_pivots(
    app: Application,
) {
    setup_tables(&app).await;

    let models = test_registry();
    let user_model = models.get("P7User").unwrap().as_ref();
    let role_model = models.get("P7Role").unwrap().as_ref();
    let post_model = models.get("P7Post").unwrap().as_ref();
    let tag_model = models.get("P7Tag").unwrap().as_ref();
    let tx = TransactionalMutations::new(true);

    let r1 = ResolveNested::create(&models, role_model, &json_map(json!({ "title": "Admin" })), &tx)
        .await
        .unwrap();
    let r2 = ResolveNested::create(&models, role_model, &json_map(json!({ "title": "Editor" })), &tx)
        .await
        .unwrap();
    let r3 = ResolveNested::create(&models, role_model, &json_map(json!({ "title": "Viewer" })), &tx)
        .await
        .unwrap();
    let r1_id = field_i64(r1.as_ref(), "id");
    let r2_id = field_i64(r2.as_ref(), "id");
    let r3_id = field_i64(r3.as_ref(), "id");

    // 1. BelongsToMany::connect supporting BOTH `{ id, ...pivot }` and `{ id, pivot: { ... } }`
    //    plus BelongsToMany::create with pivot columns
    let user = ResolveNested::create(
        &models,
        user_model,
        &json_map(json!({
            "name": "Eve",
            "email": "eve@example.com",
            "roles": {
                "connect": [
                    { "id": r1_id, "assigned_at": "2026-01-01", "is_primary": true },
                    { "id": r2_id, "pivot": { "assigned_at": "2026-01-02", "is_primary": false } }
                ],
                "create": [
                    { "title": "Owner", "pivot": { "assigned_at": "2026-01-03", "is_primary": true } }
                ]
            }
        })),
        &tx,
    )
    .await
    .unwrap();
    let user_id = field_i64(user.as_ref(), "id");

    let pivot_rows: Vec<RoleUserRow> = table("p7_role_user")
        .filter(col("user_id").eq(user_id))
        .order_by(col("role_id").asc())
        .get()
        .await
        .unwrap();
    assert_eq!(pivot_rows.len(), 3);
    assert_eq!(pivot_rows[0].user_id, user_id);
    assert_eq!(pivot_rows[0].role_id, r1_id);
    assert_eq!(pivot_rows[0].assigned_at.as_deref(), Some("2026-01-01"));
    assert_eq!(pivot_rows[0].is_primary, Some(true));
    assert_eq!(pivot_rows[1].role_id, r2_id);
    assert_eq!(pivot_rows[1].assigned_at.as_deref(), Some("2026-01-02"));
    assert_eq!(pivot_rows[1].is_primary, Some(false));
    let owner_role_id = pivot_rows[2].role_id;

    // 2. BelongsToMany::syncWithoutDetaching (keeps r1 & owner, updates r2 pivot, attaches r3)
    ResolveNested::update(
        &models,
        user_model,
        &json_map(json!({
            "id": user_id,
            "roles": {
                "syncWithoutDetaching": [
                    { "id": r2_id, "assigned_at": "2026-02-02", "is_primary": true },
                    { "id": r3_id, "pivot": { "assigned_at": "2026-02-03", "is_primary": false } }
                ]
            }
        })),
        &tx,
    )
    .await
    .unwrap();
    let after_swd: Vec<RoleUserRow> = table("p7_role_user")
        .filter(col("user_id").eq(user_id))
        .order_by(col("role_id").asc())
        .get()
        .await
        .unwrap();
    assert_eq!(after_swd.len(), 4);
    assert_eq!(after_swd[1].assigned_at.as_deref(), Some("2026-02-02"));
    assert_eq!(after_swd[1].is_primary, Some(true));
    assert_eq!(after_swd[2].role_id, r3_id);
    assert_eq!(after_swd[3].role_id, owner_role_id);

    // 3. BelongsToMany::update & upsert & disconnect & delete
    ResolveNested::update(
        &models,
        user_model,
        &json_map(json!({
            "id": user_id,
            "roles": {
                "update": [{ "id": r1_id, "title": "Super Admin", "pivot": { "assigned_at": "2026-03-01" } }],
                "upsert": [{ "id": r2_id, "title": "Chief Editor", "assigned_at": "2026-03-02" }],
                "disconnect": [r3_id],
                "delete": [owner_role_id]
            }
        })),
        &tx,
    )
    .await
    .unwrap();
    let r1_upd = query::<P7Role>().find(r1_id).await.unwrap().unwrap();
    assert_eq!(r1_upd.title, "Super Admin");
    let r2_ups = query::<P7Role>().find(r2_id).await.unwrap().unwrap();
    assert_eq!(r2_ups.title, "Chief Editor");
    // r3 was disconnected (still exists in p7_roles)
    assert!(query::<P7Role>().find(r3_id).await.unwrap().is_some());
    // owner_role was deleted from both pivot and p7_roles
    assert!(query::<P7Role>().find(owner_role_id).await.unwrap().is_none());

    // 4. BelongsToMany::sync (detaches omitted r2, keeps r1, attaches r3)
    ResolveNested::update(
        &models,
        user_model,
        &json_map(json!({
            "id": user_id,
            "roles": {
                "sync": [
                    { "id": r1_id, "assigned_at": "2026-04-01" },
                    { "id": r3_id, "pivot": { "assigned_at": "2026-04-02" } }
                ]
            }
        })),
        &tx,
    )
    .await
    .unwrap();
    let after_sync: Vec<RoleUserRow> = table("p7_role_user")
        .filter(col("user_id").eq(user_id))
        .order_by(col("role_id").asc())
        .get()
        .await
        .unwrap();
    assert_eq!(after_sync.len(), 2);
    assert_eq!(after_sync[0].role_id, r1_id);
    assert_eq!(after_sync[0].assigned_at.as_deref(), Some("2026-04-01"));
    assert_eq!(after_sync[1].role_id, r3_id);
    assert_eq!(after_sync[1].assigned_at.as_deref(), Some("2026-04-02"));

    // 5. MorphToMany (Post -> tags) & MorphedByMany (Tag -> posts)
    let tag1 = ResolveNested::create(&models, tag_model, &json_map(json!({ "name": "rust" })), &tx)
        .await
        .unwrap();
    let tag2 = ResolveNested::create(&models, tag_model, &json_map(json!({ "name": "graphql" })), &tx)
        .await
        .unwrap();
    let tag1_id = field_i64(tag1.as_ref(), "id");
    let tag2_id = field_i64(tag2.as_ref(), "id");

    let post = ResolveNested::create(
        &models,
        post_model,
        &json_map(json!({
            "title": "Tagged Post",
            "tags": {
                "connect": [
                    { "id": tag1_id, "assigned_by": "eve" },
                    { "id": tag2_id, "pivot": { "assigned_by": "bot" } }
                ]
            }
        })),
        &tx,
    )
    .await
    .unwrap();
    let post_id = field_i64(post.as_ref(), "id");

    let taggables: Vec<TaggableRow> = table("p7_taggables")
        .filter(col("taggable_type").eq("p7_post"))
        .filter(col("taggable_id").eq(post_id))
        .order_by(col("p7_tag_id").asc())
        .get()
        .await
        .unwrap();
    assert_eq!(taggables.len(), 2);
    assert_eq!(taggables[0].taggable_type, "p7_post");
    assert_eq!(taggables[0].taggable_id, post_id);
    assert_eq!(taggables[0].p7_tag_id, tag1_id);
    assert_eq!(taggables[0].assigned_by.as_deref(), Some("eve"));
    assert_eq!(taggables[1].assigned_by.as_deref(), Some("bot"));

    // MorphedByMany: Tag2 syncWithoutDetaching a newly created post with pivot column
    ResolveNested::update(
        &models,
        tag_model,
        &json_map(json!({
            "id": tag2_id,
            "posts": {
                "create": [{ "title": "Second Tagged Post", "assigned_by": "morphed_by" }]
            }
        })),
        &tx,
    )
    .await
    .unwrap();
    let tag2_links: Vec<TaggableRow> = table("p7_taggables")
        .filter(col("taggable_type").eq("p7_post"))
        .filter(col("p7_tag_id").eq(tag2_id))
        .get()
        .await
        .unwrap();
    assert_eq!(tag2_links.len(), 2);
    assert!(tag2_links.iter().any(|r| r.assigned_by.as_deref() == Some("morphed_by")));
}

#[laravel::test(app = sqlite_nested_app)]
async fn nested_mutation_rolls_back_all_changes_on_deep_failure(app: Application) {
    setup_tables(&app).await;

    let models = test_registry();
    let post_model = models.get("P7Post").unwrap().as_ref();
    let tx = TransactionalMutations::new(true);

    // Pre-save `author.create` inserts a User, `Post` is inserted, `comments.create` inserts a
    // Comment, and then `tags.connect` fails because tag ID 99999 does not exist.
    // The entire transaction MUST roll back so zero rows remain in any table!
    let res = ResolveNested::create(
        &models,
        post_model,
        &json_map(json!({
            "title": "Doomed Post",
            "author": {
                "create": { "name": "Ghost", "email": "ghost@example.com" }
            },
            "comments": {
                "create": [{ "body": "Ghost comment" }]
            },
            "tags": {
                "connect": [99999]
            }
        })),
        &tx,
    )
    .await;

    let err = res.expect_err("connecting missing tag must fail and roll back");
    assert!(matches!(err, MeridiasBeaconError::ClientSafeModelNotFound { .. }));

    assert_eq!(query::<P7User>().count().await.unwrap(), 0);
    assert_eq!(query::<P7Post>().count().await.unwrap(), 0);
    assert_eq!(query::<P7Comment>().count().await.unwrap(), 0);
    assert_eq!(table("p7_taggables").count().await.unwrap(), 0);
}

#[laravel::test(app = sqlite_nested_app)]
async fn resolve_nested_from_args_and_many_operations(app: Application) {
    setup_tables(&app).await;

    let models = test_registry();
    let user_model = models.get("P7User").unwrap().as_ref();
    let tx = TransactionalMutations::new(true);

    // 1. create_from_args with @create directive on input field
    let mut args = ArgumentSet::new();
    args.insert(Argument::simple(
        "name",
        json!("Frank"),
        ArgumentType::Named(NamedType {
            name: "String".to_owned(),
            non_null: true,
        }),
    ));
    args.insert(Argument::simple(
        "email",
        json!("frank@example.com"),
        ArgumentType::Named(NamedType {
            name: "String".to_owned(),
            non_null: true,
        }),
    ));
    let mut profile_arg = Argument::simple(
        "profile",
        json!({ "bio": "Args bio" }),
        ArgumentType::Named(NamedType {
            name: "CreateProfileInput".to_owned(),
            non_null: false,
        }),
    );
    profile_arg.directives.push(
        apollo_compiler::ast::Directive {
            name: apollo_compiler::Name::new("create").unwrap(),
            arguments: Vec::new(),
        }
        .into(),
    );
    args.insert(profile_arg);

    let frank = ResolveNested::create_from_args(&models, user_model, &args, &tx)
        .await
        .unwrap();
    let frank_id = field_i64(frank.as_ref(), "id");
    let frank_profiles: Vec<P7Profile> = query::<P7Profile>()
        .filter(col("user_id").eq(frank_id))
        .get()
        .await
        .unwrap();
    assert_eq!(frank_profiles.len(), 1);
    assert_eq!(frank_profiles[0].bio, "Args bio");

    // 2. create_many / update_many / upsert_many with nested relations
    let batch = ResolveNested::create_many(
        &models,
        user_model,
        &[
            json_map(json!({
                "name": "Grace",
                "email": "grace@example.com",
                "posts": { "create": [{ "title": "Grace Post" }] }
            })),
            json_map(json!({
                "name": "Heidi",
                "email": "heidi@example.com",
                "posts": { "create": [{ "title": "Heidi Post" }] }
            })),
        ],
        &tx,
    )
    .await
    .unwrap();
    assert_eq!(batch.len(), 2);
    let grace_id = field_i64(batch[0].as_ref(), "id");
    let heidi_id = field_i64(batch[1].as_ref(), "id");

    let updated = ResolveNested::update_many(
        &models,
        user_model,
        &[
            json_map(json!({ "id": grace_id, "name": "Grace Hopper" })),
            json_map(json!({ "id": heidi_id, "name": "Heidi Lamar" })),
        ],
        &tx,
    )
    .await
    .unwrap();
    assert_eq!(updated.len(), 2);

    let upserted = ResolveNested::upsert_many(
        &models,
        user_model,
        &[
            json_map(json!({ "id": grace_id, "name": "Grace H." })),
            json_map(json!({ "name": "Ivan", "email": "ivan@example.com" })),
        ],
        None,
        &tx,
    )
    .await
    .unwrap();
    assert_eq!(upserted.len(), 2);
    assert_eq!(query::<P7User>().count().await.unwrap(), 4);
}

#[laravel::test(app = sqlite_nested_app)]
async fn nested_mutations_scope_to_parent_rejects_foreign_and_missing_ids(app: Application) {
    setup_tables(&app).await;

    let models = test_registry();
    let user_model = models.get("P7User").unwrap().as_ref();
    let role_model = models.get("P7Role").unwrap().as_ref();
    let tx = TransactionalMutations::new(true);
    let expected_err = "Cannot modify a model that is not related to the given parent.";

    let alice = ResolveNested::create(
        &models,
        user_model,
        &json_map(json!({
            "name": "Alice",
            "email": "alice-scope@example.com",
            "profile": { "create": { "bio": "Alice bio" } },
            "posts": { "create": [{ "title": "Alice Post" }] },
            "roles": { "create": [{ "title": "Alice Role" }] }
        })),
        &tx,
    )
    .await
    .unwrap();
    let alice_id = field_i64(alice.as_ref(), "id");
    let alice_profile_id = query::<P7Profile>()
        .filter(col("user_id").eq(alice_id))
        .first()
        .await
        .unwrap()
        .unwrap()
        .id;
    let alice_post_id = query::<P7Post>()
        .filter(col("author_id").eq(alice_id))
        .first()
        .await
        .unwrap()
        .unwrap()
        .id;
    let alice_role_id = query::<P7Role>()
        .filter(col("title").eq("Alice Role"))
        .first()
        .await
        .unwrap()
        .unwrap()
        .id;

    let bob = ResolveNested::create(
        &models,
        user_model,
        &json_map(json!({
            "name": "Bob",
            "email": "bob-scope@example.com",
            "profile": { "create": { "bio": "Bob bio" } },
            "posts": { "create": [{ "title": "Bob Post" }] },
            "roles": { "create": [{ "title": "Bob Role" }] }
        })),
        &tx,
    )
    .await
    .unwrap();
    let bob_id = field_i64(bob.as_ref(), "id");
    let bob_profile_id = query::<P7Profile>()
        .filter(col("user_id").eq(bob_id))
        .first()
        .await
        .unwrap()
        .unwrap()
        .id;
    let bob_post_id = query::<P7Post>()
        .filter(col("author_id").eq(bob_id))
        .first()
        .await
        .unwrap()
        .unwrap()
        .id;
    let bob_role_id = query::<P7Role>()
        .filter(col("title").eq("Bob Role"))
        .first()
        .await
        .unwrap()
        .unwrap()
        .id;

    let orphan_role = ResolveNested::create(
        &models,
        role_model,
        &json_map(json!({ "title": "Orphan Role" })),
        &tx,
    )
    .await
    .unwrap();
    let orphan_role_id = field_i64(orphan_role.as_ref(), "id");
    let missing_id = 999_999_i64;

    // HasOne: update/upsert/delete reject foreign and missing IDs with identical error
    for payload in [
        json!({ "id": alice_id, "profile": { "update": { "id": bob_profile_id, "bio": "Hijacked" } } }),
        json!({ "id": alice_id, "profile": { "update": { "id": missing_id, "bio": "Ghost" } } }),
        json!({ "id": alice_id, "profile": { "upsert": { "id": bob_profile_id, "bio": "Hijacked" } } }),
        json!({ "id": alice_id, "profile": { "upsert": { "id": missing_id, "bio": "Wrong ID" } } }),
        json!({ "id": alice_id, "profile": { "delete": bob_profile_id } }),
        json!({ "id": alice_id, "profile": { "delete": missing_id } }),
    ] {
        let err = ResolveNested::update(&models, user_model, &json_map(payload), &tx)
            .await
            .expect_err("HasOne foreign/missing ID must fail");
        assert_eq!(err.to_string(), expected_err);
    }

    // HasMany: update/upsert/delete/disconnect reject foreign & missing IDs atomically
    for payload in [
        json!({ "id": alice_id, "posts": { "update": [{ "id": bob_post_id, "title": "Hijacked" }] } }),
        json!({ "id": alice_id, "posts": { "update": [{ "id": missing_id, "title": "Ghost" }] } }),
        json!({ "id": alice_id, "posts": { "upsert": [{ "id": bob_post_id, "title": "Hijacked" }] } }),
        json!({ "id": alice_id, "posts": { "delete": [alice_post_id, bob_post_id] } }),
        json!({ "id": alice_id, "posts": { "delete": [missing_id] } }),
        json!({ "id": alice_id, "posts": { "disconnect": [alice_post_id, bob_post_id] } }),
        json!({ "id": alice_id, "posts": { "disconnect": [missing_id] } }),
    ] {
        let err = ResolveNested::update(&models, user_model, &json_map(payload), &tx)
            .await
            .expect_err("HasMany foreign/missing ID must fail");
        assert_eq!(err.to_string(), expected_err);
    }
    // Verify nothing was mutated or partially deleted/disconnected
    assert_eq!(query::<P7Post>().find(alice_post_id).await.unwrap().unwrap().author_id, Some(alice_id));
    assert_eq!(query::<P7Post>().find(bob_post_id).await.unwrap().unwrap().author_id, Some(bob_id));
    assert_eq!(query::<P7Post>().find(bob_post_id).await.unwrap().unwrap().title, "Bob Post");

    // ManyToMany: update/upsert/delete/disconnect reject unattached & missing IDs atomically
    for payload in [
        json!({ "id": alice_id, "roles": { "update": [{ "id": bob_role_id, "title": "Hijacked" }] } }),
        json!({ "id": alice_id, "roles": { "update": [{ "id": missing_id, "title": "Ghost" }] } }),
        json!({ "id": alice_id, "roles": { "upsert": [{ "id": bob_role_id, "title": "Hijacked" }] } }),
        json!({ "id": alice_id, "roles": { "upsert": [{ "id": orphan_role_id, "title": "Hijacked Orphan" }] } }),
        json!({ "id": alice_id, "roles": { "delete": [alice_role_id, bob_role_id] } }),
        json!({ "id": alice_id, "roles": { "delete": [missing_id] } }),
        json!({ "id": alice_id, "roles": { "disconnect": [alice_role_id, bob_role_id] } }),
        json!({ "id": alice_id, "roles": { "disconnect": [missing_id] } }),
    ] {
        let err = ResolveNested::update(&models, user_model, &json_map(payload), &tx)
            .await
            .expect_err("ManyToMany foreign/missing ID must fail");
        assert_eq!(err.to_string(), expected_err);
    }
    assert_eq!(query::<P7Role>().find(alice_role_id).await.unwrap().unwrap().title, "Alice Role");
    assert_eq!(query::<P7Role>().find(bob_role_id).await.unwrap().unwrap().title, "Bob Role");
    assert_eq!(query::<P7Role>().find(orphan_role_id).await.unwrap().unwrap().title, "Orphan Role");
    assert_eq!(query::<P7Profile>().find(alice_profile_id).await.unwrap().unwrap().bio, "Alice bio");
    assert_eq!(query::<P7Profile>().find(bob_profile_id).await.unwrap().unwrap().bio, "Bob bio");

    // Upsert with a brand-new client-generated ID still creates & attaches cleanly
    let charlie = ResolveNested::create(
        &models,
        user_model,
        &json_map(json!({
            "name": "Charlie",
            "email": "charlie-scope@example.com",
            "profile": { "upsert": { "id": 50_001, "bio": "Client ID profile" } },
            "posts": { "upsert": [{ "id": 50_002, "title": "Client ID post" }] },
            "roles": { "upsert": [{ "id": 50_003, "title": "Client ID role" }] }
        })),
        &tx,
    )
    .await
    .unwrap();
    let charlie_id = field_i64(charlie.as_ref(), "id");
    assert_eq!(query::<P7Profile>().find(50_001).await.unwrap().unwrap().user_id, charlie_id);
    assert_eq!(query::<P7Post>().find(50_002).await.unwrap().unwrap().author_id, Some(charlie_id));
    assert_eq!(query::<P7Role>().find(50_003).await.unwrap().unwrap().title, "Client ID role");
    let charlie_roles: Vec<RoleUserRow> = table("p7_role_user")
        .filter(col("user_id").eq(charlie_id))
        .get()
        .await
        .unwrap();
    assert_eq!(charlie_roles.len(), 1);
    assert_eq!(charlie_roles[0].role_id, 50_003);

    // Non-canonical ID string ("01") must not match integer key 1
    let alice_profile_padded = format!("0{alice_profile_id}");
    let err = ResolveNested::update(
        &models,
        user_model,
        &json_map(json!({
            "id": alice_id,
            "profile": { "update": { "id": alice_profile_padded, "bio": "Padded" } }
        })),
        &tx,
    )
    .await
    .expect_err("non-canonical padded ID must fail");
    assert_eq!(err.to_string(), expected_err);
}

fn field_str(obj: &dyn GraphQLObject, name: &str) -> String {
    match obj.resolve_field(name).unwrap().unwrap() {
        ResolvedValue::Scalar(v) => v.as_str().unwrap().to_owned(),
        other => panic!("expected string for `{name}`, got {other:?}"),
    }
}

#[laravel::test(app = sqlite_nested_app)]
async fn deferred_belongs_to_and_morph_to_connect_forward_refs_and_rollback(app: Application) {
    setup_tables(&app).await;

    let models = test_registry();
    let post_model = models.get("P7Post").unwrap().as_ref();
    let user_model = models.get("P7User").unwrap().as_ref();
    let comment_model = models.get("P7Comment").unwrap().as_ref();
    let tx_on = TransactionalMutations::new(true);
    let tx_off = TransactionalMutations::new(false);

    // 1. Forward reference in BelongsTo via create_many (target created in a later item)
    let created_posts = ResolveNested::create_many(
        &models,
        post_model,
        &[
            json_map(json!({
                "title": "Forward Post",
                "author": { "connect": 777 }
            })),
            json_map(json!({
                "title": "Creator Post",
                "author": {
                    "create": {
                        "id": 777,
                        "name": "Late Author",
                        "email": "late@example.com"
                    }
                }
            })),
        ],
        &tx_on,
    )
    .await
    .expect("forward BelongsTo connect should pass inside a transaction");
    assert_eq!(created_posts.len(), 2);
    assert_eq!(field_i64(created_posts[0].as_ref(), "author_id"), 777);
    assert!(query::<P7User>().find(777).await.unwrap().is_some());

    // 2. Forward reference in MorphTo inside an outer transactional mutation
    tx_on
        .run(|| async {
            let comment = ResolveNested::create(
                &models,
                comment_model,
                &json_map(json!({
                    "body": "Forward MorphTo Comment",
                    "commentable": {
                        "connect": { "type": "p7_post", "id": 888 }
                    }
                })),
                &tx_on,
            )
            .await?;
            assert_eq!(field_i64(comment.as_ref(), "commentable_id"), 888);

            let _late_post = ResolveNested::create(
                &models,
                post_model,
                &json_map(json!({
                    "id": 888,
                    "title": "Late Post"
                })),
                &tx_on,
            )
            .await?;
            Ok(())
        })
        .await
        .expect("forward MorphTo connect should pass inside a transaction");
    assert!(query::<P7Post>().find(888).await.unwrap().is_some());

    // 3. Nested BelongsTo connect with missing target rolls back cleanly when tx enabled
    let posts_before = query::<P7Post>().count().await.unwrap();
    let missing_err = ResolveNested::create(
        &models,
        post_model,
        &json_map(json!({
            "title": "Should Roll Back",
            "author": { "connect": 99999 }
        })),
        &tx_on,
    )
    .await
    .unwrap_err();
    assert!(matches!(
        missing_err,
        MeridiasBeaconError::ClientSafeModelNotFound { .. }
    ));
    assert_eq!(query::<P7Post>().count().await.unwrap(), posts_before);

    // 4. Nested MorphTo connect with missing target rolls back cleanly when tx enabled
    let comments_before = query::<P7Comment>().count().await.unwrap();
    let morph_missing_err = ResolveNested::create(
        &models,
        comment_model,
        &json_map(json!({
            "body": "Should Roll Back Morph",
            "commentable": {
                "connect": { "type": "p7_post", "id": 99999 }
            }
        })),
        &tx_on,
    )
    .await
    .unwrap_err();
    assert!(matches!(
        morph_missing_err,
        MeridiasBeaconError::ClientSafeModelNotFound { .. }
    ));
    assert_eq!(query::<P7Comment>().count().await.unwrap(), comments_before);

    // 5. Immediate check when transactional_mutations is disabled
    let users_before = query::<P7User>().count().await.unwrap();
    let immediate_err = tx_off
        .run(|| async {
            let _ = ResolveNested::create(
                &models,
                post_model,
                &json_map(json!({
                    "title": "Immediate Failure Post",
                    "author": { "connect": 55555 }
                })),
                &tx_off,
            )
            .await?;
            let _ = ResolveNested::create(
                &models,
                user_model,
                &json_map(json!({
                    "id": 55555,
                    "name": "Never Reached",
                    "email": "never@example.com"
                })),
                &tx_off,
            )
            .await?;
            Ok(())
        })
        .await
        .unwrap_err();
    assert!(matches!(
        immediate_err,
        MeridiasBeaconError::ClientSafeModelNotFound { .. }
    ));
    assert_eq!(query::<P7User>().count().await.unwrap(), users_before);
    assert_eq!(query::<P7Post>().count().await.unwrap(), posts_before);

    // 6. Rollback when target is deleted later in the same mutation
    let doomed_user = ResolveNested::create(
        &models,
        user_model,
        &json_map(json!({ "name": "Doomed", "email": "doomed@example.com" })),
        &tx_on,
    )
    .await
    .unwrap();
    let doomed_user_id = field_i64(doomed_user.as_ref(), "id");
    let p_a = ResolveNested::create(
        &models,
        post_model,
        &json_map(json!({ "title": "Original A" })),
        &tx_on,
    )
    .await
    .unwrap();
    let p_b = ResolveNested::create(
        &models,
        post_model,
        &json_map(json!({
            "title": "Original B",
            "author_id": doomed_user_id
        })),
        &tx_on,
    )
    .await
    .unwrap();
    let p_a_id = field_i64(p_a.as_ref(), "id");
    let p_b_id = field_i64(p_b.as_ref(), "id");

    let deleted_later_err = ResolveNested::update_many(
        &models,
        post_model,
        &[
            json_map(json!({
                "id": p_a_id,
                "title": "Points to deleted",
                "author": { "connect": doomed_user_id }
            })),
            json_map(json!({
                "id": p_b_id,
                "title": "Deletes target",
                "author": { "delete": true }
            })),
        ],
        &tx_on,
    )
    .await
    .unwrap_err();
    assert!(matches!(
        deleted_later_err,
        MeridiasBeaconError::ClientSafeModelNotFound { .. }
    ));
    // Whole transaction rolled back: target still exists and posts are unchanged.
    assert!(query::<P7User>().find(doomed_user_id).await.unwrap().is_some());
    assert_eq!(
        query::<P7Post>().find(p_a_id).await.unwrap().unwrap().title,
        "Original A"
    );
    assert_eq!(
        query::<P7Post>()
            .find(p_a_id)
            .await
            .unwrap()
            .unwrap()
            .author_id,
        None
    );
    assert_eq!(
        query::<P7Post>().find(p_b_id).await.unwrap().unwrap().title,
        "Original B"
    );

    // 7. Connect followed by disconnect on the same child in the same transaction passes
    tx_on
        .run(|| async {
            let post = ResolveNested::create(
                &models,
                post_model,
                &json_map(json!({
                    "title": "Temp Missing",
                    "author": { "connect": 44444 }
                })),
                &tx_on,
            )
            .await?;
            let pid = field_i64(post.as_ref(), "id");
            let _ = ResolveNested::update(
                &models,
                post_model,
                &json_map(json!({
                    "id": pid,
                    "author": { "disconnect": true }
                })),
                &tx_on,
            )
            .await?;
            Ok(())
        })
        .await
        .expect("disconnected deferred connect should not fail");

    // 8. Connect followed by hard-deleting the child in the same transaction passes
    tx_on
        .run(|| async {
            let post = ResolveNested::create(
                &models,
                post_model,
                &json_map(json!({
                    "title": "Deleted Child",
                    "author": { "connect": 33333 }
                })),
                &tx_on,
            )
            .await?;
            let pid = field_i64(post.as_ref(), "id");
            post_model.delete_record(&json!(pid), true).await?;
            Ok(())
        })
        .await
        .expect("hard-deleted child should not fail deferred connect check");
}

#[laravel::test(app = sqlite_nested_app)]
async fn batch_many_mutations_refresh_once_after_batch(app: Application) {
    setup_tables(&app).await;

    let models = test_registry();
    let post_model = models.get("P7Post").unwrap().as_ref();
    let user_model = models.get("P7User").unwrap().as_ref();
    let tx = TransactionalMutations::new(true);

    // 1. update_many with repeated IDs returns the final state for every entry
    let post = ResolveNested::create(
        &models,
        post_model,
        &json_map(json!({ "title": "foo1" })),
        &tx,
    )
    .await
    .unwrap();
    let post_id = field_i64(post.as_ref(), "id");

    let updated = ResolveNested::update_many(
        &models,
        post_model,
        &[
            json_map(json!({ "id": post_id, "title": "foo2" })),
            json_map(json!({ "id": post_id, "title": "foo3" })),
        ],
        &tx,
    )
    .await
    .unwrap();
    assert_eq!(updated.len(), 2);
    assert_eq!(field_str(updated[0].as_ref(), "title"), "foo3");
    assert_eq!(field_str(updated[1].as_ref(), "title"), "foo3");

    // 2. upsert_many with repeated IDs returns the final state for every entry
    let upserted = ResolveNested::upsert_many(
        &models,
        post_model,
        &[
            json_map(json!({ "id": post_id, "title": "bar1" })),
            json_map(json!({ "id": post_id, "title": "bar2" })),
        ],
        None,
        &tx,
    )
    .await
    .unwrap();
    assert_eq!(upserted.len(), 2);
    assert_eq!(field_str(upserted[0].as_ref(), "title"), "bar2");
    assert_eq!(field_str(upserted[1].as_ref(), "title"), "bar2");

    // 3. Result hard-deleted by a later input keeps its own input's state (#2848)
    let parent_user = ResolveNested::create(
        &models,
        user_model,
        &json_map(json!({ "name": "Temp Parent", "email": "temp@example.com" })),
        &tx,
    )
    .await
    .unwrap();
    let parent_user_id = field_i64(parent_user.as_ref(), "id");
    let linked_post = ResolveNested::create(
        &models,
        post_model,
        &json_map(json!({
            "title": "Linked",
            "author_id": parent_user_id
        })),
        &tx,
    )
    .await
    .unwrap();
    let linked_post_id = field_i64(linked_post.as_ref(), "id");

    let batch_with_delete = ResolveNested::update_many(
        &models,
        user_model,
        &[
            json_map(json!({ "id": parent_user_id, "name": "removed later" })),
            json_map(json!({
                "id": parent_user_id,
                "posts": {
                    "update": [{
                        "id": linked_post_id,
                        "author": { "delete": true }
                    }]
                }
            })),
        ],
        &tx,
    )
    .await
    .unwrap();
    assert_eq!(batch_with_delete.len(), 2);
    assert_eq!(field_str(batch_with_delete[0].as_ref(), "name"), "removed later");
    assert!(query::<P7User>().find(parent_user_id).await.unwrap().is_none());

    // 4. Direct `ManyModelMutationDirective::execute` also refreshes once after the batch
    let p_del = ResolveNested::create(
        &models,
        post_model,
        &json_map(json!({ "title": "Initial" })),
        &tx,
    )
    .await
    .unwrap();
    let p_del_id = field_i64(p_del.as_ref(), "id");

    let direct_updated = meridias_beacon::orm::ManyModelMutationDirective::execute(
        meridias_beacon::orm::ManyMutationKind::Update,
        post_model,
        &[
            json_map(json!({ "id": p_del_id, "title": "step1" })),
            json_map(json!({ "id": p_del_id, "title": "step2" })),
        ],
        &tx,
    )
    .await
    .unwrap();
    assert_eq!(field_str(direct_updated[0].as_ref(), "title"), "step2");
    assert_eq!(field_str(direct_updated[1].as_ref(), "title"), "step2");

    // 5. `create_many` reflects updates made by a later item in the same batch
    let batch_created = ResolveNested::create_many(
        &models,
        user_model,
        &[
            json_map(json!({
                "id": 901,
                "name": "Initial Name",
                "email": "u901@example.com"
            })),
            json_map(json!({
                "id": 902,
                "name": "Updater",
                "email": "u902@example.com",
                "posts": {
                    "create": [{
                        "title": "Rewriter",
                        "author": {
                            "update": { "id": 901, "name": "Final Name" }
                        }
                    }]
                }
            })),
        ],
        &tx,
    )
    .await
    .unwrap();
    assert_eq!(batch_created.len(), 2);
    assert_eq!(field_str(batch_created[0].as_ref(), "name"), "Final Name");
}
