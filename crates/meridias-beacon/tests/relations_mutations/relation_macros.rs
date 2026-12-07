//! Fase 6 tests for enriched `#[meridias_beacon::model]` relation metadata extraction
//! across all 11 relation kinds (standard Laravel relation attributes and
//! `#[meridias_beacon(relation(...))]`, both above and below `#[model]`).

#[cfg(feature = "database")]
mod db_tests {
    use laravel::model::{
        BelongsTo, BelongsToMany, HasMany, HasManyThrough, HasOne, HasOneThrough, MorphKey,
        MorphMany, MorphOne, MorphTo, MorphToMany, MorphType, MorphedByMany, join_row, model,
        morph,
    };
    use meridias_beacon::orm::{GraphQLModel, ModelRegistry, RelationKind, RelationSpec};

    #[allow(clippy::large_enum_variant)]
    #[morph]
    pub enum CommentableTarget {
        RelPost(RelPost),
        RelVideo(RelVideo),
    }

    #[allow(clippy::large_enum_variant)]
    #[morph]
    pub enum TaggableTarget {
        RelPost(RelPost),
        RelVideo(RelVideo),
    }

    #[join_row(table = "rel_taggables")]
    pub struct RelTaggable {
        pub taggable: MorphKey<TaggableTarget>,
        pub rel_tag_id: i64,
        pub assigned_by: Option<String>,
    }

    // `#[meridias_beacon::model]` placed ABOVE `#[model]`
    #[meridias_beacon::model]
    #[model(table = "rel_users")]
    pub struct RelUser {
        pub id: i64,
        pub name: String,

        #[has_one(foreign_key = "owner_id", local_key = "id")]
        pub profile: HasOne<Option<RelProfile>>,

        #[has_many(foreign_key = "author_id", local_key = "id")]
        pub posts: HasMany<RelPost>,

        #[belongs_to_many(
            table = "rel_role_user",
            foreign_join_key = "user_id",
            related_join_key = "role_id"
        )]
        #[meridias_beacon(relation(pivot_columns = ["assigned_at", "is_primary"]))]
        pub roles: BelongsToMany<RelRole>,

        #[has_one_through(RelUser::profile, RelProfile::badge)]
        #[meridias_beacon(relation(
            through = "rel_profiles",
            first_key = "owner_id",
            second_key = "profile_id",
            second_local_key = "id"
        ))]
        pub primary_badge: HasOneThrough<Option<RelBadge>>,

        #[has_many_through(RelUser::posts, RelPost::comments)]
        #[meridias_beacon(relation(
            through = "rel_posts",
            first_key = "author_id",
            second_key = "commentable_id",
            second_local_key = "id"
        ))]
        pub post_comments: HasManyThrough<RelComment>,
    }

    #[model(table = "rel_profiles")]
    #[meridias_beacon::model]
    pub struct RelProfile {
        pub id: i64,
        pub owner_id: i64,

        #[belongs_to(foreign_key = "owner_id", owner_key = "id")]
        pub user: BelongsTo<RelUser>,

        #[has_one(foreign_key = "profile_id")]
        pub badge: HasOne<Option<RelBadge>>,
    }

    #[model(table = "rel_badges")]
    #[meridias_beacon::model]
    pub struct RelBadge {
        pub id: i64,
        pub profile_id: i64,
        pub title: String,
    }

    #[model(table = "rel_roles")]
    #[meridias_beacon::model]
    pub struct RelRole {
        pub id: i64,
        pub title: String,
    }

    #[meridias_beacon::model]
    #[model(table = "rel_posts", morph = "post")]
    pub struct RelPost {
        pub id: i64,
        pub author_id: i64,
        pub title: String,

        #[belongs_to(foreign_key = "author_id", owner_key = "id")]
        pub author: BelongsTo<RelUser>,

        #[morph_one(RelComment::commentable, local_key = "id")]
        #[meridias_beacon(relation(morph_type = "item_type", morph_id = "item_id"))]
        pub featured_comment: MorphOne<Option<RelComment>>,

        #[morph_many(RelComment::commentable, local_key = "id")]
        pub comments: MorphMany<RelComment>,

        #[morph_to_many(RelTaggable::taggable, related_join_key = "rel_tag_id")]
        #[meridias_beacon(relation(
            pivot_table = "rel_taggables",
            foreign_pivot_key = "taggable_id",
            pivot_columns = ["assigned_by"]
        ))]
        pub tags: MorphToMany<RelTag, RelTaggable>,
    }

    #[model(table = "rel_videos", morph = "video")]
    #[meridias_beacon::model]
    pub struct RelVideo {
        pub id: i64,
        pub title: String,
    }

    // `#[meridias_beacon::model]` placed BELOW `#[model]` with `#[meridias_beacon(relation(...))]`
    #[model(table = "rel_comments")]
    #[meridias_beacon::model]
    pub struct RelComment {
        pub id: i64,
        pub commentable_type: MorphType<CommentableTarget>,
        pub commentable_id: i64,
        pub body: String,

        #[morph_to]
        #[meridias_beacon(relation(
            morph_name = "commentable",
            morph_type = "commentable_type",
            morph_id = "commentable_id"
        ))]
        pub commentable: MorphTo<CommentableTarget>,
    }

    #[meridias_beacon::model]
    #[model(table = "rel_tags")]
    pub struct RelTag {
        pub id: i64,
        pub name: String,

        #[morphed_by_many(RelTaggable::taggable, foreign_join_key = "rel_tag_id")]
        #[meridias_beacon(relation(
            pivot_table = "rel_taggables",
            related_pivot_key = "taggable_id",
            morph_type = "taggable_type"
        ))]
        pub posts: MorphedByMany<RelPost, RelTaggable>,
    }

    #[test]
    fn model_macro_extracts_all_11_relation_kinds_and_specs() {
        let user_relations = RelUser::relations();
        let user_kinds: Vec<(&str, RelationKind, &str)> = user_relations
            .iter()
            .map(|r| (r.name, r.kind, r.target))
            .collect();
        assert_eq!(
            user_kinds,
            vec![
                ("profile", RelationKind::HasOne, "RelProfile"),
                ("posts", RelationKind::HasMany, "RelPost"),
                ("roles", RelationKind::BelongsToMany, "RelRole"),
                ("primary_badge", RelationKind::HasOneThrough, "RelBadge"),
                ("post_comments", RelationKind::HasManyThrough, "RelComment"),
            ]
        );

        let user_specs = RelUser::relation_specs();
        assert_eq!(
            user_specs[0],
            RelationSpec::new("profile", RelationKind::HasOne, "RelProfile")
                .with_foreign_key("owner_id")
                .with_local_key("id")
        );
        assert_eq!(
            user_specs[1],
            RelationSpec::new("posts", RelationKind::HasMany, "RelPost")
                .with_foreign_key("author_id")
                .with_local_key("id")
        );
        assert_eq!(
            user_specs[2],
            RelationSpec::new("roles", RelationKind::BelongsToMany, "RelRole")
                .with_pivot_table("rel_role_user")
                .with_foreign_pivot_key("user_id")
                .with_related_pivot_key("role_id")
                .with_pivot_columns(["assigned_at", "is_primary"])
        );
        assert_eq!(
            user_specs[3],
            RelationSpec::new("primary_badge", RelationKind::HasOneThrough, "RelBadge")
                .with_through_table("rel_profiles")
                .with_first_key("owner_id")
                .with_second_key("profile_id")
                .with_second_local_key("id")
        );
        assert_eq!(
            user_specs[4],
            RelationSpec::new("post_comments", RelationKind::HasManyThrough, "RelComment")
                .with_through_table("rel_posts")
                .with_first_key("author_id")
                .with_second_key("commentable_id")
                .with_second_local_key("id")
        );

        let post_specs = RelPost::relation_specs();
        assert_eq!(RelPost::morph_name(), "post");
        assert_eq!(
            post_specs[0],
            RelationSpec::new("author", RelationKind::BelongsTo, "RelUser")
                .with_foreign_key("author_id")
                .with_owner_key("id")
        );
        assert_eq!(
            post_specs[1],
            RelationSpec::new("featured_comment", RelationKind::MorphOne, "RelComment")
                .with_local_key("id")
                .with_morph_name("commentable")
                .with_morph_type("item_type")
                .with_morph_id("item_id")
        );
        assert_eq!(
            post_specs[2],
            RelationSpec::new("comments", RelationKind::MorphMany, "RelComment")
                .with_local_key("id")
                .with_morph_name("commentable")
        );
        assert_eq!(
            post_specs[3],
            RelationSpec::new("tags", RelationKind::MorphToMany, "RelTag")
                .with_pivot_table("rel_taggables")
                .with_foreign_pivot_key("taggable_id")
                .with_related_pivot_key("rel_tag_id")
                .with_pivot_columns(["assigned_by"])
                .with_morph_name("taggable")
        );

        // `#[meridias_beacon::model]` placed BELOW `#[model]` still extracts MorphTo + overrides
        let comment_specs = RelComment::relation_specs();
        assert_eq!(
            comment_specs,
            vec![
                RelationSpec::new("commentable", RelationKind::MorphTo, "")
                    .with_morph_name("commentable")
                    .with_morph_type("commentable_type")
                    .with_morph_id("commentable_id")
            ]
        );

        let tag_specs = RelTag::relation_specs();
        assert_eq!(
            tag_specs,
            vec![
                RelationSpec::new("posts", RelationKind::MorphedByMany, "RelPost")
                    .with_pivot_table("rel_taggables")
                    .with_foreign_pivot_key("rel_tag_id")
                    .with_related_pivot_key("taggable_id")
                    .with_morph_name("taggable")
                    .with_morph_type("taggable_type")
            ]
        );

        // Verify ModelRegistry auto-discovery preserves all RelationSpecs
        let registry = ModelRegistry::from_inventory();
        let user_model = registry.get("RelUser").expect("RelUser in inventory");
        assert_eq!(user_model.relation_specs().len(), 5);
        assert_eq!(
            user_model.relation_spec("roles").unwrap().pivot_columns,
            vec!["assigned_at".to_owned(), "is_primary".to_owned()]
        );
        let comment_model = registry.get("RelComment").expect("RelComment in inventory");
        assert_eq!(
            comment_model.relation_spec("commentable").unwrap().kind,
            RelationKind::MorphTo
        );
    }
}
