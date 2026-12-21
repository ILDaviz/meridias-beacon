//! Schema AST caching (file-backed and `laravel::cache` store-backed).

use std::collections::BTreeMap;
use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::Value as JsonValue;

use crate::ast::DocumentAST;
use crate::config::MeridiasBeaconConfig;
use crate::error::{MeridiasBeaconError, Result};

const DEFAULT_CACHE_KEY: &str = "beacon:ast_cache";
const DEFAULT_LARAVEL_CACHE_TTL: Duration = Duration::from_secs(365 * 24 * 60 * 60);

/// Serializable snapshot of a compiled/manipulated schema AST and Lighthouse metadata.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CachedAST {
    /// Source fingerprint used by callers to detect schema source changes.
    pub fingerprint: String,
    /// Expanded GraphQL SDL string.
    pub sdl: String,
    /// Lighthouse metadata collected during AST manipulation.
    pub metadata: BTreeMap<String, JsonValue>,
}

impl CachedAST {
    /// Captures a [`CachedAST`] snapshot from an expanded [`DocumentAST`].
    #[must_use]
    pub fn from_document(document: &DocumentAST, fingerprint: impl Into<String>) -> Self {
        Self {
            fingerprint: fingerprint.into(),
            sdl: document.to_sdl(),
            metadata: document.metadata.clone(),
        }
    }

    /// Reconstructs a [`DocumentAST`] from this cached snapshot.
    pub fn into_document(&self) -> Result<DocumentAST> {
        let mut document = DocumentAST::from_raw_sdl(&self.sdl)?;
        document.metadata = self.metadata.clone();
        document
            .metadata
            .entry(crate::ast::document::USER_DIRECTIVES_METADATA_KEY.to_owned())
            .or_insert_with(|| JsonValue::Array(Vec::new()));
        Ok(document)
    }
}

#[derive(Clone)]
enum CacheBackend {
    File(PathBuf),
    LaravelStore {
        store: Option<String>,
        key: String,
        ttl: Duration,
    },
    LaravelRepository {
        repository: laravel::cache::Repository,
        key: String,
        ttl: Duration,
    },
}

impl fmt::Debug for CacheBackend {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::File(path) => f.debug_tuple("File").field(path).finish(),
            Self::LaravelStore { store, key, ttl } => f
                .debug_struct("LaravelStore")
                .field("store", store)
                .field("key", key)
                .field("ttl", ttl)
                .finish(),
            Self::LaravelRepository {
                repository,
                key,
                ttl,
            } => f
                .debug_struct("LaravelRepository")
                .field("store", &repository.name())
                .field("key", key)
                .field("ttl", ttl)
                .finish(),
        }
    }
}

/// Persistent cache for expanded [`DocumentAST`] snapshots.
///
/// Supports both local filesystem storage (`MeridiasBeaconConfig::schema_cache.path`)
/// and `laravel::cache` stores.
#[derive(Debug, Clone)]
pub struct ASTCache {
    backend: CacheBackend,
}

impl ASTCache {
    /// Creates a file-backed [`ASTCache`] at `path`.
    #[must_use]
    pub fn file(path: impl Into<PathBuf>) -> Self {
        Self {
            backend: CacheBackend::File(path.into()),
        }
    }

    /// Creates a file-backed [`ASTCache`] from [`MeridiasBeaconConfig::schema_cache`].
    #[must_use]
    pub fn from_config(config: &MeridiasBeaconConfig) -> Self {
        Self::file(config.schema_cache.path.clone())
    }

    /// Creates a [`ASTCache`] backed by a named `laravel::cache` store (or the default
    /// store when `store` is `None`), using the current Laravel application context.
    #[must_use]
    pub fn laravel(store: Option<String>, key: impl Into<String>) -> Self {
        Self {
            backend: CacheBackend::LaravelStore {
                store,
                key: key.into(),
                ttl: DEFAULT_LARAVEL_CACHE_TTL,
            },
        }
    }

    /// Creates an [`ASTCache`] backed by the default `laravel::cache` store.
    #[must_use]
    pub fn laravel_default() -> Self {
        Self::laravel(None, DEFAULT_CACHE_KEY)
    }

    /// Creates an [`ASTCache`] backed by an explicit [`laravel::cache::Repository`].
    #[must_use]
    pub fn with_repository(
        repository: laravel::cache::Repository,
        key: impl Into<String>,
    ) -> Self {
        Self {
            backend: CacheBackend::LaravelRepository {
                repository,
                key: key.into(),
                ttl: DEFAULT_LARAVEL_CACHE_TTL,
            },
        }
    }

    /// Sets the TTL used when writing to a `laravel::cache` store.
    #[must_use]
    pub fn with_ttl(mut self, ttl: Duration) -> Self {
        match &mut self.backend {
            CacheBackend::File(_) => {}
            CacheBackend::LaravelStore { ttl: current, .. }
            | CacheBackend::LaravelRepository { ttl: current, .. } => {
                *current = ttl;
            }
        }
        self
    }

    /// Reads the cached [`CachedAST`] if present.
    pub async fn get(&self) -> Result<Option<CachedAST>> {
        match &self.backend {
            CacheBackend::File(path) => read_file_cache(path),
            CacheBackend::LaravelStore {
                store: Some(name),
                key,
                ..
            } => {
                let repo = laravel::cache::store(name).map_err(map_laravel_err)?;
                repo.get::<CachedAST>(key).await.map_err(map_laravel_err)
            }
            CacheBackend::LaravelStore {
                store: None, key, ..
            } => laravel::cache::get::<CachedAST>(key)
                .await
                .map_err(map_laravel_err),
            CacheBackend::LaravelRepository {
                repository, key, ..
            } => repository
                .get::<CachedAST>(key)
                .await
                .map_err(map_laravel_err),
        }
    }

    /// Writes `cached` to the cache backend.
    pub async fn put(&self, cached: &CachedAST) -> Result<()> {
        match &self.backend {
            CacheBackend::File(path) => write_file_cache(path, cached),
            CacheBackend::LaravelStore {
                store: Some(name),
                key,
                ttl,
            } => {
                let repo = laravel::cache::store(name).map_err(map_laravel_err)?;
                repo.put(key, cached, *ttl).await.map_err(map_laravel_err)
            }
            CacheBackend::LaravelStore {
                store: None,
                key,
                ttl,
            } => laravel::cache::put(key, cached, *ttl)
                .await
                .map_err(map_laravel_err),
            CacheBackend::LaravelRepository {
                repository,
                key,
                ttl,
            } => repository
                .put(key, cached, *ttl)
                .await
                .map_err(map_laravel_err),
        }
    }

    /// Clears/invalidates the cached AST entry.
    pub async fn clear(&self) -> Result<()> {
        match &self.backend {
            CacheBackend::File(path) => clear_file_cache(path),
            CacheBackend::LaravelStore {
                store: Some(name),
                key,
                ..
            } => {
                let repo = laravel::cache::store(name).map_err(map_laravel_err)?;
                let _ = repo.forget(key).await.map_err(map_laravel_err)?;
                Ok(())
            }
            CacheBackend::LaravelStore {
                store: None, key, ..
            } => {
                let _ = laravel::cache::forget(key).await.map_err(map_laravel_err)?;
                Ok(())
            }
            CacheBackend::LaravelRepository {
                repository, key, ..
            } => {
                let _ = repository.forget(key).await.map_err(map_laravel_err)?;
                Ok(())
            }
        }
    }

    /// Alias for [`Self::clear`].
    pub async fn invalidate(&self) -> Result<()> {
        self.clear().await
    }

    /// Synchronous read helper for file-backed caches.
    pub fn get_sync(&self) -> Result<Option<CachedAST>> {
        match &self.backend {
            CacheBackend::File(path) => read_file_cache(path),
            _ => Err(MeridiasBeaconError::invalid_driver(
                "Synchronous ASTCache access is only supported for file-backed caches",
            )),
        }
    }

    /// Synchronous write helper for file-backed caches.
    pub fn put_sync(&self, cached: &CachedAST) -> Result<()> {
        match &self.backend {
            CacheBackend::File(path) => write_file_cache(path, cached),
            _ => Err(MeridiasBeaconError::invalid_driver(
                "Synchronous ASTCache access is only supported for file-backed caches",
            )),
        }
    }

    /// Synchronous clear helper for file-backed caches.
    pub fn clear_sync(&self) -> Result<()> {
        match &self.backend {
            CacheBackend::File(path) => clear_file_cache(path),
            _ => Err(MeridiasBeaconError::invalid_driver(
                "Synchronous ASTCache access is only supported for file-backed caches",
            )),
        }
    }
}

fn map_laravel_err(err: laravel::Error) -> MeridiasBeaconError {
    MeridiasBeaconError::internal(err.to_string())
}

fn read_file_cache(path: &Path) -> Result<Option<CachedAST>> {
    if !path.exists() {
        return Ok(None);
    }
    let contents = fs::read_to_string(path)?;
    let cached: CachedAST = serde_json::from_str(&contents)?;
    Ok(Some(cached))
}

fn write_file_cache(path: &Path, cached: &CachedAST) -> Result<()> {
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent)?;
    }
    let json = serde_json::to_string_pretty(cached)?;
    fs::write(path, json)?;
    Ok(())
}

fn clear_file_cache(path: &Path) -> Result<()> {
    if path.exists() {
        fs::remove_file(path)?;
    }
    Ok(())
}
