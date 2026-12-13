//! `@upload` directive storing `Upload` scalar payloads onto `laravel::storage` or a local root.

use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use apollo_compiler::ast;
use tokio::fs;

use crate::ast::ASTHelper;
use crate::directives::contracts::{ArgDirective, Directive};
use crate::error::{MeridiasBeaconError, Result};
use crate::scalars::UploadedFile;

static UPLOAD_COUNTER: AtomicU64 = AtomicU64::new(1);

/// `@upload(disk: String, path: String = "", public: Boolean = false)` directive.
///
/// Mirrors `Nuwave\Lighthouse\Schema\Directives\UploadDirective`.
#[derive(Debug, Clone, Default)]
pub struct UploadDirective {
    /// Target `laravel::storage` disk name (`None` selects default or `"public"` when `public == true`).
    pub disk: Option<String>,
    /// Directory prefix within the disk.
    pub path: String,
    /// Whether the file should be stored on the `"public"` disk / with public visibility.
    pub public: bool,
    /// Optional local filesystem root (used when running standalone tests without `Application`).
    pub local_root: Option<PathBuf>,
}

impl UploadDirective {
    /// Parses `@upload` arguments from an SDL directive node.
    #[must_use]
    pub fn from_directive(directive: &ast::Directive) -> Self {
        Self {
            disk: ASTHelper::directive_arg_string(directive, "disk"),
            path: ASTHelper::directive_arg_string(directive, "path").unwrap_or_default(),
            public: ASTHelper::directive_arg_bool(directive, "public").unwrap_or(false),
            local_root: None,
        }
    }

    /// Configures a local filesystem directory root instead of resolving `laravel::storage`.
    #[must_use]
    pub fn with_local_root(mut self, root: impl Into<PathBuf>) -> Self {
        self.local_root = Some(root.into());
        self
    }

    /// Persists `file` onto the configured storage target and returns its stored relative path.
    pub async fn store_upload(&self, file: &UploadedFile) -> Result<String> {
        let filename = generate_upload_filename(file);
        let dir = sanitize_upload_subpath(&self.path)?;
        let rel_path = if dir.is_empty() {
            filename
        } else {
            format!("{dir}/{filename}")
        };

        if let Some(root) = &self.local_root {
            let full_path = root.join(&rel_path);
            if let Some(parent) = full_path.parent() {
                fs::create_dir_all(parent).await?;
            }
            fs::write(&full_path, &file.bytes).await?;
            return Ok(rel_path);
        }

        if laravel::context::Context::current().is_some() {
            let disk = if let Some(disk_name) = &self.disk {
                laravel::storage::disk(disk_name).map_err(map_storage_err)?
            } else if self.public {
                laravel::storage::disk("public")
                    .or_else(|_| laravel::storage::default_disk())
                    .map_err(map_storage_err)?
            } else {
                laravel::storage::default_disk().map_err(map_storage_err)?
            };

            disk.put(&rel_path, file.bytes.clone())
                .await
                .map_err(map_storage_err)?;
            return Ok(rel_path);
        }

        Err(MeridiasBeaconError::definition(
            "@upload requires an active Laravel application storage disk or a configured local_root",
        ))
    }
}

impl Directive for UploadDirective {
    fn name(&self) -> &str {
        "upload"
    }

    fn definition(&self) -> &str {
        r#"directive @upload(disk: String, path: String = "", public: Boolean = false) on ARGUMENT_DEFINITION | INPUT_FIELD_DEFINITION"#
    }
}

impl ArgDirective for UploadDirective {}

fn generate_upload_filename(file: &UploadedFile) -> String {
    let seq = UPLOAD_COUNTER.fetch_add(1, Ordering::Relaxed);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());

    match file.extension() {
        Some(ext) => format!("upload_{nanos}_{seq}.{ext}"),
        None => format!("upload_{nanos}_{seq}"),
    }
}

fn sanitize_upload_subpath(raw: &str) -> Result<String> {
    let trimmed = raw.trim().trim_matches('/');
    if trimmed.is_empty() {
        return Ok(String::new());
    }
    if trimmed.contains('\\') || trimmed.starts_with('/') {
        return Err(MeridiasBeaconError::directive(
            "@upload `path` must be a relative forward-slash path",
        ));
    }
    let mut parts = Vec::new();
    for seg in trimmed.split('/') {
        if seg.is_empty() || seg == "." || seg == ".." || seg.contains('\0') {
            return Err(MeridiasBeaconError::directive(
                "@upload `path` contains invalid or traversal path segment",
            ));
        }
        parts.push(seg);
    }
    Ok(parts.join("/"))
}

fn map_storage_err(err: laravel::Error) -> MeridiasBeaconError {
    MeridiasBeaconError::internal(format!("Storage upload failed: {err}"))
}
