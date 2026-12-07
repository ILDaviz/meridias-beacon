//! Full-text search execution, `ScoutEnhancer`, `SearchEngineAdapter`, and `SearchRegistry`.

use std::collections::BTreeMap;
use std::fmt;
use std::sync::{Arc, RwLock};

use async_trait::async_trait;
use serde_json::Value as JsonValue;

use crate::error::{MeridiasBeaconError, Result};
use crate::execution::{GraphQLContext, ResolvedValue};
use crate::orm::{ModelRegistry, QuerySpec};
use crate::pagination::{PaginationArgs, paginate_slice};

/// Comparison operator for a [`SearchFilter`], mirroring `laravel::search::Operator`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SearchFilterOperator {
    /// Exact equality (`=`).
    Eq,
    /// Inequality (`!=`).
    Ne,
    /// Less than (`<`).
    Lt,
    /// Less than or equal (`<=`).
    Le,
    /// Greater than (`>`).
    Gt,
    /// Greater than or equal (`>=`).
    Ge,
    /// Membership in a JSON array (`IN`).
    In,
    /// Exclusion from a JSON array (`NOT IN`).
    NotIn,
    /// Field is null (`IS NULL`).
    IsNull,
    /// Field is not null (`IS NOT NULL`).
    IsNotNull,
}

/// Filter constraint attached to a [`SearchQuery`].
#[derive(Debug, Clone, PartialEq)]
pub struct SearchFilter {
    /// Exact field/column name.
    pub field: String,
    /// Comparison operator.
    pub operator: SearchFilterOperator,
    /// Value compared against `field` (`JsonValue::Null` for `IsNull` / `IsNotNull`).
    pub value: JsonValue,
}

impl SearchFilter {
    /// Creates an equality filter (`field == value`).
    #[must_use]
    pub fn eq(field: impl Into<String>, value: impl Into<JsonValue>) -> Self {
        Self {
            field: field.into(),
            operator: SearchFilterOperator::Eq,
            value: value.into(),
        }
    }

    /// Creates a filter with an explicit [`SearchFilterOperator`].
    #[must_use]
    pub fn new(
        field: impl Into<String>,
        operator: SearchFilterOperator,
        value: impl Into<JsonValue>,
    ) -> Self {
        Self {
            field: field.into(),
            operator,
            value: value.into(),
        }
    }

    /// Evaluates this filter against a JSON document object.
    #[must_use]
    pub fn matches_json(&self, doc: &JsonValue) -> bool {
        let field_val = doc.get(&self.field);
        match self.operator {
            SearchFilterOperator::IsNull => matches!(field_val, None | Some(JsonValue::Null)),
            SearchFilterOperator::IsNotNull => !matches!(field_val, None | Some(JsonValue::Null)),
            SearchFilterOperator::Eq => field_val.is_some_and(|v| v == &self.value),
            SearchFilterOperator::Ne => field_val.is_none_or(|v| v != &self.value),
            SearchFilterOperator::In => match (&self.value, field_val) {
                (JsonValue::Array(list), Some(v)) => list.contains(v),
                _ => false,
            },
            SearchFilterOperator::NotIn => match (&self.value, field_val) {
                (JsonValue::Array(list), Some(v)) => !list.contains(v),
                _ => true,
            },
            SearchFilterOperator::Lt
            | SearchFilterOperator::Le
            | SearchFilterOperator::Gt
            | SearchFilterOperator::Ge => {
                let Some(v) = field_val else {
                    return false;
                };
                let ord = compare_json_values(v, &self.value);
                matches!(
                    (self.operator, ord),
                    (SearchFilterOperator::Lt, Some(std::cmp::Ordering::Less))
                        | (
                            SearchFilterOperator::Le,
                            Some(std::cmp::Ordering::Less | std::cmp::Ordering::Equal),
                        )
                        | (SearchFilterOperator::Gt, Some(std::cmp::Ordering::Greater))
                        | (
                            SearchFilterOperator::Ge,
                            Some(std::cmp::Ordering::Greater | std::cmp::Ordering::Equal),
                        )
                )
            }
        }
    }
}

/// Sort clause attached to a [`SearchQuery`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SearchSort {
    /// Exact field/column name to sort by.
    pub field: String,
    /// When `true`, sorts in descending order (`DESC`); otherwise ascending (`ASC`).
    pub descending: bool,
}

impl SearchSort {
    /// Creates an ascending sort clause.
    #[must_use]
    pub fn asc(field: impl Into<String>) -> Self {
        Self {
            field: field.into(),
            descending: false,
        }
    }

    /// Creates a descending sort clause.
    #[must_use]
    pub fn desc(field: impl Into<String>) -> Self {
        Self {
            field: field.into(),
            descending: true,
        }
    }
}

/// Mutable search request built from `@search` and enhanced by `@scoutBuilder`.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct SearchQuery {
    /// Target GraphQL / ORM model name.
    pub model: String,
    /// Optional explicit index name (from `@search(within: "...")`).
    pub index: Option<String>,
    /// Free-text search terms.
    pub term: String,
    /// Optional explicit list of text fields to search (empty means all string fields).
    pub searchable_fields: Vec<String>,
    /// Filter constraints applied to search results.
    pub filters: Vec<SearchFilter>,
    /// Ordering clauses applied to search results.
    pub sort: Vec<SearchSort>,
    /// Number of results to skip.
    pub offset: u64,
    /// Optional maximum number of results to return.
    pub limit: Option<u64>,
    /// Engine-specific search options (e.g. Meilisearch / Typesense / Algolia parameters).
    pub options: BTreeMap<String, JsonValue>,
}

impl SearchQuery {
    /// Creates a new [`SearchQuery`] targeting `model` with search `term`.
    #[must_use]
    pub fn new(model: impl Into<String>, term: impl Into<String>) -> Self {
        Self {
            model: model.into(),
            term: term.into(),
            ..Self::default()
        }
    }

    /// Sets the explicit search index name (matching `@search(within: "...")`).
    #[must_use]
    pub fn within(mut self, index: impl Into<String>) -> Self {
        self.index = Some(index.into());
        self
    }

    /// Returns the effective index name (`index` if set, otherwise `model`).
    #[must_use]
    pub fn effective_index(&self) -> &str {
        self.index.as_deref().unwrap_or(&self.model)
    }

    /// Adds a filter constraint to this search query.
    pub fn add_filter(&mut self, filter: SearchFilter) {
        self.filters.push(filter);
    }

    /// Adds a sort clause to this search query.
    pub fn add_sort(&mut self, sort: SearchSort) {
        self.sort.push(sort);
    }

    /// Sets an engine-specific option.
    pub fn set_option(&mut self, key: impl Into<String>, value: JsonValue) {
        self.options.insert(key.into(), value);
    }
}

/// Result returned by a [`SearchEngineAdapter`].
#[derive(Debug, Clone, Default, PartialEq)]
pub struct SearchHits {
    /// Matching records as JSON objects in engine order.
    pub items: Vec<JsonValue>,
    /// Total number of matching records across all pages.
    pub total: u64,
}

impl SearchHits {
    /// Creates a [`SearchHits`] result.
    #[must_use]
    pub fn new(items: Vec<JsonValue>, total: u64) -> Self {
        Self { items, total }
    }
}

/// Hook for modifying a [`SearchQuery`] via `@scoutBuilder(method: "...")`.
///
/// Mirrors `Nuwave\Lighthouse\Scout\ScoutEnhancer`.
pub trait ScoutEnhancer: Send + Sync + fmt::Debug {
    /// Applies custom filters, sorting, index overrides, or engine options to `query`.
    fn enhance(
        &self,
        query: &mut SearchQuery,
        argument_value: Option<&JsonValue>,
        context: &dyn GraphQLContext,
    ) -> Result<()>;
}

/// Closure-backed [`ScoutEnhancer`] implementation.
pub struct FnScoutEnhancer<F> {
    name: String,
    func: F,
}

impl<F> fmt::Debug for FnScoutEnhancer<F> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("FnScoutEnhancer")
            .field("name", &self.name)
            .finish_non_exhaustive()
    }
}

impl<F> FnScoutEnhancer<F>
where
    F: Fn(&mut SearchQuery, Option<&JsonValue>, &dyn GraphQLContext) -> Result<()>
        + Send
        + Sync
        + 'static,
{
    /// Wraps a closure in a [`ScoutEnhancer`].
    pub fn new(name: impl Into<String>, func: F) -> Self {
        Self {
            name: name.into(),
            func,
        }
    }
}

impl<F> ScoutEnhancer for FnScoutEnhancer<F>
where
    F: Fn(&mut SearchQuery, Option<&JsonValue>, &dyn GraphQLContext) -> Result<()>
        + Send
        + Sync
        + 'static,
{
    fn enhance(
        &self,
        query: &mut SearchQuery,
        argument_value: Option<&JsonValue>,
        context: &dyn GraphQLContext,
    ) -> Result<()> {
        (self.func)(query, argument_value, context)
    }
}

/// Adapter executing a [`SearchQuery`] against an underlying search engine
/// (such as `laravel::search`, Meilisearch, Typesense, Algolia, or [`InMemorySearchEngine`]).
#[async_trait]
pub trait SearchEngineAdapter: Send + Sync + fmt::Debug {
    /// Executes `query` and returns matching JSON records and total count.
    async fn search(&self, query: &SearchQuery) -> Result<SearchHits>;
}

/// Bridge executing [`SearchQuery`] through a `laravel::search::Searchable` model's native
/// `M::search(&query.term)` query builder.
pub struct LaravelSearchableAdapter<M> {
    _marker: std::marker::PhantomData<fn() -> M>,
}

impl<M> fmt::Debug for LaravelSearchableAdapter<M> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("LaravelSearchableAdapter")
            .field("model", &std::any::type_name::<M>())
            .finish()
    }
}

impl<M> Default for LaravelSearchableAdapter<M> {
    fn default() -> Self {
        Self::new()
    }
}

impl<M> LaravelSearchableAdapter<M> {
    /// Creates a new [`LaravelSearchableAdapter`] for a `laravel::search::Searchable` model.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            _marker: std::marker::PhantomData,
        }
    }
}

#[async_trait]
impl<M> SearchEngineAdapter for LaravelSearchableAdapter<M>
where
    M: laravel::search::Searchable + serde::Serialize + Send + Sync + 'static,
{
    async fn search(&self, query: &SearchQuery) -> Result<SearchHits> {
        let mut builder = laravel::search::Query::<M>::__new(&query.term);
        if !query.options.is_empty() {
            let opts = JsonValue::Object(
                query
                    .options
                    .iter()
                    .map(|(k, v)| (k.clone(), v.clone()))
                    .collect(),
            );
            builder = builder.options(opts);
        }
        let rows = builder.get().await.map_err(|err| {
            MeridiasBeaconError::Execution(format!("`laravel::search` query failed: {err}"))
        })?;
        let mut items = Vec::with_capacity(rows.len());
        for row in rows {
            items.push(serde_json::to_value(row)?);
        }
        Ok(filter_sort_slice_items(items, query))
    }
}

/// Pure in-memory full-text [`SearchEngineAdapter`] useful for tests and local development.
#[derive(Debug, Default, Clone)]
pub struct InMemorySearchEngine {
    indexes: Arc<RwLock<BTreeMap<String, Vec<JsonValue>>>>,
}

impl InMemorySearchEngine {
    /// Creates an empty [`InMemorySearchEngine`].
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Indexes a single JSON document under `index_name`.
    pub fn index_document(&self, index_name: impl Into<String>, document: JsonValue) {
        let mut guard = self
            .indexes
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.entry(index_name.into()).or_default().push(document);
    }

    /// Indexes multiple JSON documents under `index_name`.
    pub fn index_documents(
        &self,
        index_name: impl Into<String>,
        documents: impl IntoIterator<Item = JsonValue>,
    ) {
        let mut guard = self
            .indexes
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.entry(index_name.into()).or_default().extend(documents);
    }

    /// Removes all documents from `index_name`.
    pub fn flush(&self, index_name: &str) {
        let mut guard = self
            .indexes
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.remove(index_name);
    }
}

#[async_trait]
impl SearchEngineAdapter for InMemorySearchEngine {
    async fn search(&self, query: &SearchQuery) -> Result<SearchHits> {
        let docs = {
            let guard = self
                .indexes
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            guard
                .get(query.effective_index())
                .or_else(|| guard.get(&query.model))
                .cloned()
                .unwrap_or_default()
        };

        let term = query.term.trim().to_ascii_lowercase();
        let matched: Vec<JsonValue> = docs
            .into_iter()
            .filter(|doc| document_matches_term(doc, &term, &query.searchable_fields))
            .collect();

        Ok(filter_sort_slice_items(matched, query))
    }
}

/// Consolidated registry for `@search` engines and `@scoutBuilder` enhancers.
///
/// By default, [`SearchRegistry::new`] allows falling back to an in-memory scan of
/// [`ModelRegistry`] rows when no explicit [`SearchEngineAdapter`] is registered for a
/// model/index (preserving zero-config test ergonomics). Call [`Self::strict_production`]
/// to require an explicit search engine adapter and reject unindexed ORM fallback scans
/// unless [`Self::allow_in_memory_fallback`] is explicitly enabled.
#[derive(Clone)]
pub struct SearchRegistry {
    engines: BTreeMap<String, Arc<dyn SearchEngineAdapter>>,
    default_engine: Option<Arc<dyn SearchEngineAdapter>>,
    builders: BTreeMap<String, Arc<dyn ScoutEnhancer>>,
    strict_production: bool,
    allow_in_memory_fallback: bool,
}

impl Default for SearchRegistry {
    fn default() -> Self {
        Self {
            engines: BTreeMap::new(),
            default_engine: None,
            builders: BTreeMap::new(),
            strict_production: false,
            allow_in_memory_fallback: true,
        }
    }
}

impl fmt::Debug for SearchRegistry {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SearchRegistry")
            .field("engines", &self.engines.keys().collect::<Vec<_>>())
            .field("has_default_engine", &self.default_engine.is_some())
            .field("builders", &self.builders.keys().collect::<Vec<_>>())
            .field("strict_production", &self.strict_production)
            .field("allow_in_memory_fallback", &self.allow_in_memory_fallback)
            .finish()
    }
}

impl SearchRegistry {
    /// Creates an empty [`SearchRegistry`].
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Creates a [`SearchRegistry`] explicitly backed by an [`InMemorySearchEngine`]
    /// as its default test engine.
    #[must_use]
    pub fn with_in_memory_engine(engine: Arc<InMemorySearchEngine>) -> Self {
        let mut reg = Self::new();
        reg.set_default_engine(engine);
        reg
    }

    /// Enables strict production guardrails: requires an explicit [`SearchEngineAdapter`]
    /// (per-index, per-model, or default) and refuses unindexed ORM table scans unless
    /// [`Self::allow_in_memory_fallback`] is explicitly set to `true`.
    #[must_use]
    pub const fn strict_production(mut self) -> Self {
        self.strict_production = true;
        self.allow_in_memory_fallback = false;
        self
    }

    /// Toggles strict production guardrails at runtime.
    pub fn set_strict_production(&mut self, strict: bool) {
        self.strict_production = strict;
        if strict {
            self.allow_in_memory_fallback = false;
        }
    }

    /// Explicitly allows or disallows falling back to an in-memory `ModelRegistry` scan
    /// when no [`SearchEngineAdapter`] is registered.
    #[must_use]
    pub const fn allow_in_memory_fallback(mut self, allow: bool) -> Self {
        self.allow_in_memory_fallback = allow;
        self
    }

    /// Sets whether falling back to an in-memory `ModelRegistry` scan is permitted.
    pub fn set_allow_in_memory_fallback(&mut self, allow: bool) {
        self.allow_in_memory_fallback = allow;
    }

    /// Returns `true` when strict production guardrails are active.
    #[must_use]
    pub const fn is_strict_production(&self) -> bool {
        self.strict_production
    }

    /// Returns `true` when in-memory ORM fallback scanning is allowed.
    #[must_use]
    pub const fn allows_in_memory_fallback(&self) -> bool {
        self.allow_in_memory_fallback
    }

    /// Registers a [`SearchEngineAdapter`] for a specific model or index name.
    pub fn register_engine(
        &mut self,
        index_or_model: impl Into<String>,
        engine: Arc<dyn SearchEngineAdapter>,
    ) {
        self.engines.insert(index_or_model.into(), engine);
    }

    /// Sets the default fallback [`SearchEngineAdapter`] used when no per-model engine is registered.
    pub fn set_default_engine(&mut self, engine: Arc<dyn SearchEngineAdapter>) {
        self.default_engine = Some(engine);
    }

    /// Registers a [`ScoutEnhancer`] under `method` for `@scoutBuilder(method: "...")`.
    pub fn register_builder(
        &mut self,
        method: impl Into<String>,
        enhancer: Arc<dyn ScoutEnhancer>,
    ) {
        self.builders.insert(method.into(), enhancer);
    }

    /// Registers a closure-based [`ScoutEnhancer`] under `method` for `@scoutBuilder(method: "...")`.
    pub fn register_builder_fn<F>(&mut self, method: impl Into<String>, enhancer: F)
    where
        F: Fn(&mut SearchQuery, Option<&JsonValue>, &dyn GraphQLContext) -> Result<()>
            + Send
            + Sync
            + 'static,
    {
        let key = method.into();
        let wrapped = Arc::new(FnScoutEnhancer::new(key.clone(), enhancer));
        self.builders.insert(key, wrapped);
    }

    /// Looks up a registered [`ScoutEnhancer`] by exact method name.
    #[must_use]
    pub fn builder(&self, method: &str) -> Option<&Arc<dyn ScoutEnhancer>> {
        self.builders.get(method)
    }

    /// Invokes a registered `@scoutBuilder(method: ...)` enhancer against `query`.
    pub fn apply_scout_builder(
        &self,
        method: &str,
        query: &mut SearchQuery,
        argument_value: Option<&JsonValue>,
        context: &dyn GraphQLContext,
    ) -> Result<()> {
        let enhancer = self.builders.get(method).ok_or_else(|| {
            MeridiasBeaconError::Execution(format!(
                "No `@scoutBuilder` enhancer registered for method `{method}`."
            ))
        })?;
        enhancer.enhance(query, argument_value, context)
    }

    /// Executes `query` using the registered engine for `query.effective_index()` / `query.model`,
    /// falling back to `default_engine`, and (when allowed) to `ModelRegistry` full-text database filtering.
    pub async fn search(
        &self,
        query: &SearchQuery,
        models: Option<&ModelRegistry>,
    ) -> Result<SearchHits> {
        if let Some(engine) = self
            .engines
            .get(query.effective_index())
            .or_else(|| self.engines.get(&query.model))
            .or(self.default_engine.as_ref())
        {
            return engine.search(query).await;
        }

        if self.strict_production && !self.allow_in_memory_fallback {
            return Err(MeridiasBeaconError::Execution(format!(
                "No search engine registered for `@search` on `{}` in strict production mode (refusing unindexed ORM fallback without explicit `allow_in_memory_fallback(true)`).",
                query.effective_index()
            )));
        }

        if let Some(model_registry) = models
            && let Some(model) = model_registry.get(&query.model)
        {
            let rows = model.query_all(&QuerySpec::default()).await?;
            let columns = model.columns();
            let term = query.term.trim().to_ascii_lowercase();
            let mut matched = Vec::new();
            for row in rows {
                let mut map = serde_json::Map::new();
                for col in &columns {
                    if let Some(val) = row.resolve_field(col.name)? {
                        map.insert(col.name.to_owned(), val.into_scalar_json());
                    }
                }
                let doc = JsonValue::Object(map);
                if document_matches_term(&doc, &term, &query.searchable_fields) {
                    matched.push(doc);
                }
            }
            return Ok(filter_sort_slice_items(matched, query));
        }

        Err(MeridiasBeaconError::Execution(format!(
            "No search engine or ORM model registered for `@search` on `{}`.",
            query.effective_index()
        )))
    }

    /// Executes `query` and formats the result for `@paginate` (`PAGINATOR`, `SIMPLE`, or `CONNECTION`).
    pub async fn search_paginated(
        &self,
        query: &SearchQuery,
        args: &PaginationArgs,
        models: Option<&ModelRegistry>,
    ) -> Result<ResolvedValue> {
        let mut unbounded = query.clone();
        unbounded.offset = 0;
        unbounded.limit = None;
        let hits = self.search(&unbounded, models).await?;
        let items: Vec<ResolvedValue> = hits
            .items
            .into_iter()
            .map(ResolvedValue::from_json)
            .collect();
        paginate_slice(items, args)
    }
}

fn document_matches_term(doc: &JsonValue, lower_term: &str, fields: &[String]) -> bool {
    if lower_term.is_empty() {
        return true;
    }
    let Some(map) = doc.as_object() else {
        return doc
            .as_str()
            .is_some_and(|s| s.to_ascii_lowercase().contains(lower_term));
    };
    if fields.is_empty() {
        map.values().any(|val| value_contains_term(val, lower_term))
    } else {
        fields.iter().any(|field| {
            map.get(field)
                .is_some_and(|val| value_contains_term(val, lower_term))
        })
    }
}

fn value_contains_term(val: &JsonValue, lower_term: &str) -> bool {
    match val {
        JsonValue::String(s) => s.to_ascii_lowercase().contains(lower_term),
        JsonValue::Array(items) => items.iter().any(|item| value_contains_term(item, lower_term)),
        _ => false,
    }
}

fn filter_sort_slice_items(items: Vec<JsonValue>, query: &SearchQuery) -> SearchHits {
    let mut filtered: Vec<JsonValue> = items
        .into_iter()
        .filter(|doc| query.filters.iter().all(|f| f.matches_json(doc)))
        .collect();

    if !query.sort.is_empty() {
        filtered.sort_by(|a, b| {
            for sort in &query.sort {
                let ord = match (a.get(&sort.field), b.get(&sort.field)) {
                    (Some(va), Some(vb)) => {
                        compare_json_values(va, vb).unwrap_or(std::cmp::Ordering::Equal)
                    }
                    (Some(_), None) => std::cmp::Ordering::Less,
                    (None, Some(_)) => std::cmp::Ordering::Greater,
                    (None, None) => std::cmp::Ordering::Equal,
                };
                let directed = if sort.descending { ord.reverse() } else { ord };
                if directed != std::cmp::Ordering::Equal {
                    return directed;
                }
            }
            std::cmp::Ordering::Equal
        });
    }

    let total = filtered.len() as u64;
    let start = usize::try_from(query.offset).unwrap_or(usize::MAX);
    let sliced = if start >= filtered.len() {
        Vec::new()
    } else {
        let iter = filtered.into_iter().skip(start);
        match query.limit {
            Some(limit) => iter.take(usize::try_from(limit).unwrap_or(usize::MAX)).collect(),
            None => iter.collect(),
        }
    };

    SearchHits::new(sliced, total)
}

fn compare_json_values(a: &JsonValue, b: &JsonValue) -> Option<std::cmp::Ordering> {
    match (a, b) {
        (JsonValue::Number(na), JsonValue::Number(nb)) => {
            if let (Some(ia), Some(ib)) = (na.as_i64(), nb.as_i64()) {
                Some(ia.cmp(&ib))
            } else if let (Some(fa), Some(fb)) = (na.as_f64(), nb.as_f64()) {
                fa.partial_cmp(&fb)
            } else {
                None
            }
        }
        (JsonValue::String(sa), JsonValue::String(sb)) => Some(sa.cmp(sb)),
        (JsonValue::Bool(ba), JsonValue::Bool(bb)) => Some(ba.cmp(bb)),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn search_registry_strict_production_requires_explicit_engine() {
        let registry = SearchRegistry::new().strict_production();
        assert!(registry.is_strict_production());
        assert!(!registry.allows_in_memory_fallback());

        let query = SearchQuery::new("Article", "rust");
        let err = registry.search(&query, None).await.unwrap_err();
        assert!(err.to_string().contains("strict production"));

        let engine = Arc::new(InMemorySearchEngine::new());
        engine.index_document("Article", serde_json::json!({ "title": "Rust Guide" }));
        let explicit = SearchRegistry::with_in_memory_engine(engine).strict_production();
        let hits = explicit.search(&query, None).await.unwrap();
        assert_eq!(hits.total, 1);
    }
}
