# `blog-api` Example

A complete, standalone Blog GraphQL API built with [`meridias-beacon`](../../README.md) and [`laravel-rust`](https://crates.io/crates/laravel-rust) (`0.3.0`) on SQLite and Laravel Reverb, following Laravel Rust's canonical directory layout.

## Directory Structure

```text
examples/blog-api/
├── .env.example
├── Cargo.toml
├── graphql/
│   └── schema.graphql              # SDL-first GraphQL schema
├── database/
│   ├── migrations/                 # Embedded migrations (`laravel::db::migrations!`)
│   │   ├── 0001_01_01_000001_create_users_table.rs
│   │   ├── 0001_01_01_000002_create_posts_table.rs
│   │   ├── 0001_01_01_000003_create_comments_table.rs
│   │   └── 0001_01_01_000004_create_tags_tables.rs
│   └── seeders/
│       └── blog_seeder.rs          # Default `#[seeder(default)]` sample data
├── src/
│   ├── app.rs                      # `Application::configure()`, migrations, providers, seeders
│   ├── lib.rs                      # Crate module exports
│   ├── main.rs                     # Binary & Artisan CLI entrypoint
│   ├── models/                     # `User`, `Post` (`#[scopes]`), `Comment`, `Tag`
│   ├── policies/                   # `PostPolicy` (`#[meridias_beacon::policy]` + `#[laravel_policy]`)
│   └── graphql/
│       ├── mod.rs                  # `MeridiasBeaconServiceProvider` & Bearer guard
│       └── subscriptions/
│           └── post_published.rs   # `#[meridias_beacon::subscription]` (Reverb v2)
└── tests/
    └── blog_api.rs                 # `#[laravel::test]` suite using `.refresh_database().seed(...)`
```

## What It Demonstrates

1. **Authentication & Authorization** (`@guard`, `@auth`, `@whereAuth`, server-side `@inject(context: "user_id", name: "author_id")`, `#[meridias_beacon::policy]` + `@canModel`, `@canFind`, `@canResolved`, `@canRoot`)
2. **Pagination & Query Security** (`@paginate` with `PAGINATOR` + `CONNECTION`, `scopes: ["published"]`, `@count(relation: "comments")`, `SecurityConfig` depth & complexity limits)
3. **Nested Mutations** (`@create`, `@update`, `@delete` across `HasMany` and `BelongsToMany` with pivot columns)
4. **Dynamic Filtering & Sorting** (`@whereConditions` with `OR`, `@whereHasConditions`, and `@orderBy` across columns and relations)
5. **Real-Time Subscriptions over Laravel Reverb** (`@subscription`, `@broadcast`, `#[meridias_beacon::subscription]`, signed Reverb channel auth)
6. **Validation & Exact Name Mapping** (`@rules`, `@spread`, and `@rename`)

## Running Tests & Clippy

```shell
cargo test --manifest-path examples/blog-api/Cargo.toml
cargo clippy --manifest-path examples/blog-api/Cargo.toml --all-targets -- -D warnings
```

## Running Locally with Migrations & Seeding

```shell
cd examples/blog-api
cp .env.example .env
cargo run -- migrate --seed
cargo run -- meridias:validate-schema
cargo run -- serve
```

Once started, the server listens on `http://127.0.0.1:8000` with:
- `POST /graphql` & `GET /graphql`
- `POST /graphql/subscriptions/auth` (Reverb private channel authorization)
- `POST /graphql/subscriptions/webhook` (channel eviction webhook)

Sample Bearer tokens seeded by `seed_blog`:
- `tok-admin` (Admin — bypasses policy checks via `PostPolicy::before`)
- `tok-editor` (Editor — can create posts and edit/delete own posts)
- `tok-reader` (Reader — read-only access to published posts)

## Example Operations

```graphql
# Filtered, sorted, paginated query (scoped to published = true)
query {
  posts(
    first: 5
    page: 1
    where: { column: VIEWS, operator: GTE, value: 100 }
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
      comments_count
      author { name }
      tags {
        name
        pivot { featured }
      }
    }
  }
}

# Authenticated nested mutation (author_id injected from @guard Bearer token; triggers Reverb broadcast)
mutation {
  createPost(input: {
    title: "Hello Lighthouse"
    body: "SDL-first GraphQL in Rust."
    published: true
    comments: { create: [{ author_id: 3, body: "Nice post!" }] }
    tags: { connect: [{ id: "1", featured: 1 }] }
  }) {
    id
    title
    author { name }
  }
}
```
