//! Recursive `#import` and glob schema stitcher with diamond deduplication and cycle detection.

use std::collections::HashSet;

use crate::error::{MeridiasBeaconError, Result};

use super::source::{SchemaSourceProvider, normalize_path, resolve_relative_path};

/// Result of stitching a root schema and all transitive `#import` files.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StitchedSchema {
    /// Combined SDL text after expanding all `#import` directives.
    pub sdl: String,
    /// Ordered list of all unique normalized schema paths included in the stitched SDL.
    pub files: Vec<String>,
}

/// Resolves `#import path/to/file.graphql` and `#import *.graphql` directives recursively.
#[derive(Debug, Default, Clone, Copy)]
pub struct SchemaStitcher;

impl SchemaStitcher {
    /// Creates a new [`SchemaStitcher`].
    #[must_use]
    pub const fn new() -> Self {
        Self
    }

    /// Stitches the schema rooted at `provider.root_path()` into a [`StitchedSchema`].
    ///
    /// - Resolves `#import` paths relative to the importing file.
    /// - Expands glob imports (`#import *.graphql`, `#import types/**/*.graphql`) in sorted order.
    /// - Deduplicates diamond imports (each file is included at most once).
    /// - Detects import cycles and returns [`MeridiasBeaconError::Definition`] naming the cycle.
    pub fn stitch(&self, provider: &dyn SchemaSourceProvider) -> Result<StitchedSchema> {
        let root = normalize_path(provider.root_path());
        let mut active_stack = Vec::new();
        let mut visited = HashSet::new();
        let mut included_files = Vec::new();
        let mut output = String::new();

        stitch_file(
            provider,
            &root,
            &mut active_stack,
            &mut visited,
            &mut included_files,
            &mut output,
        )?;

        Ok(StitchedSchema {
            sdl: output,
            files: included_files,
        })
    }

    /// Convenience helper returning only the stitched SDL string.
    pub fn stitch_to_string(&self, provider: &dyn SchemaSourceProvider) -> Result<String> {
        self.stitch(provider).map(|stitched| stitched.sdl)
    }
}

fn stitch_file(
    provider: &dyn SchemaSourceProvider,
    path: &str,
    active_stack: &mut Vec<String>,
    visited: &mut HashSet<String>,
    included_files: &mut Vec<String>,
    output: &mut String,
) -> Result<()> {
    let normalized = normalize_path(path);

    if let Some(cycle_start) = active_stack.iter().position(|p| p == &normalized) {
        let mut cycle = active_stack[cycle_start..].to_vec();
        cycle.push(normalized);
        return Err(MeridiasBeaconError::definition(format!(
            "Circular schema #import detected: {}",
            cycle.join(" -> ")
        )));
    }

    if visited.contains(&normalized) {
        return Ok(());
    }

    let content = provider.read(&normalized)?;
    active_stack.push(normalized.clone());

    let mut own_lines = Vec::new();
    for line in content.lines() {
        if let Some(import_expr) = parse_import_line(line) {
            let resolved = resolve_relative_path(&normalized, import_expr);
            if is_glob_pattern(&resolved) {
                let matches = provider.resolve_glob(&resolved)?;
                for target in matches {
                    stitch_file(
                        provider,
                        &target,
                        active_stack,
                        visited,
                        included_files,
                        output,
                    )?;
                }
            } else {
                stitch_file(
                    provider,
                    &resolved,
                    active_stack,
                    visited,
                    included_files,
                    output,
                )?;
            }
        } else {
            own_lines.push(line);
        }
    }

    active_stack.pop();
    if visited.insert(normalized.clone()) {
        included_files.push(normalized);
        if !own_lines.is_empty() {
            if !output.is_empty() && !output.ends_with('\n') {
                output.push('\n');
            }
            output.push_str(&own_lines.join("\n"));
            output.push('\n');
        }
    }

    Ok(())
}

fn parse_import_line(line: &str) -> Option<&str> {
    let trimmed = line.trim();
    let after_hash = trimmed.strip_prefix('#')?.trim_start();
    let rest = after_hash.strip_prefix("import")?;
    if !rest.is_empty() && !rest.starts_with(|c: char| c.is_whitespace() || c == '"' || c == '\'') {
        return None;
    }

    let rest = rest.trim_start();
    if rest.is_empty() {
        return None;
    }

    if let Some(after_quote) = rest.strip_prefix('"') {
        let end = after_quote.find('"')?;
        return Some(after_quote[..end].trim());
    }
    if let Some(after_quote) = rest.strip_prefix('\'') {
        let end = after_quote.find('\'')?;
        return Some(after_quote[..end].trim());
    }

    // Unquoted form: `#import types/*.graphql` (strip optional trailing `# comment`).
    let path_part = match rest.find('#') {
        Some(idx) => rest[..idx].trim(),
        None => rest.trim(),
    };
    if path_part.is_empty() {
        None
    } else {
        Some(path_part)
    }
}

fn is_glob_pattern(path: &str) -> bool {
    path.contains('*') || path.contains('?') || path.contains('[')
}
