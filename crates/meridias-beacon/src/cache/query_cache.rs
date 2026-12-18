//! Query document cache and tagged field-result cache backed by `laravel::cache`
//! with an integrated tag index and in-memory fallback store.

use std::collections::{BTreeSet, HashMap};
use std::fmt;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};

use apollo_compiler::validation::{Valid, WithErrors};
use apollo_compiler::{ExecutableDocument, Schema};
use laravel::context::Context;
use serde::Serialize;
use serde::de::DeserializeOwned;

use crate::config::QueryCacheConfig;
use crate::error::{MeridiasBeaconError, Result};

const DEFAULT_INDEFINITE_TTL: Duration = Duration::from_secs(365 * 24 * 60 * 60);

struct CachedDocumentEntry {
    document: Arc<Valid<ExecutableDocument>>,
    expires_at: Option<Instant>,
    access_seq: AtomicU64,
}

#[derive(Default)]
struct DocumentCacheState {
    documents: HashMap<u128, CachedDocumentEntry>,
    seq_counter: AtomicU64,
}

impl DocumentCacheState {
    fn next_seq(&self) -> u64 {
        self.seq_counter.fetch_add(1, Ordering::Relaxed).wrapping_add(1)
    }

    fn prune_expired_documents(&mut self, now: Instant) -> usize {
        let before = self.documents.len();
        self.documents
            .retain(|_, entry| !entry.expires_at.is_some_and(|exp| now >= exp));
        before.saturating_sub(self.documents.len())
    }

    fn evict_lru_document(&mut self) {
        if let Some(oldest_key) = self
            .documents
            .iter()
            .min_by_key(|(_, entry)| entry.access_seq.load(Ordering::Relaxed))
            .map(|(k, _)| *k)
        {
            self.documents.remove(&oldest_key);
        }
    }
}

#[derive(Clone)]
struct FallbackEntry {
    json: String,
    expires_at: Option<Instant>,
    access_seq: u64,
}

#[derive(Default)]
struct QueryCacheState {
    fallback_entries: HashMap<String, FallbackEntry>,
    tag_to_keys: HashMap<String, BTreeSet<String>>,
    key_to_tags: HashMap<String, BTreeSet<String>>,
    all_keys: BTreeSet<String>,
    seq_counter: u64,
}

impl QueryCacheState {
    fn next_seq(&mut self) -> u64 {
        self.seq_counter = self.seq_counter.wrapping_add(1);
        self.seq_counter
    }

    fn prune_expired_fallback_entries(&mut self, now: Instant) -> usize {
        let expired: Vec<String> = self
            .fallback_entries
            .iter()
            .filter(|&(_, entry)| entry.expires_at.is_some_and(|exp| now >= exp))
            .map(|(k, _)| k.clone())
            .collect();
        let count = expired.len();
        for key in expired {
            self.remove_key(&key);
        }
        count
    }

    fn evict_lru_fallback_entry(&mut self) {
        if let Some(oldest_key) = self
            .fallback_entries
            .iter()
            .min_by_key(|(_, entry)| entry.access_seq)
            .map(|(k, _)| k.clone())
        {
            self.remove_key(&oldest_key);
        }
    }
    fn record_key(&mut self, key: &str, tags: &[String]) {
        // Clear any stale tag associations for this key before re-indexing.
        self.untrack_key_tags(key);
        self.all_keys.insert(key.to_owned());

        let mut new_tags = BTreeSet::new();
        for tag in tags {
            if tag.is_empty() {
                continue;
            }
            self.tag_to_keys
                .entry(tag.clone())
                .or_default()
                .insert(key.to_owned());
            new_tags.insert(tag.clone());
        }
        if !new_tags.is_empty() {
            self.key_to_tags.insert(key.to_owned(), new_tags);
        }
    }

    fn untrack_key_tags(&mut self, key: &str) {
        if let Some(old_tags) = self.key_to_tags.remove(key) {
            for tag in old_tags {
                if let Some(keys) = self.tag_to_keys.get_mut(&tag) {
                    keys.remove(key);
                    if keys.is_empty() {
                        self.tag_to_keys.remove(&tag);
                    }
                }
            }
        }
    }

    fn remove_key(&mut self, key: &str) -> bool {
        self.untrack_key_tags(key);
        self.all_keys.remove(key);
        self.fallback_entries.remove(key).is_some()
    }

    fn drain_keys_for_tags(&mut self, tags: &[String]) -> Vec<String> {
        let mut collected = BTreeSet::new();
        for tag in tags {
            if let Some(keys) = self.tag_to_keys.remove(tag) {
                for key in keys {
                    collected.insert(key);
                }
            }
        }

        let out: Vec<String> = collected.into_iter().collect();
        for key in &out {
            self.untrack_key_tags(key);
            self.all_keys.remove(key);
            self.fallback_entries.remove(key);
        }
        out
    }
}

/// Controls how [`QueryCache`] handles field-result cache operations when no active
/// `laravel::context::Context` (and no explicit [`laravel::cache::Repository`]) is present.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CacheFallbackMode {
    /// Falls back to an in-process memory store outside an active Laravel context.
    ///
    /// This is the default for [`QueryCache::new`] / [`QueryCache::default`] so standalone
    /// unit tests and offline tools continue working ergonomically without an HTTP context.
    #[default]
    AllowInMemoryFallback,
    /// Requires an active `laravel::context::Context` (or an explicit
    /// [`laravel::cache::Repository`]), returning an explicit error instead of silently
    /// masking a missing context in strict production deployments.
    StrictContext,
}

/// Shared GraphQL query document and field-result cache.
///
/// Honors [`QueryCacheConfig`] for parsed executable document caching (`enable`, `ttl`)
/// and field-result caching (`store`, `ttl`). When executing inside a booted
/// `laravel::Application` context (or with an explicit `laravel::cache::Repository`),
/// field values are stored in `laravel::cache` (so Laravel cache drivers and
/// `app.travel(...)` mock clocks work seamlessly), while a synchronized tag index ensures
/// deterministic tag invalidation via `@clearCache` across all drivers.
///
/// Outside an application context, [`CacheFallbackMode::AllowInMemoryFallback`] (the
/// default) uses an in-memory fallback store for test ergonomics; configure
/// [`CacheFallbackMode::StrictContext`] (via [`QueryCache::strict`],
/// [`QueryCache::with_fallback_mode`], or [`QueryCache::with_strict_context`]) or run
/// execution in non-debug production mode (`debug = false` / `MeridiasBeaconConfig::debug == 0`)
/// to fail explicitly rather than masking a missing `laravel::context::Context`.
#[derive(Clone)]
pub struct QueryCache {
    config: QueryCacheConfig,
    repository: Option<laravel::cache::Repository>,
    fallback_mode: CacheFallbackMode,
    docs: Arc<RwLock<DocumentCacheState>>,
    state: Arc<Mutex<QueryCacheState>>,
}

impl fmt::Debug for QueryCache {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let doc_count = self.docs.read().map_or(0, |s| s.documents.len());
        let key_count = self.state.lock().map_or(0, |s| s.all_keys.len());
        f.debug_struct("QueryCache")
            .field("config", &self.config)
            .field("store_override", &self.repository.as_ref().map(|r| r.name()))
            .field("fallback_mode", &self.fallback_mode)
            .field("cached_documents", &doc_count)
            .field("tracked_keys", &key_count)
            .finish()
    }
}

impl Default for QueryCache {
    fn default() -> Self {
        Self::new(QueryCacheConfig::default())
    }
}

impl QueryCache {
    /// Creates a [`QueryCache`] configured by `config` using [`CacheFallbackMode::AllowInMemoryFallback`].
    #[must_use]
    pub fn new(config: QueryCacheConfig) -> Self {
        Self {
            config,
            repository: None,
            fallback_mode: CacheFallbackMode::AllowInMemoryFallback,
            docs: Arc::new(RwLock::new(DocumentCacheState::default())),
            state: Arc::new(Mutex::new(QueryCacheState::default())),
        }
    }

    /// Creates a [`QueryCache`] configured by `config` with [`CacheFallbackMode::StrictContext`]
    /// enabled so missing `laravel::context::Context` errors are never silently masked.
    #[must_use]
    pub fn strict(config: QueryCacheConfig) -> Self {
        Self {
            config,
            repository: None,
            fallback_mode: CacheFallbackMode::StrictContext,
            docs: Arc::new(RwLock::new(DocumentCacheState::default())),
            state: Arc::new(Mutex::new(QueryCacheState::default())),
        }
    }

    /// Creates a [`QueryCache`] with document caching disabled.
    #[must_use]
    pub fn disabled() -> Self {
        Self::new(QueryCacheConfig {
            enable: false,
            ..QueryCacheConfig::default()
        })
    }

    /// Creates a [`QueryCache`] targeting a named `laravel::cache` store.
    #[must_use]
    pub fn with_store(store: impl Into<String>) -> Self {
        Self::new(QueryCacheConfig {
            store: Some(store.into()),
            ..QueryCacheConfig::default()
        })
    }

    /// Creates a [`QueryCache`] backed by an explicit [`laravel::cache::Repository`].
    #[must_use]
    pub fn with_repository(
        repository: laravel::cache::Repository,
        config: QueryCacheConfig,
    ) -> Self {
        Self {
            config,
            repository: Some(repository),
            fallback_mode: CacheFallbackMode::AllowInMemoryFallback,
            docs: Arc::new(RwLock::new(DocumentCacheState::default())),
            state: Arc::new(Mutex::new(QueryCacheState::default())),
        }
    }

    /// Configures the [`CacheFallbackMode`] used when no Laravel `Context` is active.
    #[must_use]
    pub const fn with_fallback_mode(mut self, mode: CacheFallbackMode) -> Self {
        self.fallback_mode = mode;
        self
    }

    /// Convenience toggle for [`CacheFallbackMode::StrictContext`] (`true`) vs
    /// [`CacheFallbackMode::AllowInMemoryFallback`] (`false`).
    #[must_use]
    pub const fn with_strict_context(mut self, strict: bool) -> Self {
        self.fallback_mode = if strict {
            CacheFallbackMode::StrictContext
        } else {
            CacheFallbackMode::AllowInMemoryFallback
        };
        self
    }

    /// Returns the configured [`CacheFallbackMode`].
    #[must_use]
    pub const fn fallback_mode(&self) -> CacheFallbackMode {
        self.fallback_mode
    }

    /// Returns `true` when [`CacheFallbackMode::StrictContext`] is enabled.
    #[must_use]
    pub const fn is_strict_context(&self) -> bool {
        matches!(self.fallback_mode, CacheFallbackMode::StrictContext)
    }

    /// Overrides the default cache TTL in seconds (`None` caches indefinitely).
    #[must_use]
    pub const fn with_ttl(mut self, ttl: Option<u64>) -> Self {
        self.config.ttl = ttl;
        self
    }

    /// Returns the active [`QueryCacheConfig`].
    #[must_use]
    pub const fn config(&self) -> &QueryCacheConfig {
        &self.config
    }

    /// Returns `true` if parsed executable document caching is enabled.
    #[must_use]
    pub const fn is_enabled(&self) -> bool {
        self.config.enable
    }

    /// Looks up a previously parsed & validated [`ExecutableDocument`] for
    /// `(schema_fingerprint, query)` when document caching is enabled.
    #[must_use]
    pub fn get_document(
        &self,
        schema_fingerprint: &str,
        query: &str,
    ) -> Option<Valid<ExecutableDocument>> {
        self.get_document_arc(schema_fingerprint, query)
            .map(|arc| (*arc).clone())
    }

    /// Zero-clone `Arc` lookup for a cached [`Valid<ExecutableDocument>`] using a shared read lock.
    #[must_use]
    pub(crate) fn get_document_arc(
        &self,
        schema_fingerprint: &str,
        query: &str,
    ) -> Option<Arc<Valid<ExecutableDocument>>> {
        if !self.config.enable {
            return None;
        }
        let doc_key = document_cache_key(schema_fingerprint, query);
        let expired = {
            let guard = self.docs.read().ok()?;
            let entry = guard.documents.get(&doc_key)?;
            if entry
                .expires_at
                .is_some_and(|exp| Instant::now() >= exp)
            {
                true
            } else {
                let seq = guard.next_seq();
                entry.access_seq.store(seq, Ordering::Relaxed);
                return Some(Arc::clone(&entry.document));
            }
        };
        if expired && let Ok(mut guard) = self.docs.write() {
            let now = Instant::now();
            if guard
                .documents
                .get(&doc_key)
                .is_some_and(|e| e.expires_at.is_some_and(|exp| now >= exp))
            {
                guard.documents.remove(&doc_key);
            }
        }
        None
    }

    /// Stores a parsed & validated [`ExecutableDocument`] for `(schema_fingerprint, query)`
    /// when document caching is enabled, purging expired documents and enforcing `max_documents`
    /// via LRU eviction.
    pub fn put_document(
        &self,
        schema_fingerprint: &str,
        query: &str,
        document: Valid<ExecutableDocument>,
    ) {
        self.put_document_arc(schema_fingerprint, query, Arc::new(document));
    }

    /// Stores a shared `Arc<Valid<ExecutableDocument>>` in the document cache.
    pub(crate) fn put_document_arc(
        &self,
        schema_fingerprint: &str,
        query: &str,
        document: Arc<Valid<ExecutableDocument>>,
    ) {
        if !self.config.enable {
            return;
        }
        let ttl = self.config.ttl.map(Duration::from_secs);
        if ttl.is_some_and(|d| d.is_zero()) {
            return;
        }
        let now = Instant::now();
        let expires_at = ttl.map(|d| now + d);
        let doc_key = document_cache_key(schema_fingerprint, query);
        if let Ok(mut guard) = self.docs.write() {
            if self.config.max_documents > 0 && guard.documents.len() >= self.config.max_documents {
                guard.prune_expired_documents(now);
                while !guard.documents.contains_key(&doc_key)
                    && guard.documents.len() >= self.config.max_documents
                {
                    guard.evict_lru_document();
                }
            }
            let seq = guard.next_seq();
            guard.documents.insert(
                doc_key,
                CachedDocumentEntry {
                    document,
                    expires_at,
                    access_seq: AtomicU64::new(seq),
                },
            );
        }
    }

    /// Parses and validates `query` against `schema` without storing it in the document cache.
    pub fn parse_document_uncached(
        schema: &Valid<Schema>,
        query: &str,
    ) -> std::result::Result<Valid<ExecutableDocument>, Box<WithErrors<ExecutableDocument>>> {
        ExecutableDocument::parse_and_validate(schema, query, "query.graphql").map_err(Box::new)
    }

    /// Returns a cached [`Valid<ExecutableDocument>`] or parses & validates `query`
    /// against `schema`, storing valid documents when `QueryCacheConfig::enable` is `true`.
    pub fn get_or_parse_document(
        &self,
        schema: &Valid<Schema>,
        schema_fingerprint: &str,
        query: &str,
    ) -> std::result::Result<Valid<ExecutableDocument>, Box<WithErrors<ExecutableDocument>>> {
        if let Some(cached) = self.get_document(schema_fingerprint, query) {
            return Ok(cached);
        }
        let parsed = Self::parse_document_uncached(schema, query)?;
        self.put_document(schema_fingerprint, query, parsed.clone());
        Ok(parsed)
    }

    /// Clears all cached parsed executable documents.
    pub fn clear_documents(&self) {
        if let Ok(mut guard) = self.docs.write() {
            guard.documents.clear();
        }
    }

    /// Actively prunes all expired documents and fallback entries, returning the number removed.
    #[must_use]
    pub fn purge_expired(&self) -> usize {
        let now = Instant::now();
        let docs = self
            .docs
            .write()
            .map_or(0, |mut guard| guard.prune_expired_documents(now));
        let fallback = self
            .state
            .lock()
            .map_or(0, |mut guard| guard.prune_expired_fallback_entries(now));
        docs + fallback
    }

    /// Returns the number of currently stored non-expired parsed documents.
    #[must_use]
    pub fn document_count(&self) -> usize {
        self.docs.write().map_or(0, |mut guard| {
            guard.prune_expired_documents(Instant::now());
            guard.documents.len()
        })
    }

    /// Reads a cached field result by `key`.
    pub async fn get<T: DeserializeOwned>(&self, key: &str) -> Result<Option<T>> {
        self.get_with_strict(key, false).await
    }

    /// Reads a cached field result by `key`, optionally enforcing strict context presence
    /// (for non-debug production execution).
    pub(crate) async fn get_with_strict<T: DeserializeOwned>(
        &self,
        key: &str,
        strict_override: bool,
    ) -> Result<Option<T>> {
        if self.should_use_laravel_backend("get", strict_override)? {
            return self.laravel_get(key).await;
        }

        let raw = {
            let mut guard = self.lock_state()?;
            let now = Instant::now();
            let expired = guard
                .fallback_entries
                .get(key)
                .is_some_and(|entry| entry.expires_at.is_some_and(|exp| now >= exp));
            if expired {
                guard.remove_key(key);
                None
            } else if guard.fallback_entries.contains_key(key) {
                let seq = guard.next_seq();
                guard.fallback_entries.get_mut(key).map(|entry| {
                    entry.access_seq = seq;
                    entry.json.clone()
                })
            } else {
                None
            }
        };

        match raw {
            Some(json) => Ok(Some(serde_json::from_str(&json)?)),
            None => Ok(None),
        }
    }

    /// Returns `true` if `key` currently holds an unexpired cached entry.
    pub async fn has(&self, key: &str) -> Result<bool> {
        if self.should_use_laravel_backend("has", false)? {
            return self.laravel_has(key).await;
        }

        let mut guard = self.lock_state()?;
        let now = Instant::now();
        match guard.fallback_entries.get(key) {
            Some(entry) if entry.expires_at.is_some_and(|exp| now >= exp) => {
                guard.remove_key(key);
                Ok(false)
            }
            Some(_) => Ok(true),
            None => Ok(false),
        }
    }

    /// Stores a serializable field result under `key` with invalidation `tags` and
    /// optional `ttl` (falling back to `QueryCacheConfig::ttl`, or indefinite if both are `None`).
    ///
    /// A zero TTL removes any existing entry for `key` without storing a new one.
    pub async fn put<T: Serialize>(
        &self,
        key: &str,
        value: &T,
        tags: &[String],
        ttl: Option<Duration>,
    ) -> Result<()> {
        self.put_with_strict(key, value, tags, ttl, false).await
    }

    /// Stores a serializable field result under `key`, optionally enforcing strict context
    /// presence (for non-debug production execution).
    pub(crate) async fn put_with_strict<T: Serialize>(
        &self,
        key: &str,
        value: &T,
        tags: &[String],
        ttl: Option<Duration>,
        strict_override: bool,
    ) -> Result<()> {
        let effective_ttl = ttl.or_else(|| self.config.ttl.map(Duration::from_secs));
        if effective_ttl.is_some_and(|d| d.is_zero()) {
            let _ = self.forget_with_strict(key, strict_override).await?;
            return Ok(());
        }

        let json = serde_json::to_string(value)?;

        if self.should_use_laravel_backend("put", strict_override)? {
            let store_ttl = effective_ttl.unwrap_or(DEFAULT_INDEFINITE_TTL);
            self.laravel_put(key, value, store_ttl).await?;
            let mut guard = self.lock_state()?;
            guard.record_key(key, tags);
            return Ok(());
        }

        let now = Instant::now();
        let expires_at = effective_ttl.map(|d| now + d);
        let mut guard = self.lock_state()?;
        guard.prune_expired_fallback_entries(now);
        if self.config.max_entries > 0 {
            while !guard.fallback_entries.contains_key(key)
                && guard.fallback_entries.len() >= self.config.max_entries
            {
                guard.evict_lru_fallback_entry();
            }
        }
        let seq = guard.next_seq();
        guard.record_key(key, tags);
        guard.fallback_entries.insert(
            key.to_owned(),
            FallbackEntry {
                json,
                expires_at,
                access_seq: seq,
            },
        );
        Ok(())
    }

    /// Removes a single cached key and returns `true` if it was tracked or present.
    pub async fn forget(&self, key: &str) -> Result<bool> {
        self.forget_with_strict(key, false).await
    }

    async fn forget_with_strict(&self, key: &str, strict_override: bool) -> Result<bool> {
        let use_laravel = self.should_use_laravel_backend("forget", strict_override)?;
        let had_in_fallback = {
            let mut guard = self.lock_state()?;
            let tracked = guard.all_keys.contains(key);
            guard.remove_key(key) || tracked
        };

        if use_laravel {
            let removed = self.laravel_forget(key).await?;
            return Ok(removed || had_in_fallback);
        }

        Ok(had_in_fallback)
    }

    /// Invalidates all cached entries associated with any tag in `tags`, returning
    /// the number of invalidated keys.
    pub async fn flush_tags(&self, tags: &[String]) -> Result<usize> {
        self.flush_tags_with_strict(tags, false).await
    }

    /// Invalidates all cached entries associated with any tag in `tags`, optionally
    /// enforcing strict context presence.
    pub(crate) async fn flush_tags_with_strict(
        &self,
        tags: &[String],
        strict_override: bool,
    ) -> Result<usize> {
        if tags.is_empty() {
            return Ok(0);
        }
        let use_laravel = self.should_use_laravel_backend("flush_tags", strict_override)?;

        let keys = {
            let mut guard = self.lock_state()?;
            guard.drain_keys_for_tags(tags)
        };

        if use_laravel {
            for key in &keys {
                let _ = self.laravel_forget(key).await?;
            }
        }

        Ok(keys.len())
    }

    /// Clears all cached documents and all tracked field-result entries.
    pub async fn clear(&self) -> Result<()> {
        let use_laravel = self.should_use_laravel_backend("clear", false)?;
        if let Ok(mut doc_guard) = self.docs.write() {
            doc_guard.documents.clear();
        }
        let keys = {
            let mut guard = self.lock_state()?;
            let keys: Vec<String> = guard.all_keys.iter().cloned().collect();
            guard.fallback_entries.clear();
            guard.tag_to_keys.clear();
            guard.key_to_tags.clear();
            guard.all_keys.clear();
            keys
        };

        if use_laravel {
            for key in &keys {
                let _ = self.laravel_forget(key).await?;
            }
        }

        Ok(())
    }

    /// Returns all currently tracked cache keys associated with `tag`.
    #[must_use]
    pub fn keys_for_tag(&self, tag: &str) -> Vec<String> {
        self.state.lock().map_or_else(
            |_| Vec::new(),
            |guard| {
                guard
                    .tag_to_keys
                    .get(tag)
                    .map(|keys| keys.iter().cloned().collect())
                    .unwrap_or_default()
            },
        )
    }

    /// Returns the number of currently tracked non-expired field-result cache keys.
    #[must_use]
    pub fn entry_count(&self) -> usize {
        self.state.lock().map_or(0, |mut guard| {
            guard.prune_expired_fallback_entries(Instant::now());
            guard.all_keys.len()
        })
    }

    fn should_use_laravel_backend(&self, operation: &str, strict_override: bool) -> Result<bool> {
        if self.repository.is_some() || Context::current().is_some() {
            return Ok(true);
        }
        if self.is_strict_context() || strict_override {
            return Err(MeridiasBeaconError::internal(format!(
                "QueryCache::{operation} requires an active `laravel::context::Context` (or explicit `laravel::cache::Repository`) when strict context mode is enabled"
            )));
        }
        Ok(false)
    }

    fn lock_state(&self) -> Result<std::sync::MutexGuard<'_, QueryCacheState>> {
        self.state
            .lock()
            .map_err(|_| MeridiasBeaconError::internal("QueryCache state lock poisoned"))
    }

    fn resolve_repository(&self) -> Result<Option<laravel::cache::Repository>> {
        if let Some(repo) = &self.repository {
            return Ok(Some(repo.clone()));
        }
        if let Some(store_name) = &self.config.store {
            let repo = laravel::cache::store(store_name).map_err(map_cache_err)?;
            return Ok(Some(repo));
        }
        Ok(None)
    }

    async fn laravel_get<T: DeserializeOwned>(&self, key: &str) -> Result<Option<T>> {
        match self.resolve_repository()? {
            Some(repo) => repo.get::<T>(key).await.map_err(map_cache_err),
            None => laravel::cache::get::<T>(key).await.map_err(map_cache_err),
        }
    }

    async fn laravel_has(&self, key: &str) -> Result<bool> {
        match self.resolve_repository()? {
            Some(repo) => repo.has(key).await.map_err(map_cache_err),
            None => laravel::cache::has(key).await.map_err(map_cache_err),
        }
    }

    async fn laravel_put<T: Serialize>(
        &self,
        key: &str,
        value: &T,
        ttl: Duration,
    ) -> Result<()> {
        match self.resolve_repository()? {
            Some(repo) => repo.put(key, value, ttl).await.map_err(map_cache_err),
            None => laravel::cache::put(key, value, ttl)
                .await
                .map_err(map_cache_err),
        }
    }

    async fn laravel_forget(&self, key: &str) -> Result<bool> {
        match self.resolve_repository()? {
            Some(repo) => repo.forget(key).await.map_err(map_cache_err),
            None => laravel::cache::forget(key).await.map_err(map_cache_err),
        }
    }
}

fn document_cache_key(schema_fingerprint: &str, query: &str) -> u128 {
    const OFFSET_BASIS: u128 = 0x6c62_272e_07bb_0142_62b8_2175_6295_c58d;
    const PRIME: u128 = 0x0000_0000_0100_0000_0000_0000_0000_013b;
    let mut hash = OFFSET_BASIS;
    for &b in schema_fingerprint.as_bytes() {
        hash ^= u128::from(b);
        hash = hash.wrapping_mul(PRIME);
    }
    hash ^= 0xff;
    hash = hash.wrapping_mul(PRIME);
    for &b in query.as_bytes() {
        hash ^= u128::from(b);
        hash = hash.wrapping_mul(PRIME);
    }
    hash
}

fn map_cache_err(err: laravel::Error) -> MeridiasBeaconError {
    MeridiasBeaconError::internal(format!("QueryCache error: {err}"))
}
