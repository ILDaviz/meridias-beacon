//! Laravel Scout / `laravel::search` GraphQL integration (`@search`, `@scoutBuilder`, `SearchRegistry`).

pub mod directives;
pub mod scout;

pub use directives::{
    SCOUT_BUILDER_DIRECTIVE_SDL, SEARCH_DIRECTIVE_SDL, ScoutBuilderDirective, SearchDirective,
};
pub use scout::{
    FnScoutEnhancer, InMemorySearchEngine, LaravelSearchableAdapter, ScoutEnhancer,
    SearchEngineAdapter, SearchFilter, SearchFilterOperator, SearchHits, SearchQuery,
    SearchRegistry, SearchSort,
};
