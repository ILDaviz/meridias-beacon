//! Fase 7 integration tests for ORM mutations, transactional rollbacks,
//! Relay `globalId` decoding, `@softDeletes` AST manipulation, `@trashed`,
//! `@delete`, `@restore`, and `@forceDelete`.

use meridias_beacon::ast::{ASTBuilder, DocumentAST};
use meridias_beacon::directives::{
    Directive, SoftDeletesDirective, SoftDeletesManipulator, TrashedDirective, TrashedMode,
};
use meridias_beacon::provider::MeridiasBeaconServiceProvider;

#[test]
fn default_schema_includes_all_phase7_directives() {
    let user_sdl = r#"
        type Query {
            posts: [Post!]! @softDeletes
            postsExplicit(trashed: Trashed @trashed): [Post!]!
        }

        type Mutation {
            createPost(title: String!): Post! @create
            createPosts(input: [CreatePostInput!]!): [Post!]! @createMany
            updatePost(id: ID!, title: String!): Post! @update
            updatePosts(input: [UpdatePostInput!]!): [Post!]! @updateMany
            upsertPost(id: ID, title: String!): Post! @upsert
            upsertPosts(input: [UpsertPostInput!]!): [Post!]! @upsertMany
            deletePost(id: ID!): Post @delete(globalId: true)
            restorePost(id: ID!): Post @restore(globalId: true)
            forceDeletePost(id: ID!): Post @forceDelete(globalId: true)
        }

        type Post {
            id: ID!
            title: String!
        }

        input CreatePostInput {
            title: String!
        }

        input UpdatePostInput {
            id: ID!
            title: String!
        }

        input UpsertPostInput {
            id: ID
            title: String!
        }
    "#;

    let doc = DocumentAST::from_sdl(user_sdl).expect("schema with all 11 Fase 7 directives");
    let valid = doc.validate().expect("schema must validate cleanly");
    assert!(valid.directive_definitions.contains_key("create"));
    assert!(valid.directive_definitions.contains_key("createMany"));
    assert!(valid.directive_definitions.contains_key("update"));
    assert!(valid.directive_definitions.contains_key("updateMany"));
    assert!(valid.directive_definitions.contains_key("upsert"));
    assert!(valid.directive_definitions.contains_key("upsertMany"));
    assert!(valid.directive_definitions.contains_key("delete"));
    assert!(valid.directive_definitions.contains_key("softDeletes"));
    assert!(valid.directive_definitions.contains_key("trashed"));
    assert!(valid.directive_definitions.contains_key("restore"));
    assert!(valid.directive_definitions.contains_key("forceDelete"));
    assert!(valid.types.contains_key("Trashed"));
}

#[test]
fn trashed_mode_parsing_and_directives() {
    assert_eq!(TrashedMode::default(), TrashedMode::Without);
    assert_eq!(
        TrashedMode::from_graphql_name("ONLY").unwrap(),
        TrashedMode::Only
    );
    assert_eq!(
        TrashedMode::from_graphql_name("with").unwrap(),
        TrashedMode::With
    );
    assert_eq!(
        TrashedMode::from_graphql_name("WITHOUT").unwrap(),
        TrashedMode::Without
    );
    assert_eq!(TrashedMode::Only.as_graphql_name(), "ONLY");
    assert_eq!(TrashedMode::With.as_graphql_name(), "WITH");
    assert_eq!(TrashedMode::Without.as_graphql_name(), "WITHOUT");
    assert!(TrashedMode::from_graphql_name("INVALID").is_err());

    assert_eq!(SoftDeletesDirective.name(), "softDeletes");
    assert_eq!(TrashedDirective.name(), "trashed");
}

#[test]
fn soft_deletes_manipulator_injects_trashed_arg_idempotently() {
    let sdl = r#"
        type Query {
            posts: [Post!]! @softDeletes
            postsAlready(trashed: Trashed @trashed): [Post!]! @softDeletes
            plainPosts: [Post!]!
        }

        type Post {
            id: ID!
            title: String!
        }
    "#;

    let mut builder = ASTBuilder::new();
    SoftDeletesManipulator::new().register_on_builder(&mut builder);
    let doc = builder
        .build(sdl)
        .expect("ASTBuilder with SoftDeletesManipulator");

    let valid = doc.validate().expect("manipulated schema validates");
    let query_obj = match valid.types.get("Query").expect("Query") {
        apollo_compiler::schema::ExtendedType::Object(obj) => obj,
        other => panic!("expected Query object, got {other:?}"),
    };

    let posts = query_obj.fields.get("posts").expect("posts");
    assert_eq!(posts.arguments.len(), 1);
    let trashed_arg = &posts.arguments[0];
    assert_eq!(trashed_arg.name, "trashed");
    assert_eq!(trashed_arg.ty.inner_named_type(), "Trashed");
    assert!(trashed_arg.directives.has("trashed"));
    assert!(trashed_arg.description.is_some());

    let posts_already = query_obj.fields.get("postsAlready").expect("postsAlready");
    assert_eq!(posts_already.arguments.len(), 1);

    let plain = query_obj.fields.get("plainPosts").expect("plainPosts");
    assert!(plain.arguments.is_empty());
}

#[test]
fn provider_transactional_mutations_flag_builder() {
    let default_provider = MeridiasBeaconServiceProvider::new();
    assert!(default_provider.build_registry().transactional_mutations);

    let disabled_provider = MeridiasBeaconServiceProvider::new().transactional_mutations(false);
    assert!(!disabled_provider.build_registry().transactional_mutations);
}

#[cfg(feature = "database")]
mod database_tests {
    use std::collections::BTreeMap;

    use apollo_compiler::ExecutableDocument;
    use laravel::Application;
    use laravel::db::DatabaseManager;
    use laravel::model::model;
    use meridias_beacon::directives::{Directive, TrashedMode};
    use meridias_beacon::error::{ClientSafe, MeridiasBeaconError};
    use meridias_beacon::execution::{
        ArgumentSetFactory, GraphQLObject, ResolvedValue, parse_and_validate_sdl,
    };
    use meridias_beacon::orm::{
        ErasedModel, ExistenceAction, ForceDeleteDirective, ManyModelMutationDirective,
        ManyMutationKind, ModelAdapter, ModifyModelExistenceDirective, QuerySpec, RestoreDirective,
        SaveModel, TransactionalMutations, UpdateModel, UpsertModel, decode_global_id,
        encode_global_id, extract_query_spec, force_delete_model, resolve_id_value, restore_model,
        soft_delete_model,
    };
    use meridias_beacon::provider::MeridiasBeaconServiceProvider;
    use serde_json::{Map as JsonMap, Value as JsonValue, json};

    fn field_json(obj: &dyn GraphQLObject, name: &str) -> JsonValue {
        match obj.resolve_field(name).expect("resolve").expect("present") {
            ResolvedValue::Scalar(v) => v,
            ResolvedValue::Null => JsonValue::Null,
            other => panic!("expected scalar for `{name}`, got {other:?}"),
        }
    }

    fn json_map(val: JsonValue) -> JsonMap<String, JsonValue> {
        match val {
            JsonValue::Object(map) => map,
            other => panic!("expected JSON object, got {other:?}"),
        }
    }

    /// Standard non-soft-delete model for Fase 7 CRUD and transaction tests.
    #[model(table = "phase7_tasks")]
    #[meridias_beacon::model(name = "Phase7Task")]
    pub struct Phase7Task {
        /// Primary key.
        pub id: i64,
        /// Unique slug for upsert `unique_by`.
        pub slug: String,
        /// Task title.
        pub title: String,
        /// Priority integer.
        pub priority: i64,
    }

    /// Soft-delete enabled model for Fase 7 `@softDeletes`, `@trashed`, `@restore`, `@forceDelete`.
    #[model(table = "phase7_articles")]
    #[meridias_beacon::model(name = "Phase7Article", soft_deletes)]
    pub struct Phase7Article {
        /// Primary key.
        pub id: i64,
        /// Article title.
        pub title: String,
        /// Soft-delete timestamp column.
        pub deleted_at: Option<String>,
    }

    fn phase7_app() -> Application {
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
                        .transactional_mutations(true),
                );
            })
            .create()
    }

    async fn setup_tables(app: &Application) {
        let db = app.resolve::<DatabaseManager>().await;
        let conn = db.default_connection().expect("sqlite connection");

        conn.schema()
            .create("phase7_tasks", |table| {
                table.id();
                table.string("slug");
                table.string("title");
                table.integer("priority");
            })
            .await
            .expect("create phase7_tasks");

        conn.schema()
            .create("phase7_articles", |table| {
                table.id();
                table.string("title");
                table.string("deleted_at").nullable();
            })
            .await
            .expect("create phase7_articles");
    }

    #[test]
    fn relay_global_id_encode_decode_and_validation() {
        let encoded = encode_global_id("Phase7Article", "42");
        assert_eq!(encoded, "UGhhc2U3QXJ0aWNsZTo0Mg==");

        let (ty, id) = decode_global_id(&encoded, Some("Phase7Article")).unwrap();
        assert_eq!(ty, "Phase7Article");
        assert_eq!(id, "42");

        let resolved = resolve_id_value(&json!(encoded), true, Some("Phase7Article")).unwrap();
        assert_eq!(resolved, json!(42));

        let raw_passthrough = resolve_id_value(&json!(7), false, Some("Phase7Article")).unwrap();
        assert_eq!(raw_passthrough, json!(7));

        let mismatch = decode_global_id(&encoded, Some("OtherModel"));
        assert!(mismatch.is_err());

        let invalid = decode_global_id("not-valid-base64!!!", None);
        assert!(invalid.is_err());

        assert_eq!(RestoreDirective::default().name(), "restore");
        assert_eq!(ForceDeleteDirective::default().name(), "forceDelete");
    }

    #[laravel::test(app = phase7_app)]
    async fn create_update_upsert_and_many_mutations(app: Application) {
        setup_tables(&app).await;
        let adapter = ModelAdapter::<Phase7Task>::new();
        let tx = TransactionalMutations::new(true);

        // @create (auto-increment PK)
        let created = SaveModel::execute(
            &adapter,
            &json_map(json!({ "slug": "alpha", "title": "First", "priority": 1 })),
            &tx,
        )
        .await
        .expect("@create auto-increment");
        let id1 = field_json(created.as_ref(), "id");
        assert_eq!(field_json(created.as_ref(), "title"), json!("First"));

        // @update
        let updated = UpdateModel::execute(
            &adapter,
            &json_map(json!({ "id": id1, "title": "First Updated", "priority": 5 })),
            &tx,
        )
        .await
        .expect("@update");
        assert_eq!(
            field_json(updated.as_ref(), "title"),
            json!("First Updated")
        );
        assert_eq!(field_json(updated.as_ref(), "priority"), json!(5));

        // @update missing ID -> ClientSafeModelNotFound
        let missing_err = UpdateModel::execute(
            &adapter,
            &json_map(json!({ "id": 9999, "title": "Ghost" })),
            &tx,
        )
        .await
        .expect_err("missing ID should error");
        assert!(matches!(
            missing_err,
            MeridiasBeaconError::ClientSafeModelNotFound { .. }
        ));
        assert!(missing_err.is_client_safe());

        // @upsert (insert new by slug, then update existing by slug)
        let unique = vec!["slug".to_owned()];
        let upserted_new = UpsertModel::execute(
            &adapter,
            &json_map(json!({ "slug": "beta", "title": "Beta v1", "priority": 2 })),
            Some(&unique),
            &tx,
        )
        .await
        .expect("@upsert insert");
        let beta_id = field_json(upserted_new.as_ref(), "id");
        assert_eq!(field_json(upserted_new.as_ref(), "title"), json!("Beta v1"));

        let upserted_existing = UpsertModel::execute(
            &adapter,
            &json_map(json!({ "slug": "beta", "title": "Beta v2", "priority": 9 })),
            Some(&unique),
            &tx,
        )
        .await
        .expect("@upsert update");
        assert_eq!(field_json(upserted_existing.as_ref(), "id"), beta_id);
        assert_eq!(
            field_json(upserted_existing.as_ref(), "title"),
            json!("Beta v2")
        );
        assert_eq!(field_json(upserted_existing.as_ref(), "priority"), json!(9));

        // @createMany
        let batch_created = ManyModelMutationDirective::execute(
            ManyMutationKind::Create,
            &adapter,
            &[
                json_map(json!({ "slug": "gamma", "title": "Gamma", "priority": 3 })),
                json_map(json!({ "slug": "delta", "title": "Delta", "priority": 4 })),
            ],
            &tx,
        )
        .await
        .expect("@createMany");
        assert_eq!(batch_created.len(), 2);
        let gamma_id = field_json(batch_created[0].as_ref(), "id");
        let delta_id = field_json(batch_created[1].as_ref(), "id");

        // @updateMany transactional rollback: item #1 valid, item #2 missing -> item #1 must NOT change!
        let batch_update_err = ManyModelMutationDirective::execute(
            ManyMutationKind::Update,
            &adapter,
            &[
                json_map(json!({ "id": gamma_id, "title": "Should Roll Back" })),
                json_map(json!({ "id": 999_999, "title": "Missing" })),
            ],
            &tx,
        )
        .await
        .expect_err("second item missing must fail entire batch");
        assert!(matches!(
            batch_update_err,
            MeridiasBeaconError::ClientSafeModelNotFound { .. }
        ));

        let reloaded_gamma = adapter
            .find_by_pk_with_trashed(&gamma_id, TrashedMode::Without)
            .await
            .expect("reload gamma")
            .expect("gamma still exists");
        assert_eq!(
            field_json(reloaded_gamma.as_ref(), "title"),
            json!("Gamma"),
            "atomic rollback must revert item #1 update"
        );

        // @upsertMany (updates existing delta + inserts epsilon)
        let batch_upserted = ManyModelMutationDirective::execute(
            ManyMutationKind::Upsert,
            &adapter,
            &[
                json_map(json!({ "id": delta_id, "slug": "delta", "title": "Delta v2", "priority": 40 })),
                json_map(json!({ "slug": "epsilon", "title": "Epsilon", "priority": 50 })),
            ],
            &tx,
        )
        .await
        .expect("@upsertMany");
        assert_eq!(batch_upserted.len(), 2);
        assert_eq!(
            field_json(batch_upserted[0].as_ref(), "title"),
            json!("Delta v2")
        );
        assert_eq!(
            field_json(batch_upserted[1].as_ref(), "title"),
            json!("Epsilon")
        );

        let total = adapter.fetch_count(&QuerySpec::new()).await.expect("count");
        assert_eq!(total, 5);

        // @delete on non-soft-delete model hard-deletes immediately
        let deleted = soft_delete_model(&adapter, &gamma_id, &tx)
            .await
            .expect("hard delete")
            .expect("deleted object returned");
        assert_eq!(field_json(deleted.as_ref(), "id"), gamma_id);
        assert!(
            adapter
                .find_by_pk_with_trashed(&gamma_id, TrashedMode::With)
                .await
                .unwrap()
                .is_none()
        );

        // @restore on non-soft-delete model returns a directive error
        let restore_err = restore_model(&adapter, &delta_id, &tx)
            .await
            .expect_err("restore on non-soft-delete model should error");
        assert!(matches!(restore_err, MeridiasBeaconError::Directive(_)));
    }

    #[laravel::test(app = phase7_app)]
    async fn transactional_mutations_rolls_back_when_enabled_and_persists_when_disabled(
        app: Application,
    ) {
        setup_tables(&app).await;
        let adapter = ModelAdapter::<Phase7Task>::new();

        // Enabled: rollback on error leaves 0 rows
        let tx_on = TransactionalMutations::new(true);
        let res: meridias_beacon::Result<()> = tx_on
            .run(|| async {
                let _ = adapter
                    .insert_record(&json_map(json!({
                        "slug": "rolled-back",
                        "title": "Temp",
                        "priority": 1
                    })))
                    .await?;
                Err(MeridiasBeaconError::Execution("simulated failure".into()))
            })
            .await;
        assert!(res.is_err());
        assert_eq!(adapter.fetch_count(&QuerySpec::new()).await.unwrap(), 0);

        // Disabled: error does NOT roll back already executed insert
        let tx_off = TransactionalMutations::new(false);
        let res_off: meridias_beacon::Result<()> = tx_off
            .run(|| async {
                let _ = adapter
                    .insert_record(&json_map(json!({
                        "slug": "kept",
                        "title": "Persisted",
                        "priority": 2
                    })))
                    .await?;
                Err(MeridiasBeaconError::Execution("simulated failure".into()))
            })
            .await;
        assert!(res_off.is_err());
        assert_eq!(adapter.fetch_count(&QuerySpec::new()).await.unwrap(), 1);
    }

    #[laravel::test(app = phase7_app)]
    async fn soft_deletes_trashed_restore_force_delete_and_global_id(app: Application) {
        setup_tables(&app).await;
        let adapter = ModelAdapter::<Phase7Article>::new();
        let tx = TransactionalMutations::new(true);

        let a1 = SaveModel::execute(
            &adapter,
            &json_map(json!({ "title": "Active Article" })),
            &tx,
        )
        .await
        .expect("create a1");
        let a2 = SaveModel::execute(
            &adapter,
            &json_map(json!({ "title": "Trashed Article" })),
            &tx,
        )
        .await
        .expect("create a2");

        let id1 = field_json(a1.as_ref(), "id");
        let id2 = field_json(a2.as_ref(), "id");

        // Soft-delete article 2
        let soft_deleted = soft_delete_model(&adapter, &id2, &tx)
            .await
            .expect("soft delete a2")
            .expect("returned soft-deleted row");
        assert!(
            !field_json(soft_deleted.as_ref(), "deleted_at").is_null(),
            "soft delete must set deleted_at"
        );

        // TrashedMode::Without (default) -> only a1
        let without = adapter
            .query_all(&QuerySpec::new())
            .await
            .expect("query WITHOUT");
        assert_eq!(without.len(), 1);
        assert_eq!(field_json(without[0].as_ref(), "id"), id1);

        // TrashedMode::With -> both a1 and a2
        let with = adapter
            .query_all(&QuerySpec::new().with_trashed(TrashedMode::With))
            .await
            .expect("query WITH");
        assert_eq!(with.len(), 2);

        // TrashedMode::Only -> only a2
        let only = adapter
            .query_all(&QuerySpec::new().with_trashed(TrashedMode::Only))
            .await
            .expect("query ONLY");
        assert_eq!(only.len(), 1);
        assert_eq!(field_json(only[0].as_ref(), "id"), id2);

        // Verify extract_query_spec parses @trashed and @softDeletes trashed arg
        let sdl = r#"
            type Query {
                articles(trashed: Trashed @trashed): [Phase7Article!]! @softDeletes
            }
            type Phase7Article {
                id: ID!
                title: String!
            }
        "#;
        let schema = parse_and_validate_sdl(sdl).expect("valid schema");
        let doc = ExecutableDocument::parse_and_validate(
            &schema,
            "{ articles(trashed: ONLY) { id } }",
            "test.graphql",
        )
        .expect("valid query");
        let op = doc.operations.anonymous.as_ref().expect("op");
        let field = op
            .selection_set
            .selections
            .iter()
            .find_map(|s| match s {
                apollo_compiler::executable::Selection::Field(f) => Some(f),
                _ => None,
            })
            .expect("field");
        let arg_set = ArgumentSetFactory::from_field(&schema, field, &JsonMap::new())
            .expect("arg set");
        let spec = extract_query_spec(&field.definition.directives.0, &arg_set, "id")
            .expect("extract_query_spec");
        assert_eq!(spec.trashed, TrashedMode::Only);

        // @restore using Relay globalId: true via execute_from_args
        let gid2 = encode_global_id("Phase7Article", &id2.to_string());
        let restore_dir = ModifyModelExistenceDirective::new(ExistenceAction::Restore, true);
        let mut restore_args = BTreeMap::new();
        restore_args.insert("id".to_owned(), json!(gid2));
        let restored_val = restore_dir
            .execute_from_args(&adapter, &restore_args, None, false, &tx)
            .await
            .expect("restore via globalId");
        let restored_obj = match restored_val {
            ResolvedValue::Object(obj) => obj,
            other => panic!("expected restored object, got {other:?}"),
        };
        assert!(field_json(restored_obj.as_ref(), "deleted_at").is_null());
        assert_eq!(adapter.fetch_count(&QuerySpec::new()).await.unwrap(), 2);

        // Bulk @delete with array of IDs (soft-deletes both)
        let delete_dir = ModifyModelExistenceDirective::new(ExistenceAction::Delete, false);
        let mut bulk_args = BTreeMap::new();
        bulk_args.insert("ids".to_owned(), json!([id1, id2]));
        let deleted_list = delete_dir
            .execute_from_args(&adapter, &bulk_args, Some("ids"), true, &tx)
            .await
            .expect("bulk soft delete");
        match deleted_list {
            ResolvedValue::List(items) => assert_eq!(items.len(), 2),
            other => panic!("expected list, got {other:?}"),
        }
        assert_eq!(adapter.fetch_count(&QuerySpec::new()).await.unwrap(), 0);
        assert_eq!(
            adapter
                .fetch_count(&QuerySpec::new().with_trashed(TrashedMode::Only))
                .await
                .unwrap(),
            2
        );

        // @forceDelete permanently removes article 1 even when already trashed
        let force_deleted = force_delete_model(&adapter, &id1, &tx)
            .await
            .expect("force delete a1")
            .expect("returned a1");
        assert_eq!(field_json(force_deleted.as_ref(), "id"), id1);

        // With TrashedMode::With, only a2 remains
        let remaining = adapter
            .query_all(&QuerySpec::new().with_trashed(TrashedMode::With))
            .await
            .expect("query WITH after forceDelete");
        assert_eq!(remaining.len(), 1);
        assert_eq!(field_json(remaining[0].as_ref(), "id"), id2);
    }
}
