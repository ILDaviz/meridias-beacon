//! Opt-in SQL column projection via `@select(columns: [...])`.
//!
//! Phase 1 projects columns on `@all`, `@find`, `@first`, and `@paginate` queries so
//! SQL statements select only the columns needed by the client selection set instead of
//! `SELECT *`.
//!
//! Foreign keys required by requested relations (and eager-load directives such as
//! `@with`, `@withCount`, `@withRelation`, `@lazyLoad`, `@count`, and `@aggregate`),
//! the primary key, type-level `@select` columns, and `@cacheKey` columns on types
//! containing `@cache` fields are always included automatically.
//!
//! Types that do not opt in via `@select` continue using `SELECT *` unchanged.

pub mod columns;
pub mod validator;

pub use columns::{SELECT_DIRECTIVE_SDL, SelectColumns, SelectDirective};
pub use validator::SelectValidator;
