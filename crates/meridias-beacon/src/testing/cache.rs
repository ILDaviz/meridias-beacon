//! Schema cache refresh helper (`RefreshesSchemaCache`) for tests.

use std::path::{Path, PathBuf};

use laravel::Application;

use crate::ast::ASTCache;
use crate::config::MeridiasBeaconConfig;
use crate::error::Result;

/// Helper that clears cached schema AST artifacts between or around tests.
///
/// Mirrors `Nuwave\Lighthouse\Testing\RefreshesSchemaCache`.
#[derive(Debug, Clone)]
pub struct RefreshesSchemaCache {
    path: PathBuf,
}

impl RefreshesSchemaCache {
    /// Creates a [`RefreshesSchemaCache`] targeting the given cache file `path`.
    #[must_use]
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Self { path: path.into() }
    }

    /// Creates a [`RefreshesSchemaCache`] targeting [`MeridiasBeaconConfig::schema_cache`].
    #[must_use]
    pub fn from_config(config: &MeridiasBeaconConfig) -> Self {
        Self::new(config.schema_cache.path.clone())
    }

    /// Creates a [`RefreshesSchemaCache`] from an application's [`MeridiasBeaconConfig`].
    #[must_use]
    pub fn from_app(app: &Application) -> Self {
        Self::from_config(app.config().section::<MeridiasBeaconConfig>())
    }

    /// Returns the configured schema cache path.
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Synchronously clears the cached schema file if it exists.
    pub fn refresh_sync(&self) -> Result<()> {
        ASTCache::file(&self.path).clear_sync()
    }

    /// Clears the cached schema file if it exists.
    pub async fn refresh(&self) -> Result<()> {
        ASTCache::file(&self.path).clear().await
    }

    /// Clears the schema cache configured on `app`.
    pub async fn clear_for_app(app: &Application) -> Result<()> {
        Self::from_app(app).refresh().await
    }

    /// Clears the cache immediately and returns an RAII guard that clears it again on drop.
    pub fn guard(path: impl Into<PathBuf>) -> Result<SchemaCacheGuard> {
        let refresher = Self::new(path);
        refresher.refresh_sync()?;
        Ok(SchemaCacheGuard { refresher })
    }
}

/// RAII guard returned by [`RefreshesSchemaCache::guard`] that cleans up the schema cache on drop.
#[derive(Debug)]
pub struct SchemaCacheGuard {
    refresher: RefreshesSchemaCache,
}

impl Drop for SchemaCacheGuard {
    fn drop(&mut self) {
        let _ = self.refresher.refresh_sync();
    }
}
