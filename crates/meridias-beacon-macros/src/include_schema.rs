use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};

use apollo_compiler::Schema;
use apollo_compiler::validation::DiagnosticList;
use proc_macro2::TokenStream;
use quote::quote;
use syn::{LitStr, Result as SynResult};

const DEFAULT_SCHEMA: &str = include_str!("../resources/default-schema.graphql");

pub(crate) fn expand(path_lit: LitStr) -> SynResult<TokenStream> {
    let manifest_dir = std::env::var_os("CARGO_MANIFEST_DIR").ok_or_else(|| {
        syn::Error::new(
            path_lit.span(),
            "CARGO_MANIFEST_DIR is not set; cannot resolve relative schema path",
        )
    })?;

    let rel_path = path_lit.value();
    if rel_path.trim().is_empty() {
        return Err(syn::Error::new(
            path_lit.span(),
            "include_schema! path cannot be empty",
        ));
    }

    let entry_path = PathBuf::from(manifest_dir).join(&rel_path);
    if !entry_path.exists() || !entry_path.is_file() {
        return Err(syn::Error::new(
            path_lit.span(),
            format!(
                "schema file `{}` (resolved to `{}`) does not exist",
                rel_path,
                display_path(&entry_path)
            ),
        ));
    }

    let mut stitcher = Stitcher::default();
    let stitched_sdl = stitcher
        .stitch_entry(&entry_path)
        .map_err(|msg| syn::Error::new(path_lit.span(), msg))?;

    validate_sdl(&stitched_sdl, &display_path(&entry_path))
        .map_err(|msg| syn::Error::new(path_lit.span(), msg))?;

    let tracked_files: Vec<String> = stitcher
        .resolved_files
        .iter()
        .map(|p| display_path(p))
        .collect();

    Ok(quote! {
        {
            #(const _: &[u8] = ::core::include_bytes!(#tracked_files);)*
            #stitched_sdl
        }
    })
}

#[derive(Default)]
struct Stitcher {
    visiting: Vec<PathBuf>,
    visited: HashSet<PathBuf>,
    resolved_files: Vec<PathBuf>,
}

impl Stitcher {
    fn stitch_entry(&mut self, entry: &Path) -> Result<String, String> {
        let mut out = String::new();
        self.stitch_file(entry, &mut out)?;
        Ok(out)
    }

    fn stitch_file(&mut self, path: &Path, out: &mut String) -> Result<(), String> {
        let canon = fs::canonicalize(path).map_err(|err| {
            format!(
                "failed to canonicalize schema path `{}`: {err}",
                display_path(path)
            )
        })?;

        if let Some(pos) = self.visiting.iter().position(|p| p == &canon) {
            let mut chain: Vec<String> = self.visiting[pos..]
                .iter()
                .map(|p| display_path(p))
                .collect();
            chain.push(display_path(&canon));
            return Err(format!("circular #import detected: {}", chain.join(" -> ")));
        }

        if self.visited.contains(&canon) {
            return Ok(());
        }

        let source = fs::read_to_string(&canon).map_err(|err| {
            format!(
                "failed to read schema file `{}`: {err}",
                display_path(&canon)
            )
        })?;

        self.resolved_files.push(canon.clone());
        self.visiting.push(canon.clone());

        let base_dir = canon.parent().unwrap_or_else(|| Path::new("."));
        let result = self.process_lines(&canon, base_dir, &source, out);

        self.visiting.pop();
        result?;

        self.visited.insert(canon);
        Ok(())
    }

    fn process_lines(
        &mut self,
        current_file: &Path,
        base_dir: &Path,
        source: &str,
        out: &mut String,
    ) -> Result<(), String> {
        for (idx, line) in source.lines().enumerate() {
            if let Some(import_target) = parse_import_directive(line) {
                if import_target.is_empty() {
                    return Err(format!(
                        "empty #import directive in `{}` at line {}",
                        display_path(current_file),
                        idx + 1
                    ));
                }
                let targets = resolve_import_targets(current_file, base_dir, &import_target)?;
                for target in targets {
                    self.stitch_file(&target, out)?;
                }
            } else {
                out.push_str(line);
                out.push('\n');
            }
        }
        Ok(())
    }
}

fn parse_import_directive(line: &str) -> Option<String> {
    let trimmed = line.trim();
    let after_hash = trimmed.strip_prefix('#')?.trim_start();
    let rest = after_hash.strip_prefix("import")?;
    if !rest.is_empty() && !rest.chars().next().is_some_and(char::is_whitespace) {
        return None;
    }

    let mut target = rest.trim();
    if target.len() >= 2
        && ((target.starts_with('"') && target.ends_with('"'))
            || (target.starts_with('\'') && target.ends_with('\'')))
    {
        target = &target[1..target.len() - 1];
    }

    Some(target.trim().to_owned())
}

fn is_glob_pattern(pattern: &str) -> bool {
    pattern.contains('*') || pattern.contains('?') || pattern.contains('[')
}

fn resolve_import_targets(
    current_file: &Path,
    base_dir: &Path,
    target: &str,
) -> Result<Vec<PathBuf>, String> {
    if is_glob_pattern(target) {
        let joined = base_dir.join(target);
        let pattern = display_path(&joined).replace('\\', "/");
        let entries = glob::glob(&pattern).map_err(|err| {
            format!(
                "invalid #import glob pattern `{target}` in `{}`: {err}",
                display_path(current_file)
            )
        })?;

        let mut matched = Vec::new();
        for entry in entries {
            let path = entry.map_err(|err| {
                format!(
                    "failed reading glob match for `{target}` in `{}`: {err}",
                    display_path(current_file)
                )
            })?;
            if path.is_file() {
                let canon = fs::canonicalize(&path).map_err(|err| {
                    format!(
                        "failed to canonicalize glob match `{}`: {err}",
                        display_path(&path)
                    )
                })?;
                matched.push(canon);
            }
        }

        matched.sort();
        matched.dedup();
        Ok(matched)
    } else {
        let candidate = base_dir.join(target);
        if !candidate.exists() || !candidate.is_file() {
            return Err(format!(
                "imported schema `{target}` (resolved to `{}`) from `{}` does not exist",
                display_path(&candidate),
                display_path(current_file)
            ));
        }
        Ok(vec![candidate])
    }
}

fn validate_sdl(stitched_sdl: &str, entry_name: &str) -> Result<(), String> {
    let mut builder = Schema::builder().parse(DEFAULT_SCHEMA, "default-schema.graphql");
    // Allow `@whereConditions` / `@whereHasConditions` / `@orderBy` `_` placeholders
    // that are expanded at runtime by `SchemaBuilder`.
    builder = builder.parse("scalar _\n", "placeholders.graphql");
    let schema = builder
        .parse(stitched_sdl, entry_name)
        .build()
        .map_err(|with_errs| format_diagnostics(&with_errs.errors))?;

    schema
        .validate()
        .map_err(|with_errs| format_diagnostics(&with_errs.errors))?;

    Ok(())
}

fn format_diagnostics(errors: &DiagnosticList) -> String {
    let mut messages = Vec::new();
    for diag in errors.iter() {
        let gql_err = diag.to_json();
        if let Some(loc) = gql_err.locations.first() {
            messages.push(format!(
                "schema error at line {}, column {}: {}",
                loc.line, loc.column, gql_err.message
            ));
        } else {
            messages.push(format!("schema error: {}", gql_err.message));
        }
    }
    if messages.is_empty() {
        "unknown GraphQL schema compilation error".to_owned()
    } else {
        messages.join("\n")
    }
}

fn display_path(path: &Path) -> String {
    let raw = path.to_string_lossy();
    #[cfg(windows)]
    {
        if let Some(stripped) = raw.strip_prefix(r"\\?\")
            && stripped.as_bytes().get(1) == Some(&b':')
        {
            return stripped.to_owned();
        }
    }
    raw.into_owned()
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicU64, Ordering};

    use super::*;

    static TEMP_COUNTER: AtomicU64 = AtomicU64::new(1);

    struct TempFixtures {
        root: PathBuf,
    }

    impl TempFixtures {
        fn new(files: &[(&str, &str)]) -> Self {
            let id = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
            let root = std::env::temp_dir().join(format!(
                "meridias_beacon_macros_test_{}_{id}",
                std::process::id()
            ));
            let _ = fs::remove_dir_all(&root);
            for (rel, content) in files {
                let path = root.join(rel);
                if let Some(parent) = path.parent() {
                    fs::create_dir_all(parent).expect("create fixture parent dir");
                }
                fs::write(&path, content).expect("write fixture file");
            }
            Self { root }
        }

        fn path(&self, rel: &str) -> PathBuf {
            self.root.join(rel)
        }
    }

    impl Drop for TempFixtures {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.root);
        }
    }

    #[test]
    fn stitches_valid_multi_file_glob_and_diamond_schema() {
        let fixtures = TempFixtures::new(&[
            ("scalars.graphql", "scalar Email\n"),
            (
                "shared/timestampable.graphql",
                "interface Timestampable {\n    created_at: String!\n}\n",
            ),
            (
                "types/01_user.graphql",
                "#import ../scalars.graphql\n#import ../shared/timestampable.graphql\n\ntype User implements Timestampable {\n    id: ID!\n    email: Email!\n    created_at: String!\n}\n",
            ),
            (
                "types/02_post.graphql",
                "#import ../shared/timestampable.graphql\n\ntype Post implements Timestampable {\n    id: ID!\n    title: String!\n    created_at: String!\n}\n",
            ),
            (
                "mutations/post_mutations.graphql",
                "type Mutation {\n    createPost(title: String!): Post!\n}\n",
            ),
            (
                "schema.graphql",
                "#import types/*.graphql\n#import mutations/post_mutations.graphql\n\ntype Query {\n    users: [User!]!\n    posts: [Post!]!\n}\n",
            ),
        ]);
        let entry = fixtures.path("schema.graphql");
        let mut stitcher = Stitcher::default();
        let sdl = stitcher
            .stitch_entry(&entry)
            .expect("valid schema should stitch");

        // Each shared type should appear exactly once despite diamond imports.
        assert_eq!(sdl.matches("scalar Email").count(), 1);
        assert_eq!(sdl.matches("interface Timestampable").count(), 1);
        assert_eq!(sdl.matches("type User implements Timestampable").count(), 1);
        assert_eq!(sdl.matches("type Post implements Timestampable").count(), 1);
        assert_eq!(sdl.matches("type Mutation").count(), 1);
        assert_eq!(sdl.matches("type Query").count(), 1);

        // Deterministic glob order: 01_user.graphql before 02_post.graphql.
        let user_pos = sdl.find("type User").expect("User must exist");
        let post_pos = sdl.find("type Post").expect("Post must exist");
        assert!(user_pos < post_pos, "glob imports must be sorted deterministically");

        // All 6 unique files must be tracked for Cargo recompilation.
        assert_eq!(stitcher.resolved_files.len(), 6);

        validate_sdl(&sdl, &display_path(&entry)).expect("stitched schema should validate");
    }

    #[test]
    fn deduplicates_diamond_imports() {
        let fixtures = TempFixtures::new(&[
            ("shared.graphql", "type SharedItem {\n    id: ID!\n}\n"),
            (
                "left.graphql",
                "#import shared.graphql\ntype LeftBox {\n    item: SharedItem!\n}\n",
            ),
            (
                "right.graphql",
                "#import shared.graphql\ntype RightBox {\n    item: SharedItem!\n}\n",
            ),
            (
                "root.graphql",
                "#import left.graphql\n#import right.graphql\ntype Query {\n    left: LeftBox\n    right: RightBox\n}\n",
            ),
        ]);
        let entry = fixtures.path("root.graphql");
        let mut stitcher = Stitcher::default();
        let sdl = stitcher
            .stitch_entry(&entry)
            .expect("diamond schema should stitch");

        assert_eq!(sdl.matches("type SharedItem").count(), 1);
        assert_eq!(stitcher.resolved_files.len(), 4);
        validate_sdl(&sdl, &display_path(&entry)).expect("diamond schema should validate");
    }

    #[test]
    fn detects_circular_imports_with_cycle_path() {
        let fixtures = TempFixtures::new(&[
            ("a.graphql", "#import b.graphql\ntype A { id: ID! }\n"),
            ("b.graphql", "#import a.graphql\ntype B { id: ID! }\n"),
        ]);
        let entry = fixtures.path("a.graphql");
        let mut stitcher = Stitcher::default();
        let err = stitcher
            .stitch_entry(&entry)
            .expect_err("circular import must error");

        assert!(
            err.contains("circular #import detected:"),
            "unexpected error: {err}"
        );
        assert!(err.contains("a.graphql"), "missing a.graphql in {err}");
        assert!(err.contains("b.graphql"), "missing b.graphql in {err}");
        assert!(err.contains(" -> "), "missing cycle arrow in {err}");
    }

    #[test]
    fn errors_on_missing_import_target() {
        let fixtures = TempFixtures::new(&[(
            "schema.graphql",
            "#import does_not_exist.graphql\ntype Query { ping: String }\n",
        )]);
        let entry = fixtures.path("schema.graphql");
        let mut stitcher = Stitcher::default();
        let err = stitcher
            .stitch_entry(&entry)
            .expect_err("missing import must error");

        assert!(
            err.contains("does_not_exist.graphql") && err.contains("does not exist"),
            "unexpected error: {err}"
        );
    }

    #[test]
    fn reports_line_and_column_on_syntax_error() {
        let fixtures = TempFixtures::new(&[("schema.graphql", "type Query {\n    broken(:\n}\n")]);
        let entry = fixtures.path("schema.graphql");
        let mut stitcher = Stitcher::default();
        let sdl = stitcher
            .stitch_entry(&entry)
            .expect("syntax_error fixture should stitch");

        let err = validate_sdl(&sdl, &display_path(&entry))
            .expect_err("syntax error must fail validation");
        assert!(
            err.contains("line ") && err.contains("column "),
            "expected line/column diagnostics, got: {err}"
        );
    }

    #[test]
    fn reports_line_and_column_on_unknown_type_error() {
        let fixtures = TempFixtures::new(&[(
            "schema.graphql",
            "type Query {\n    item: MissingType!\n}\n",
        )]);
        let entry = fixtures.path("schema.graphql");
        let mut stitcher = Stitcher::default();
        let sdl = stitcher
            .stitch_entry(&entry)
            .expect("invalid_type fixture should stitch");

        let err = validate_sdl(&sdl, &display_path(&entry))
            .expect_err("unknown type must fail validation");
        assert!(
            err.contains("line ") && err.contains("column ") && err.contains("MissingType"),
            "expected line/column diagnostics mentioning MissingType, got: {err}"
        );
    }

    #[test]
    fn supports_hash_space_import_and_where_order_placeholders() {
        let fixtures = TempFixtures::new(&[
            ("types.graphql", "type Item { id: ID! title: String! }\n"),
            (
                "schema.graphql",
                "# import types.graphql\ntype Query {\n    items(where: _ @whereConditions(columns: [\"id\"]), orderBy: _ @orderBy(columns: [\"id\"])): [Item!]! @all\n}\n",
            ),
        ]);
        let entry = fixtures.path("schema.graphql");
        let mut stitcher = Stitcher::default();
        let sdl = stitcher
            .stitch_entry(&entry)
            .expect("# import with whitespace should stitch cleanly");
        assert!(sdl.contains("type Item"));
        validate_sdl(&sdl, &display_path(&entry))
            .expect("placeholder `_` schema should pass static validation");
    }
}
