//! Per-request anti-N+1 batch loading infrastructure: [`BatchKey`],
//! [`RelationBatchLoader`], and [`BatchLoaderRegistry`].

use std::collections::BTreeMap;
use std::fmt;
use std::sync::{Arc, Mutex};

use crate::error::{MeridiasBeaconError, Result};
use crate::execution::GraphQLObject;

use super::ModelRegistry;
use super::models_loader::{LoadedRelation, ModelsLoader};
use super::relations::{extract_object_field_json, key_to_string};

/// Deterministic batch key scoped to `(parent_type, field_name, relation, canonical_args, selection_hash)`.
///
/// Ensures sibling fields with different arguments or selection sets never collide while
/// identical relation fields across a cohort share one [`RelationBatchLoader`].
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct BatchKey {
    /// Parent GraphQL / model type name (e.g. `"User"`).
    pub parent_type: String,
    /// GraphQL field name (or response alias) being resolved.
    pub field_name: String,
    /// Target relation name (e.g. `"posts"`).
    pub relation: String,
    /// Canonicalized JSON string of field arguments affecting the query.
    pub canonical_args: String,
    /// Deterministic selection-set signature (or loader discriminator such as `"count"`, `"aggregate:SUM:votes"`).
    pub selection_hash: String,
}

impl BatchKey {
    /// Builds a deterministic [`BatchKey`].
    #[must_use]
    pub fn new(
        parent_type: impl Into<String>,
        field_name: impl Into<String>,
        relation: impl Into<String>,
        canonical_args: impl Into<String>,
        selection_hash: impl Into<String>,
    ) -> Self {
        Self {
            parent_type: parent_type.into(),
            field_name: field_name.into(),
            relation: relation.into(),
            canonical_args: canonical_args.into(),
            selection_hash: selection_hash.into(),
        }
    }
}

/// Executes a [`ModelsLoader`] once per cohort of parent objects and caches results by parent key
/// for O(1) lookup during field resolution.
pub struct RelationBatchLoader {
    loader: Arc<dyn ModelsLoader>,
    cache: Mutex<BTreeMap<String, LoadedRelation>>,
}

impl fmt::Debug for RelationBatchLoader {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let cached_count = self.cache.lock().map(|g| g.len()).unwrap_or(0);
        f.debug_struct("RelationBatchLoader")
            .field("loader", &self.loader)
            .field("cached_entries", &cached_count)
            .finish()
    }
}

impl RelationBatchLoader {
    /// Creates a new [`RelationBatchLoader`] backed by `loader`.
    #[must_use]
    pub fn new(loader: Arc<dyn ModelsLoader>) -> Self {
        Self {
            loader,
            cache: Mutex::new(BTreeMap::new()),
        }
    }

    /// Batch-loads the relation for all uncached parents in `parents` in a single `ModelsLoader::load`
    /// call and stores the results in this loader's cache.
    pub async fn load_cohort(
        &self,
        parents: &[Arc<dyn GraphQLObject>],
        parent_key_col: &str,
        models: &ModelRegistry,
    ) -> Result<()> {
        if parents.is_empty() {
            return Ok(());
        }

        let mut missing: Vec<(String, Arc<dyn GraphQLObject>)> = Vec::new();
        {
            let guard = self.cache.lock().map_err(|_| {
                MeridiasBeaconError::Execution("RelationBatchLoader cache lock poisoned".to_owned())
            })?;
            let mut seen_in_batch = std::collections::HashSet::new();
            for parent in parents {
                let k = parent_cache_key(parent.as_ref(), parent_key_col);
                if !guard.contains_key(&k) && seen_in_batch.insert(k.clone()) {
                    missing.push((k, Arc::clone(parent)));
                }
            }
        }

        if missing.is_empty() {
            return Ok(());
        }

        let missing_objs: Vec<Arc<dyn GraphQLObject>> =
            missing.iter().map(|(_, obj)| Arc::clone(obj)).collect();
        let loaded = self.loader.load(&missing_objs, models).await?;

        let mut guard = self.cache.lock().map_err(|_| {
            MeridiasBeaconError::Execution("RelationBatchLoader cache lock poisoned".to_owned())
        })?;
        for ((key, _), result) in missing.into_iter().zip(loaded) {
            guard.insert(key, result);
        }

        Ok(())
    }

    /// Looks up a previously batch-loaded result for `parent` in O(1).
    #[must_use]
    pub fn get(
        &self,
        parent: &dyn GraphQLObject,
        parent_key_col: &str,
    ) -> Option<LoadedRelation> {
        let key = parent_cache_key(parent, parent_key_col);
        self.cache
            .lock()
            .ok()
            .and_then(|guard| guard.get(&key).cloned())
    }

    /// Returns a cached result for `parent`, or falls back to loading `[parent]` on cache miss.
    pub async fn load_one(
        &self,
        parent: Arc<dyn GraphQLObject>,
        parent_key_col: &str,
        models: &ModelRegistry,
    ) -> Result<LoadedRelation> {
        if let Some(hit) = self.get(parent.as_ref(), parent_key_col) {
            return Ok(hit);
        }
        self.load_cohort(std::slice::from_ref(&parent), parent_key_col, models)
            .await?;
        self.get(parent.as_ref(), parent_key_col).ok_or_else(|| {
            MeridiasBeaconError::Execution(
                "RelationBatchLoader returned no entry for loaded parent.".to_owned(),
            )
        })
    }

    /// Returns all currently cached child objects across loaded parents (useful for priming
    /// multi-level sibling cohorts like `users -> posts -> comments`).
    #[must_use]
    pub fn collect_loaded_objects(&self) -> Vec<Arc<dyn GraphQLObject>> {
        let Ok(guard) = self.cache.lock() else {
            return Vec::new();
        };
        let mut out = Vec::new();
        for entry in guard.values() {
            match entry {
                LoadedRelation::Single(Some(obj)) => out.push(Arc::clone(obj)),
                LoadedRelation::Many(items) => out.extend(items.iter().cloned()),
                _ => {}
            }
        }
        out
    }
}

/// Per-GraphQL-request registry managing [`RelationBatchLoader`] instances keyed by [`BatchKey`].
///
/// Mirrors `Nuwave\Lighthouse\Execution\BatchLoader\BatchLoaderRegistry`.
#[derive(Clone, Default)]
pub struct BatchLoaderRegistry {
    loaders: Arc<Mutex<BTreeMap<BatchKey, Arc<RelationBatchLoader>>>>,
}

impl fmt::Debug for BatchLoaderRegistry {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let count = self.loaders.lock().map(|g| g.len()).unwrap_or(0);
        f.debug_struct("BatchLoaderRegistry")
            .field("active_loaders", &count)
            .finish()
    }
}

impl BatchLoaderRegistry {
    /// Creates an empty per-request [`BatchLoaderRegistry`].
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Returns the shared [`RelationBatchLoader`] for `key`, creating it via `factory` on first access.
    pub fn instance<F>(&self, key: BatchKey, factory: F) -> Arc<RelationBatchLoader>
    where
        F: FnOnce() -> Arc<dyn ModelsLoader>,
    {
        let mut guard = self
            .loaders
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        Arc::clone(
            guard
                .entry(key)
                .or_insert_with(|| Arc::new(RelationBatchLoader::new(factory()))),
        )
    }

    /// Looks up an already-registered [`RelationBatchLoader`] for `key`.
    #[must_use]
    pub fn get(&self, key: &BatchKey) -> Option<Arc<RelationBatchLoader>> {
        self.loaders
            .lock()
            .ok()
            .and_then(|guard| guard.get(key).cloned())
    }

    /// Gets or creates the loader for `key` and primes its cache for the entire `parents` cohort.
    pub async fn prime_cohort(
        &self,
        key: BatchKey,
        loader: Arc<dyn ModelsLoader>,
        parents: &[Arc<dyn GraphQLObject>],
        parent_key_col: &str,
        models: &ModelRegistry,
    ) -> Result<Arc<RelationBatchLoader>> {
        let batch_loader = self.instance(key, || loader);
        batch_loader
            .load_cohort(parents, parent_key_col, models)
            .await?;
        Ok(batch_loader)
    }

    /// Clears all loaders from this registry.
    pub fn clear(&self) {
        if let Ok(mut guard) = self.loaders.lock() {
            guard.clear();
        }
    }

    /// Returns the number of distinct [`BatchKey`] loaders registered in this request.
    #[must_use]
    pub fn len(&self) -> usize {
        self.loaders.lock().map(|g| g.len()).unwrap_or(0)
    }

    /// Returns `true` when no loaders have been registered yet.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

fn parent_cache_key(parent: &dyn GraphQLObject, key_col: &str) -> String {
    let val = extract_object_field_json(parent, key_col);
    if !val.is_null() {
        return format!("{}:{key_col}:{}", parent.type_name(), key_to_string(&val));
    }
    // Fallback to pointer address when a parent lacks the key field (e.g. MorphTo with composite/no PK).
    format!("{}:ptr:{:p}", parent.type_name(), parent as *const dyn GraphQLObject)
}
