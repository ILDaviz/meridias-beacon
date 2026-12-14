# Mutations & Nested Writes

- [CRUD Mutations](#crud-mutations)
  - [Creating models (`@create` & `@createMany`)](#creating-models-create--createmany)
  - [Updating models (`@update` & `@updateMany`)](#updating-models-update--updatemany)
  - [Upserting models (`@upsert` & `@upsertMany`)](#upserting-models-upsert--upsertmany)
  - [Deleting models (`@delete`)](#deleting-models-delete)
- [Transactional Mutations](#transactional-mutations)
- [Nested Mutations](#nested-mutations)
  - [BelongsTo (`create`, `update`, `upsert`, `connect`, `disconnect`, `delete`)](#belongsto-create-update-upsert-connect-disconnect-delete)
  - [HasOne & MorphOne](#hasone--morphone)
  - [HasMany & MorphMany](#hasmany--morphmany)
  - [BelongsToMany, MorphToMany & MorphedByMany (with pivot columns)](#belongstomany-morphtomany--morphedbymany-with-pivot-columns)
  - [MorphTo (`connect` & `disconnect`)](#morphto-connect--disconnect)
  - [Input-field arg directives (`@create`, `@update`, `@delete`)](#input-field-arg-directives-create-update-delete)
- [Soft Deletes](#soft-deletes)
- [File Uploads (`Upload` & `@upload`)](#file-uploads-upload--upload)

<a name="crud-mutations"></a>
## CRUD Mutations

`meridias-beacon` provides zero-boilerplate ORM mutation directives backed by `GraphQLModel` and `ResolveNested`.

<a name="creating-models-create--createmany"></a>
### Creating models (`@create` & `@createMany`)

```graphql
input CreatePostInput {
    title: String!
    body: String!
    published: Boolean = false
}

type Mutation {
    createPost(input: CreatePostInput! @spread): Post! @create
    createPosts(inputs: [CreatePostInput!]!): [Post!]! @createMany
}
```

`@spread` flattens `input` fields onto the argument map so `@create` sees `title`, `body`, and `published` directly. You can also omit `@spread` and pass top-level arguments (`createPost(title: String!, body: String!): Post! @create`).

<a name="updating-models-update--updatemany"></a>
### Updating models (`@update` & `@updateMany`)

```graphql
input UpdatePostInput {
    id: ID!
    title: String
    body: String
    published: Boolean
}

type Mutation {
    updatePost(input: UpdatePostInput! @spread): Post! @update
    updatePosts(inputs: [UpdatePostInput!]!): [Post!]! @updateMany
}
```

`@update` looks up the record by primary key (`id`), updates only the fields provided in the request, and returns the updated model.

<a name="upserting-models-upsert--upsertmany"></a>
### Upserting models (`@upsert` & `@upsertMany`)

`@upsert` creates a new record when the primary key is omitted (or absent) and updates the existing record when the primary key exists:

```graphql
input UpsertPostInput {
    id: ID
    title: String!
    body: String!
}

type Mutation {
    upsertPost(input: UpsertPostInput! @spread): Post! @upsert
    upsertPosts(inputs: [UpsertPostInput!]!): [Post!]! @upsertMany
}
```

<a name="deleting-models-delete"></a>
### Deleting models (`@delete`)

`@delete` accepts a single ID or an array of IDs and returns the deleted model(s). Pass `globalId: true` when accepting Relay global IDs (requires the `global-id` feature or `orm::decode_global_id`):

```graphql
type Mutation {
    deletePost(id: ID!): Post @delete
    deletePosts(ids: [ID!]!): [Post!]! @delete
    deletePostGlobal(id: ID!): Post @delete(globalId: true)
}
```

<a name="transactional-mutations"></a>
## Transactional Mutations

By default (`MeridiasBeaconConfig::transactional_mutations = true`), every ORM mutation—including all nested relationship writes—executes inside a database transaction (`TransactionalMutations`). If any nested step or validation fails, the entire mutation rolls back cleanly with zero partial rows committed.

You can toggle this globally via `.env` (`BEACON_TRANSACTIONAL_MUTATIONS=false`) or on `MeridiasBeaconServiceProvider::new().transactional_mutations(false)`.

<a name="nested-mutations"></a>
## Nested Mutations

When an input field matches a relationship defined on the `#[meridias_beacon::model]`, `ResolveNested` delegates pre-save and post-save operations to the matching nested handler (`NestedBelongsTo`, `NestedOneToOne`, `NestedOneToMany`, `NestedManyToMany`, `NestedMorphTo`).

<a name="belongsto-create-update-upsert-connect-disconnect-delete"></a>
### BelongsTo (`create`, `update`, `upsert`, `connect`, `disconnect`, `delete`)

```graphql
input AuthorRelationInput {
    create: CreateAuthorInput
    update: UpdateAuthorInput
    upsert: UpsertAuthorInput
    connect: ID
    disconnect: Boolean
    delete: Boolean
}
```

Pre-save operations (`create`, `update`, `upsert`, `connect`) run before inserting/updating the child `Post` and set `author_id` automatically. `disconnect: true` sets `author_id` to `NULL`, and `delete: true` clears the foreign key and deletes the parent record.

<a name="hasone--morphone"></a>
### HasOne & MorphOne

```graphql
input ProfileOneToOneInput {
    create: CreateProfileInput
    update: UpdateProfileInput
    upsert: UpsertProfileInput
    delete: ID
}
```

<a name="hasmany--morphmany"></a>
### HasMany & MorphMany

```graphql
input CommentsRelationInput {
    create: [CreateCommentInlineInput!]
    update: [UpdateCommentInlineInput!]
    upsert: [UpsertCommentInlineInput!]
    delete: [ID!]
    connect: [ID!]
    disconnect: [ID!]
    sync: [ID!]
}
```

<a name="belongstomany-morphtomany--morphedbymany-with-pivot-columns"></a>
### BelongsToMany, MorphToMany & MorphedByMany (with pivot columns)

```graphql
input TagPivotInput {
    featured: Boolean
}

input ConnectTagInput {
    id: ID!
    featured: Boolean
    pivot: TagPivotInput
}

input TagsRelationInput {
    create: [CreateTagInput!]
    update: [UpdateTagInput!]
    upsert: [UpsertTagInput!]
    delete: [ID!]
    connect: [ConnectTagInput!]
    disconnect: [ID!]
    sync: [ConnectTagInput!]
    syncWithoutDetaching: [ConnectTagInput!]
}
```

Declare pivot columns in Rust using `#[meridias_beacon(relation(pivot_columns = ["featured"]))]`. Both flat (`{ id: "1", featured: true }`) and nested (`{ id: "1", pivot: { featured: true } }`) pivot payloads are supported.

<a name="morphto-connect--disconnect"></a>
### MorphTo (`connect` & `disconnect`)

```graphql
input MorphToConnectInput {
    type: String!
    id: ID!
}

input CommentableMorphInput {
    connect: MorphToConnectInput
    disconnect: Boolean
}
```

Register morph aliases via `#[model(morph = "post")]` or `MeridiasBeaconServiceProvider::register_morph_type("post", "Post")`.

<a name="input-field-arg-directives-create-update-delete"></a>
### Input-field arg directives (`@create`, `@update`, `@delete`)

You can also attach `@create`, `@createMany`, `@update`, `@updateMany`, `@upsert`, `@upsertMany`, or `@delete` directly to an input field or argument instead of wrapping in `{ create: ... }`:

```graphql
input CreatePostDirectInput {
    title: String!
    author: CreateAuthorInput @create
}
```

<a name="soft-deletes"></a>
## Soft Deletes

Mark a model with `#[meridias_beacon::model(soft_deletes)]` (defaults to `"deleted_at"`, or pass `soft_deletes = "archived_at"`).

- `@softDeletes` on query/relation fields automatically injects `trashed: Trashed` (`WITHOUT`, `WITH`, `ONLY`) and filters out deleted records by default (`WITHOUT`).
- `@trashed` marks an explicit `Trashed` argument.
- `@restore` restores a soft-deleted record by clearing its `deleted_at` column.
- `@forceDelete` permanently deletes a record even if soft-deleted.

```graphql
type Query {
    articles: [Article!]! @all @softDeletes
    articlesPaginated: [Article!]! @paginate @softDeletes
}

type Mutation {
    deleteArticle(id: ID!): Article @delete
    restoreArticle(id: ID!): Article @restore
    forceDeleteArticle(id: ID!): Article @forceDelete
}
```

<a name="file-uploads-upload--upload"></a>
## File Uploads (`Upload` & `@upload`)

Use the built-in `Upload` scalar and `@upload` directive to store multipart file uploads (via `axum::extract::Multipart` following the GraphQL Multipart Request spec) onto a Laravel storage disk (or `upload_local_root(...)` in tests). `GraphQLController` enforces `SecurityConfig` upload limits (`max_upload_files`, `max_upload_file_bytes`, `max_upload_total_bytes`), validates `map` paths (`variables.*` / `<idx>.variables.*`), sanitizes file extensions, and rejects path traversal in `@upload(path: "...")`:

```graphql
type Mutation {
    uploadAvatar(
        file: Upload! @upload(disk: "local", path: "avatars", public: true)
    ): String!
}
```
