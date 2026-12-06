# `blog-api` Example

A complete, standalone Blog GraphQL API built with [`lighthouse-rust`](../../README.md) and [`laravel-rust`](https://crates.io/crates/laravel-rust) (`0.1.4`) on SQLite and Laravel Reverb.

## What It Demonstrates

1. **Authentication & Authorization** (`@guard`, `@auth`, `@whereAuth`, `#[lighthouse::policy]` + `@canModel`, `@canFind`, `@canResolved`, `@canRoot`)
2. **Pagination** (`@paginate` with both `PAGINATOR` offset pagination and Relay `CONNECTION` cursor pagination)
3. **Nested Mutations** (`@create`, `@update`, `@delete` across `BelongsTo`, `HasMany`, and `BelongsToMany` with pivot columns)
4. **Dynamic Filtering & Sorting** (`@whereConditions` with `AND`/`OR`, `@whereHasConditions`, and `@orderBy` across columns and relations)
5. **Real-Time Subscriptions over Laravel Reverb** (`@subscription`, `@broadcast`, `#[lighthouse::subscription]`, signed Reverb channel auth)
6. **Validation & Exact Name Mapping** (`@rules`, `@spread`, and `@rename`)

## Running Tests & Clippy

```shell
cargo test --manifest-path examples/blog-api/Cargo.toml
cargo clippy --manifest-path examples/blog-api/Cargo.toml --all-targets -- -D warnings
```

## Running the HTTP Server

```shell
cargo run --manifest-path examples/blog-api/Cargo.toml
```

Once started, the server listens on `http://127.0.0.1:8000` with:
- `POST /graphql` & `GET /graphql`
- `POST /graphql/subscriptions/auth` (Reverb private channel authorization)
- `POST /graphql/subscriptions/webhook` (channel eviction webhook)

Sample Bearer tokens seeded on startup:
- `tok-admin` (Admin — bypasses policy checks via `PostPolicy::before`)
- `tok-editor` (Editor — can create posts and edit/delete own posts)
- `tok-reader` (Reader — read-only access to published posts)

## Example Operations

```graphql
# Filtered, sorted, paginated query
query {
  posts(
    first: 5
    page: 1
    where: { column: PUBLISHED, operator: EQ, value: true }
    orderBy: [{ column: VIEWS, order: DESC }]
  ) {
    paginatorInfo {
      total
      hasMorePages
    }
    data {
      id
      postTitle
      views
      author { name }
      tags {
        name
        pivot { featured }
      }
    }
  }
}

# Authenticated nested mutation (triggers Reverb broadcast)
mutation {
  createPost(input: {
    title: "Hello Lighthouse"
    body: "SDL-first GraphQL in Rust."
    published: true
    views: 0
    author: { connect: "2" }
    comments: { create: [{ author_id: 3, body: "Nice post!" }] }
    tags: { connect: [{ id: "1", featured: 1 }] }
  }) {
    id
    title
  }
}
```
