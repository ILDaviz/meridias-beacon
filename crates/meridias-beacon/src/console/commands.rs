//! All 16 executable `meridias:*` Artisan console commands (`laravel::console::Command`).

use std::fmt::Write as _;
use std::fs;
use std::path::PathBuf;
use std::sync::Arc;

use laravel::console::{Commands, Console, clap};
use laravel::container::Inject;

use crate::ast::ASTCache;
use crate::config::MeridiasBeaconConfig;
use crate::error::MeridiasBeaconError;
use crate::provider::MeridiasBeaconRegistry;
use crate::schema::{
    FileSchemaSourceProvider, InMemorySchemaSourceProvider, SchemaBuilder, SchemaPrintOptions,
    SchemaPrinter, SchemaSourceProvider,
};

use super::generator::{
    DirectiveGenerator, FieldGenerator, GeneratorOptions, InterfaceGenerator,
    MeridiasBeaconGeneratorCommand, MutationGenerator, QueryGenerator, ScalarGenerator,
    SubscriptionGenerator, UnionGenerator, ValidatorGenerator,
};

/// Canonical list of all 16 `meridias:*` CLI commands (100% parity with `nuwave/lighthouse`).
pub const MERIDIAS_BEACON_CONSOLE_COMMANDS: [&str; 16] = [
    "meridias:validate-schema",
    "meridias:print-schema",
    "meridias:cache",
    "meridias:clear-cache",
    "meridias:clear-schema-cache",
    "meridias:clear-query-cache",
    "meridias:ide-helper",
    "meridias:query",
    "meridias:mutation",
    "meridias:subscription",
    "meridias:field",
    "meridias:directive",
    "meridias:scalar",
    "meridias:interface",
    "meridias:union",
    "meridias:validator",
];

/// Returns all 16 registered `meridias:*` CLI command names.
#[must_use]
pub const fn all_console_commands() -> &'static [&'static str] {
    &MERIDIAS_BEACON_CONSOLE_COMMANDS
}

/// Registers all 16 `meridias:*` commands onto `laravel::console::Commands`.
pub fn register_console_commands(commands: &mut Commands) {
    commands
        .add::<ValidateSchemaCommand>()
        .add::<PrintSchemaCommand>()
        .add::<CacheCommand>()
        .add::<ClearCacheCommand>()
        .add::<ClearSchemaCacheCommand>()
        .add::<ClearQueryCacheCommand>()
        .add::<IdeHelperCommand>()
        .add::<QueryCommand>()
        .add::<MutationCommand>()
        .add::<SubscriptionCommand>()
        .add::<FieldCommand>()
        .add::<DirectiveCommand>()
        .add::<ScalarCommand>()
        .add::<InterfaceCommand>()
        .add::<UnionCommand>()
        .add::<ValidatorCommand>();
}

fn resolve_schema_source(
    explicit_schema: Option<&PathBuf>,
    config: &MeridiasBeaconConfig,
    registry: &MeridiasBeaconRegistry,
) -> Arc<dyn SchemaSourceProvider> {
    if let Some(path) = explicit_schema {
        return Arc::new(FileSchemaSourceProvider::new(path.clone()));
    }
    if let Some(inline) = &registry.inline_schema {
        return Arc::new(InMemorySchemaSourceProvider::new(
            "schema.graphql",
            inline.clone(),
        ));
    }
    Arc::new(FileSchemaSourceProvider::new(config.schema_path.clone()))
}

fn map_err(err: MeridiasBeaconError) -> laravel::Error {
    laravel::Error::from(err)
}

fn current_config() -> MeridiasBeaconConfig {
    laravel::config().section::<MeridiasBeaconConfig>().clone()
}

/// Validate the GraphQL schema definition (including Apollo Federation checks when enabled).
#[derive(Debug, clap::Parser)]
#[command(name = "meridias:validate-schema")]
pub struct ValidateSchemaCommand {
    /// Optional path to a `.graphql` schema file overriding `MeridiasBeaconConfig::schema_path`.
    #[arg(long)]
    pub schema: Option<PathBuf>,
}

#[laravel::console::command]
impl ValidateSchemaCommand {
    async fn handle(
        self,
        registry: Inject<MeridiasBeaconRegistry>,
        console: &mut Console,
    ) -> laravel::Result<u8> {
        let config = current_config();
        let source = resolve_schema_source(self.schema.as_ref(), &config, &registry);
        let built = SchemaBuilder::new(source)
            .with_registry((*registry).clone())
            .build_document()
            .await
            .map_err(map_err)?;

        let type_count = built.valid_schema.types.len();
        let directive_count = built.valid_schema.directive_definitions.len();
        console.success(format!(
            "The GraphQL schema is valid ({type_count} types, {directive_count} directives)."
        ));
        Ok(0)
    }
}

/// Compile and print the GraphQL schema SDL (optionally as an Apollo Federation subgraph or written to a file).
#[derive(Debug, clap::Parser)]
#[command(name = "meridias:print-schema")]
pub struct PrintSchemaCommand {
    /// Print the Apollo Federation subgraph SDL (`_service { sdl }`).
    #[arg(short = 'F', long)]
    pub federation: bool,

    /// Write the printed schema to disk instead of printing to stdout.
    #[arg(short = 'W', long)]
    pub write: bool,

    /// Destination path when `--write` is specified (defaults to `beacon-schema.graphql`).
    #[arg(long, default_value = "beacon-schema.graphql")]
    pub output: PathBuf,

    /// Optional path to a `.graphql` schema file overriding `MeridiasBeaconConfig::schema_path`.
    #[arg(long)]
    pub schema: Option<PathBuf>,
}

#[laravel::console::command]
impl PrintSchemaCommand {
    async fn handle(
        self,
        registry: Inject<MeridiasBeaconRegistry>,
        console: &mut Console,
    ) -> laravel::Result<u8> {
        let config = current_config();
        let source = resolve_schema_source(self.schema.as_ref(), &config, &registry);
        let built = SchemaBuilder::new(source)
            .with_registry((*registry).clone())
            .build_document()
            .await
            .map_err(map_err)?;

        let sdl = if self.federation {
            #[cfg(feature = "federation")]
            {
                crate::federation::FederationPrinter::print_with_metadata(
                    &built.valid_schema,
                    crate::federation::FederationPrintOptions::default(),
                    Some(&built.document.metadata),
                )
            }
            #[cfg(not(feature = "federation"))]
            {
                return Err(map_err(MeridiasBeaconError::Execution(
                    "`meridias:print-schema --federation` requires the `federation` Cargo feature."
                        .to_owned(),
                )));
            }
        } else {
            SchemaPrinter::print(&built.valid_schema, SchemaPrintOptions::default())
        };

        if self.write {
            if let Some(parent) = self.output.parent()
                && !parent.as_os_str().is_empty()
            {
                fs::create_dir_all(parent)?;
            }
            fs::write(&self.output, &sdl)?;
            console.success(format!(
                "Wrote schema SDL to `{}`.",
                self.output.display()
            ));
        } else {
            console.line(sdl);
        }

        Ok(0)
    }
}

/// Compile the GraphQL schema and warm the persistent AST cache.
#[derive(Debug, clap::Parser)]
#[command(name = "meridias:cache")]
pub struct CacheCommand {
    /// Optional path to a `.graphql` schema file overriding `MeridiasBeaconConfig::schema_path`.
    #[arg(long)]
    pub schema: Option<PathBuf>,

    /// Optional AST cache file path overriding `MeridiasBeaconConfig::schema_cache.path`.
    #[arg(long)]
    pub cache_path: Option<PathBuf>,
}

#[laravel::console::command]
impl CacheCommand {
    async fn handle(
        self,
        registry: Inject<MeridiasBeaconRegistry>,
        console: &mut Console,
    ) -> laravel::Result<u8> {
        let config = current_config();
        let cache_path = self
            .cache_path
            .unwrap_or_else(|| config.schema_cache.path.clone());
        let cache = ASTCache::file(cache_path.clone());
        let source = resolve_schema_source(self.schema.as_ref(), &config, &registry);

        let _built = SchemaBuilder::new(source)
            .with_registry((*registry).clone())
            .with_cache(cache)
            .build_document()
            .await
            .map_err(map_err)?;

        console.success(format!(
            "GraphQL AST schema cached successfully at `{}`.",
            cache_path.display()
        ));
        Ok(0)
    }
}

/// Clear both the GraphQL schema AST cache and the GraphQL query cache.
#[derive(Debug, clap::Parser)]
#[command(name = "meridias:clear-cache")]
pub struct ClearCacheCommand {
    /// Optional AST cache file path overriding `MeridiasBeaconConfig::schema_cache.path`.
    #[arg(long)]
    pub cache_path: Option<PathBuf>,
}

#[laravel::console::command]
impl ClearCacheCommand {
    async fn handle(
        self,
        registry: Inject<MeridiasBeaconRegistry>,
        console: &mut Console,
    ) -> laravel::Result<u8> {
        let config = current_config();
        let cache_path = self
            .cache_path
            .unwrap_or_else(|| config.schema_cache.path.clone());
        ASTCache::file(cache_path)
            .clear()
            .await
            .map_err(map_err)?;
        registry.query_cache.clear().await.map_err(map_err)?;

        console.success("GraphQL schema and query caches cleared.");
        Ok(0)
    }
}

/// Clear the compiled GraphQL schema AST cache.
#[derive(Debug, clap::Parser)]
#[command(name = "meridias:clear-schema-cache")]
pub struct ClearSchemaCacheCommand {
    /// Optional AST cache file path overriding `MeridiasBeaconConfig::schema_cache.path`.
    #[arg(long)]
    pub cache_path: Option<PathBuf>,
}

#[laravel::console::command]
impl ClearSchemaCacheCommand {
    async fn handle(self, console: &mut Console) -> laravel::Result<u8> {
        let config = current_config();
        let cache_path = self
            .cache_path
            .unwrap_or_else(|| config.schema_cache.path.clone());
        ASTCache::file(cache_path.clone())
            .clear()
            .await
            .map_err(map_err)?;

        console.success(format!(
            "GraphQL schema AST cache cleared (`{}`).",
            cache_path.display()
        ));
        Ok(0)
    }
}

/// Clear the GraphQL parsed-query and `@cache` result cache.
#[derive(Debug, clap::Parser)]
#[command(name = "meridias:clear-query-cache")]
pub struct ClearQueryCacheCommand;

#[laravel::console::command]
impl ClearQueryCacheCommand {
    async fn handle(
        self,
        registry: Inject<MeridiasBeaconRegistry>,
        console: &mut Console,
    ) -> laravel::Result<u8> {
        registry.query_cache.clear().await.map_err(map_err)?;
        console.success("GraphQL query cache cleared.");
        Ok(0)
    }
}

/// Generate `schema-directives.graphql` (all 119 built-in directives) and `_ide_helper.rs` for IDE autocompletion.
#[derive(Debug, clap::Parser)]
#[command(name = "meridias:ide-helper")]
pub struct IdeHelperCommand {
    /// Output directory where `schema-directives.graphql` and `_ide_helper.rs` are written.
    #[arg(long, default_value = ".")]
    pub dir: PathBuf,

    /// Optional explicit filename for the GraphQL directive definitions file.
    #[arg(long, default_value = "schema-directives.graphql")]
    pub schema_directives_file: String,

    /// Optional explicit filename for the Rust IDE helper file.
    #[arg(long, default_value = "_ide_helper.rs")]
    pub ide_helper_file: String,
}

#[laravel::console::command]
impl IdeHelperCommand {
    async fn handle(
        self,
        registry: Inject<MeridiasBeaconRegistry>,
        console: &mut Console,
    ) -> laravel::Result<u8> {
        fs::create_dir_all(&self.dir)?;

        let directives_path = self.dir.join(&self.schema_directives_file);
        let helper_path = self.dir.join(&self.ide_helper_file);

        let directives_sdl = build_schema_directives_sdl(&registry);
        let directive_count = count_directive_definitions(&directives_sdl);
        fs::write(&directives_path, &directives_sdl)?;

        let ide_helper_rs = build_ide_helper_rust(&registry, directive_count);
        fs::write(&helper_path, &ide_helper_rs)?;

        console.success(format!(
            "Generated `{}` ({directive_count} directives) and `{}`.",
            directives_path.display(),
            helper_path.display()
        ));
        Ok(0)
    }
}

fn build_schema_directives_sdl(registry: &MeridiasBeaconRegistry) -> String {
    let mut out = String::from(
        "# File generated by `meridias:ide-helper`.\n\
         # Do not edit this file directly; re-run `meridias:ide-helper` to refresh.\n\n\
         \"Marks an element of a GraphQL schema as no longer supported (GraphQL spec built-in).\"\n\
         directive @deprecated(\n\
             \"Explains why this element was deprecated.\"\n\
             reason: String = \"No longer supported\"\n\
         ) on FIELD_DEFINITION | ARGUMENT_DEFINITION | INPUT_FIELD_DEFINITION | ENUM_VALUE\n\n",
    );
    out.push_str(crate::DEFAULT_SCHEMA.trim());
    out.push('\n');

    let mut custom_names: Vec<&str> = registry.directives.keys().map(String::as_str).collect();
    custom_names.sort_unstable();
    if !custom_names.is_empty() {
        out.push_str("\n# Custom registered directives:\n");
        for name in custom_names {
            let needle = format!("directive @{name}");
            if !out.contains(&needle) {
                let _ = writeln!(out, "directive @{name} on FIELD_DEFINITION");
            }
        }
    }

    out
}

fn count_directive_definitions(sdl: &str) -> usize {
    let doc = apollo_compiler::ast::Document::parse(sdl, "schema-directives.graphql");
    match doc {
        Ok(parsed) => parsed
            .definitions
            .iter()
            .filter(|def| matches!(def, apollo_compiler::ast::Definition::DirectiveDefinition(_)))
            .count(),
        Err(with_errs) => with_errs
            .partial
            .definitions
            .iter()
            .filter(|def| matches!(def, apollo_compiler::ast::Definition::DirectiveDefinition(_)))
            .count(),
    }
}

fn build_ide_helper_rust(registry: &MeridiasBeaconRegistry, directive_count: usize) -> String {
    let mut out = String::new();
    let _ = writeln!(
        out,
        "//! File generated by `meridias:ide-helper`.\n\
         //! Summarizes registered `meridias-beacon` GraphQL components for IDE assistance.\n\
         //!\n\
         //! Built-in + custom directives documented in `schema-directives.graphql`: {directive_count}\n"
    );
    let _ = writeln!(
        out,
        "/// Registered GraphQL model names ({} total).",
        registry.models.len()
    );
    let _ = writeln!(
        out,
        "pub const REGISTERED_MODELS: &[&str] = &{:?};",
        registry.models.keys().collect::<Vec<_>>()
    );
    let _ = writeln!(
        out,
        "\n/// Registered GraphQL resolver keys ({} total).",
        registry.resolvers.len()
    );
    let _ = writeln!(
        out,
        "pub const REGISTERED_RESOLVERS: &[&str] = &{:?};",
        registry.resolvers.keys().collect::<Vec<_>>()
    );
    let _ = writeln!(
        out,
        "\n/// Registered custom GraphQL scalar names ({} total).",
        registry.scalars.len() + registry.scalar_instances.len()
    );
    let mut scalars: Vec<&str> = registry
        .scalars
        .keys()
        .chain(registry.scalar_instances.keys())
        .map(String::as_str)
        .collect();
    scalars.sort_unstable();
    scalars.dedup();
    let _ = writeln!(out, "pub const REGISTERED_SCALARS: &[&str] = &{scalars:?};");
    let _ = writeln!(
        out,
        "\n/// Registered GraphQL subscription names ({} total).",
        registry.subscriptions.len()
    );
    let _ = writeln!(
        out,
        "pub const REGISTERED_SUBSCRIPTIONS: &[&str] = &{:?};",
        registry.subscriptions.keys().collect::<Vec<_>>()
    );
    out
}

fn run_generator(
    generator: &dyn MeridiasBeaconGeneratorCommand,
    options: &GeneratorOptions,
    console: &mut Console,
) -> laravel::Result<u8> {
    let config = current_config();
    let generated = generator.generate(&config, options).map_err(map_err)?;
    let verb = if generated.overwritten {
        "Overwrote"
    } else {
        "Created"
    };
    console.success(format!(
        "{verb} {} at `{}`.",
        generator.kind(),
        generated.path.display()
    ));
    Ok(0)
}

/// Create a new GraphQL Query resolver file.
#[derive(Debug, clap::Parser)]
#[command(name = "meridias:query")]
pub struct QueryCommand {
    /// Exact GraphQL Query field name (e.g. `recentPosts`).
    pub name: String,
    /// Optional output directory override.
    #[arg(long)]
    pub dir: Option<PathBuf>,
    /// Overwrite the target file if it already exists.
    #[arg(long)]
    pub force: bool,
}

#[laravel::console::command]
impl QueryCommand {
    async fn handle(self, console: &mut Console) -> laravel::Result<u8> {
        let mut opts = GeneratorOptions::new(self.name).force(self.force);
        if let Some(dir) = self.dir {
            opts = opts.in_dir(dir);
        }
        run_generator(&QueryGenerator, &opts, console)
    }
}

/// Create a new GraphQL Mutation resolver file.
#[derive(Debug, clap::Parser)]
#[command(name = "meridias:mutation")]
pub struct MutationCommand {
    /// Exact GraphQL Mutation field name (e.g. `createPost`).
    pub name: String,
    /// Optional output directory override.
    #[arg(long)]
    pub dir: Option<PathBuf>,
    /// Overwrite the target file if it already exists.
    #[arg(long)]
    pub force: bool,
}

#[laravel::console::command]
impl MutationCommand {
    async fn handle(self, console: &mut Console) -> laravel::Result<u8> {
        let mut opts = GeneratorOptions::new(self.name).force(self.force);
        if let Some(dir) = self.dir {
            opts = opts.in_dir(dir);
        }
        run_generator(&MutationGenerator, &opts, console)
    }
}

/// Create a new GraphQL Subscription handler file.
#[derive(Debug, clap::Parser)]
#[command(name = "meridias:subscription")]
pub struct SubscriptionCommand {
    /// Exact GraphQL Subscription field name (e.g. `postUpdated`).
    pub name: String,
    /// Optional output directory override.
    #[arg(long)]
    pub dir: Option<PathBuf>,
    /// Overwrite the target file if it already exists.
    #[arg(long)]
    pub force: bool,
}

#[laravel::console::command]
impl SubscriptionCommand {
    async fn handle(self, console: &mut Console) -> laravel::Result<u8> {
        let mut opts = GeneratorOptions::new(self.name).force(self.force);
        if let Some(dir) = self.dir {
            opts = opts.in_dir(dir);
        }
        run_generator(&SubscriptionGenerator, &opts, console)
    }
}

/// Create a new GraphQL Field resolver file for an object type.
#[derive(Debug, clap::Parser)]
#[command(name = "meridias:field")]
pub struct FieldCommand {
    /// Field coordinate (`Type.field`, e.g. `User.fullName`) or field name with `--type-name`.
    pub name: String,
    /// Optional parent GraphQL object type name when not included in `name`.
    #[arg(long)]
    pub type_name: Option<String>,
    /// Optional output directory override.
    #[arg(long)]
    pub dir: Option<PathBuf>,
    /// Overwrite the target file if it already exists.
    #[arg(long)]
    pub force: bool,
}

#[laravel::console::command]
impl FieldCommand {
    async fn handle(self, console: &mut Console) -> laravel::Result<u8> {
        let mut opts = GeneratorOptions::new(self.name).force(self.force);
        if let Some(ty) = self.type_name {
            opts = opts.for_type(ty);
        }
        if let Some(dir) = self.dir {
            opts = opts.in_dir(dir);
        }
        run_generator(&FieldGenerator, &opts, console)
    }
}

/// Create a new custom GraphQL Directive file.
#[derive(Debug, clap::Parser)]
#[command(name = "meridias:directive")]
pub struct DirectiveCommand {
    /// Directive name (e.g. `upper` or `UpperDirective`).
    pub name: String,
    /// Optional output directory override.
    #[arg(long)]
    pub dir: Option<PathBuf>,
    /// Overwrite the target file if it already exists.
    #[arg(long)]
    pub force: bool,
}

#[laravel::console::command]
impl DirectiveCommand {
    async fn handle(self, console: &mut Console) -> laravel::Result<u8> {
        let mut opts = GeneratorOptions::new(self.name).force(self.force);
        if let Some(dir) = self.dir {
            opts = opts.in_dir(dir);
        }
        run_generator(&DirectiveGenerator, &opts, console)
    }
}

/// Create a new custom GraphQL Scalar file.
#[derive(Debug, clap::Parser)]
#[command(name = "meridias:scalar")]
pub struct ScalarCommand {
    /// Exact GraphQL scalar type name (e.g. `Email`).
    pub name: String,
    /// Optional output directory override.
    #[arg(long)]
    pub dir: Option<PathBuf>,
    /// Overwrite the target file if it already exists.
    #[arg(long)]
    pub force: bool,
}

#[laravel::console::command]
impl ScalarCommand {
    async fn handle(self, console: &mut Console) -> laravel::Result<u8> {
        let mut opts = GeneratorOptions::new(self.name).force(self.force);
        if let Some(dir) = self.dir {
            opts = opts.in_dir(dir);
        }
        run_generator(&ScalarGenerator, &opts, console)
    }
}

/// Create a new GraphQL Interface type resolver file.
#[derive(Debug, clap::Parser)]
#[command(name = "meridias:interface")]
pub struct InterfaceCommand {
    /// Exact GraphQL interface type name (e.g. `SearchResult`).
    pub name: String,
    /// Optional output directory override.
    #[arg(long)]
    pub dir: Option<PathBuf>,
    /// Overwrite the target file if it already exists.
    #[arg(long)]
    pub force: bool,
}

#[laravel::console::command]
impl InterfaceCommand {
    async fn handle(self, console: &mut Console) -> laravel::Result<u8> {
        let mut opts = GeneratorOptions::new(self.name).force(self.force);
        if let Some(dir) = self.dir {
            opts = opts.in_dir(dir);
        }
        run_generator(&InterfaceGenerator, &opts, console)
    }
}

/// Create a new GraphQL Union type resolver file.
#[derive(Debug, clap::Parser)]
#[command(name = "meridias:union")]
pub struct UnionCommand {
    /// Exact GraphQL union type name (e.g. `FeedItem`).
    pub name: String,
    /// Optional output directory override.
    #[arg(long)]
    pub dir: Option<PathBuf>,
    /// Overwrite the target file if it already exists.
    #[arg(long)]
    pub force: bool,
}

#[laravel::console::command]
impl UnionCommand {
    async fn handle(self, console: &mut Console) -> laravel::Result<u8> {
        let mut opts = GeneratorOptions::new(self.name).force(self.force);
        if let Some(dir) = self.dir {
            opts = opts.in_dir(dir);
        }
        run_generator(&UnionGenerator, &opts, console)
    }
}

/// Create a new GraphQL input Validator file.
#[derive(Debug, clap::Parser)]
#[command(name = "meridias:validator")]
pub struct ValidatorCommand {
    /// Validator name (e.g. `CreatePost` or `CreatePostValidator`).
    pub name: String,
    /// Optional output directory override.
    #[arg(long)]
    pub dir: Option<PathBuf>,
    /// Overwrite the target file if it already exists.
    #[arg(long)]
    pub force: bool,
}

#[laravel::console::command]
impl ValidatorCommand {
    async fn handle(self, console: &mut Console) -> laravel::Result<u8> {
        let mut opts = GeneratorOptions::new(self.name).force(self.force);
        if let Some(dir) = self.dir {
            opts = opts.in_dir(dir);
        }
        run_generator(&ValidatorGenerator, &opts, console)
    }
}
