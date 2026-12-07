//! Schema source providers (`FileSchemaSourceProvider` and `InMemorySchemaSourceProvider`).

use std::collections::BTreeMap;
use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};

use crate::error::{MeridiasBeaconError, Result};

/// Abstraction over where GraphQL `.graphql` schema files are read from.
///
/// Paths use `/` separators internally so relative `#import` and glob resolution
/// behave identically across Windows and Unix, and in both filesystem and
/// in-memory test providers.
pub trait SchemaSourceProvider: Send + Sync + fmt::Debug {
    /// Returns the normalized path of the root schema file.
    fn root_path(&self) -> &str;

    /// Reads the raw SDL contents of the file at `path`.
    fn read(&self, path: &str) -> Result<String>;

    /// Returns `true` if a schema source exists at `path`.
    fn exists(&self, path: &str) -> bool;

    /// Expands a glob pattern (e.g. `"types/*.graphql"`) into deterministically
    /// sorted normalized file paths.
    fn resolve_glob(&self, pattern: &str) -> Result<Vec<String>>;
}

/// Filesystem-backed [`SchemaSourceProvider`] reading `.graphql` files from disk.
#[derive(Debug, Clone)]
pub struct FileSchemaSourceProvider {
    root: String,
}

impl FileSchemaSourceProvider {
    /// Creates a provider rooted at `root_path` (e.g. `"graphql/schema.graphql"`).
    #[must_use]
    pub fn new(root_path: impl AsRef<Path>) -> Self {
        Self {
            root: normalize_path(&root_path.as_ref().to_string_lossy()),
        }
    }
}

impl SchemaSourceProvider for FileSchemaSourceProvider {
    fn root_path(&self) -> &str {
        &self.root
    }

    fn read(&self, path: &str) -> Result<String> {
        let normalized = normalize_path(path);
        fs::read_to_string(PathBuf::from(&normalized)).map_err(|err| {
            MeridiasBeaconError::definition(format!(
                "Failed to read GraphQL schema file `{normalized}`: {err}"
            ))
        })
    }

    fn exists(&self, path: &str) -> bool {
        Path::new(&normalize_path(path)).exists()
    }

    fn resolve_glob(&self, pattern: &str) -> Result<Vec<String>> {
        let normalized_pattern = normalize_path(pattern);
        let entries = glob::glob(&normalized_pattern).map_err(|err| {
            MeridiasBeaconError::definition(format!(
                "Invalid schema #import glob pattern `{normalized_pattern}`: {err}"
            ))
        })?;

        let mut matched = Vec::new();
        for entry in entries {
            let path = entry.map_err(|err| {
                MeridiasBeaconError::definition(format!(
                    "Error evaluating schema #import glob `{normalized_pattern}`: {err}"
                ))
            })?;
            if path.is_file() {
                matched.push(normalize_path(&path.to_string_lossy()));
            }
        }
        matched.sort();
        matched.dedup();
        Ok(matched)
    }
}

/// In-memory [`SchemaSourceProvider`] for inline schemas, tests, and virtual multi-file fixtures.
#[derive(Debug, Clone)]
pub struct InMemorySchemaSourceProvider {
    root: String,
    files: BTreeMap<String, String>,
}

impl InMemorySchemaSourceProvider {
    /// Creates an in-memory provider with a root schema file and SDL content.
    #[must_use]
    pub fn new(root_path: impl Into<String>, root_sdl: impl Into<String>) -> Self {
        let root = normalize_path(&root_path.into());
        let mut files = BTreeMap::new();
        files.insert(root.clone(), root_sdl.into());
        Self { root, files }
    }

    /// Adds (or replaces) a virtual `.graphql` file at `path`.
    #[must_use]
    pub fn with_file(mut self, path: impl Into<String>, sdl: impl Into<String>) -> Self {
        self.files.insert(normalize_path(&path.into()), sdl.into());
        self
    }

    /// Inserts a virtual `.graphql` file at `path`.
    pub fn insert(&mut self, path: impl Into<String>, sdl: impl Into<String>) {
        self.files.insert(normalize_path(&path.into()), sdl.into());
    }
}

impl SchemaSourceProvider for InMemorySchemaSourceProvider {
    fn root_path(&self) -> &str {
        &self.root
    }

    fn read(&self, path: &str) -> Result<String> {
        let normalized = normalize_path(path);
        self.files.get(&normalized).cloned().ok_or_else(|| {
            MeridiasBeaconError::definition(format!(
                "Schema file `{normalized}` not found in InMemorySchemaSourceProvider"
            ))
        })
    }

    fn exists(&self, path: &str) -> bool {
        self.files.contains_key(&normalize_path(path))
    }

    fn resolve_glob(&self, pattern: &str) -> Result<Vec<String>> {
        let normalized_pattern = normalize_path(pattern);
        let matcher = glob::Pattern::new(&normalized_pattern).map_err(|err| {
            MeridiasBeaconError::definition(format!(
                "Invalid schema #import glob pattern `{normalized_pattern}`: {err}"
            ))
        })?;

        let mut matched: Vec<String> = self
            .files
            .keys()
            .filter(|candidate| matcher.matches(candidate))
            .cloned()
            .collect();
        matched.sort();
        Ok(matched)
    }
}

/// Normalizes a path string to forward slashes while collapsing `.` and `..` segments.
#[must_use]
pub fn normalize_path(raw: &str) -> String {
    let unified = raw.replace('\\', "/");

    let (prefix, rest) = if let Some(stripped) = unified.strip_prefix("//?/") {
        ("", stripped)
    } else if unified.len() >= 2 && unified.as_bytes()[1] == b':' {
        (&unified[..2], &unified[2..])
    } else {
        ("", unified.as_str())
    };

    let is_abs = rest.starts_with('/');
    let mut parts: Vec<&str> = Vec::new();
    for seg in rest.split('/') {
        match seg {
            "" | "." => {}
            ".." => {
                if let Some(&last) = parts.last() {
                    if last != ".." {
                        parts.pop();
                    } else if !is_abs {
                        parts.push("..");
                    }
                } else if !is_abs {
                    parts.push("..");
                }
            }
            other => parts.push(other),
        }
    }

    let joined = parts.join("/");
    if is_abs {
        format!("{prefix}/{joined}")
    } else if prefix.is_empty() {
        if joined.is_empty() {
            ".".to_owned()
        } else {
            joined
        }
    } else {
        format!("{prefix}{joined}")
    }
}

/// Resolves `import_ref` relative to the directory containing `base_file`.
#[must_use]
pub fn resolve_relative_path(base_file: &str, import_ref: &str) -> String {
    let normalized_import = import_ref.replace('\\', "/");
    let is_abs = normalized_import.starts_with('/')
        || (normalized_import.len() >= 2 && normalized_import.as_bytes()[1] == b':');
    if is_abs {
        return normalize_path(&normalized_import);
    }

    let normalized_base = normalize_path(base_file);
    match normalized_base.rsplit_once('/') {
        Some((dir, _)) => normalize_path(&format!("{dir}/{normalized_import}")),
        None => normalize_path(&normalized_import),
    }
}
