//! Base code-generator abstractions (`MeridiasBeaconGeneratorCommand`, `FieldGeneratorCommand`)
//! and embedded stub templates for all 9 `meridias:*` scaffolding commands.

use std::collections::BTreeMap;
use std::fmt;
use std::fs;
use std::path::PathBuf;

use crate::config::MeridiasBeaconConfig;
use crate::error::{MeridiasBeaconError, Result};

/// Embedded stub template for `meridias:query`.
pub const QUERY_STUB: &str = include_str!("stubs/query.stub");

/// Embedded stub template for `meridias:mutation`.
pub const MUTATION_STUB: &str = include_str!("stubs/mutation.stub");

/// Embedded stub template for `meridias:subscription`.
pub const SUBSCRIPTION_STUB: &str = include_str!("stubs/subscription.stub");

/// Embedded stub template for `meridias:field`.
pub const FIELD_STUB: &str = include_str!("stubs/field.stub");

/// Embedded stub template for `meridias:directive`.
pub const DIRECTIVE_STUB: &str = include_str!("stubs/directive.stub");

/// Embedded stub template for `meridias:scalar`.
pub const SCALAR_STUB: &str = include_str!("stubs/scalar.stub");

/// Embedded stub template for `meridias:interface`.
pub const INTERFACE_STUB: &str = include_str!("stubs/interface.stub");

/// Embedded stub template for `meridias:union`.
pub const UNION_STUB: &str = include_str!("stubs/union.stub");

/// Embedded stub template for `meridias:validator`.
pub const VALIDATOR_STUB: &str = include_str!("stubs/validator.stub");

/// Options passed to any [`MeridiasBeaconGeneratorCommand`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GeneratorOptions {
    /// Component name supplied by the user (e.g. `"CreatePost"`, `"recentPosts"`, `"User.fullName"`).
    pub name: String,
    /// Optional explicit parent GraphQL type name (used by `meridias:field`).
    pub type_name: Option<String>,
    /// Optional output directory override (defaults to mapping the configured namespace under `src/`).
    pub directory: Option<PathBuf>,
    /// Optional explicit Rust module namespace override.
    pub namespace: Option<String>,
    /// Overwrite the target file if it already exists (`--force`).
    pub force: bool,
}

impl GeneratorOptions {
    /// Creates [`GeneratorOptions`] for generating a component named `name`.
    #[must_use]
    pub fn new(name: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            type_name: None,
            directory: None,
            namespace: None,
            force: false,
        }
    }

    /// Sets an explicit target output directory.
    #[must_use]
    pub fn in_dir(mut self, dir: impl Into<PathBuf>) -> Self {
        self.directory = Some(dir.into());
        self
    }

    /// Sets an explicit parent GraphQL type name (for `meridias:field`).
    #[must_use]
    pub fn for_type(mut self, type_name: impl Into<String>) -> Self {
        self.type_name = Some(type_name.into());
        self
    }

    /// Sets `--force` overwrite behavior.
    #[must_use]
    pub const fn force(mut self, force: bool) -> Self {
        self.force = force;
        self
    }
}

/// Result produced after rendering and writing a scaffolded Rust source file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GeneratedFile {
    /// Destination path written on disk.
    pub path: PathBuf,
    /// Rendered Rust source code.
    pub content: String,
    /// `true` if an existing file was overwritten because `--force` was enabled.
    pub overwritten: bool,
}

/// Base abstraction mirroring `Nuwave\Lighthouse\Console\MeridiasBeaconGeneratorCommand`.
///
/// Handles namespace lookup, target path resolution, placeholder rendering, `--force` guards,
/// and writing generated Rust component files from embedded `.stub` templates.
pub trait MeridiasBeaconGeneratorCommand: Send + Sync + fmt::Debug {
    /// Human-readable component kind (e.g. `"Query"`, `"Mutation"`, `"Directive"`).
    fn kind(&self) -> &'static str;

    /// Embedded `.stub` template text.
    fn stub_template(&self) -> &'static str;

    /// Returns the default configured Rust namespace from [`MeridiasBeaconConfig::namespaces`].
    fn default_namespace<'a>(&self, config: &'a MeridiasBeaconConfig) -> &'a str;

    /// Computes the output Rust filename (without `.rs` extension) for `options`.
    fn file_stem(&self, options: &GeneratorOptions) -> Result<String> {
        let trimmed = options.name.trim();
        if trimmed.is_empty() {
            return Err(MeridiasBeaconError::Execution(format!(
                "{} generator requires a non-empty name.",
                self.kind()
            )));
        }
        Ok(to_snake_case(trimmed))
    }

    /// Builds the placeholder substitution map for `self.stub_template()`.
    fn placeholders(
        &self,
        options: &GeneratorOptions,
        namespace: &str,
    ) -> Result<BTreeMap<String, String>>;

    /// Resolves the target directory from an explicit override or `namespace`.
    fn target_directory(&self, config: &MeridiasBeaconConfig, options: &GeneratorOptions) -> PathBuf {
        if let Some(dir) = &options.directory {
            return dir.clone();
        }
        let namespace = options
            .namespace
            .as_deref()
            .unwrap_or_else(|| self.default_namespace(config));
        namespace_to_dir(namespace)
    }

    /// Renders the stub template into Rust source code without touching disk.
    fn render(&self, config: &MeridiasBeaconConfig, options: &GeneratorOptions) -> Result<String> {
        let namespace = options
            .namespace
            .as_deref()
            .unwrap_or_else(|| self.default_namespace(config));
        let vars = self.placeholders(options, namespace)?;
        Ok(render_stub(self.stub_template(), &vars))
    }

    /// Renders and writes the generated Rust file to disk.
    fn generate(
        &self,
        config: &MeridiasBeaconConfig,
        options: &GeneratorOptions,
    ) -> Result<GeneratedFile> {
        let stem = self.file_stem(options)?;
        let dir = self.target_directory(config, options);
        let path = dir.join(format!("{stem}.rs"));
        let existed = path.exists();
        if existed && !options.force {
            return Err(MeridiasBeaconError::Execution(format!(
                "{} file `{}` already exists (pass `--force` to overwrite).",
                self.kind(),
                path.display()
            )));
        }

        let content = self.render(config, options)?;
        fs::create_dir_all(&dir)?;
        fs::write(&path, &content)?;
        Ok(GeneratedFile {
            path,
            content,
            overwritten: existed,
        })
    }
}

/// Specialized generator abstraction mirroring `Nuwave\Lighthouse\Console\FieldGeneratorCommand`
/// for GraphQL field resolvers (`Query`, `Mutation`, `Subscription`, and object `Field` resolvers).
pub trait FieldGeneratorCommand: MeridiasBeaconGeneratorCommand {
    /// Default GraphQL parent object type name (e.g. `"Query"`, `"Mutation"`, `"Subscription"`).
    fn root_type_name(&self) -> &'static str;

    /// Splits `options.name` (accepting either `"fieldName"` or `"Type.fieldName"`) into
    /// `(type_name, field_name)`.
    fn split_coordinate(&self, options: &GeneratorOptions) -> Result<(String, String)> {
        let raw = options.name.trim();
        if raw.is_empty() {
            return Err(MeridiasBeaconError::Execution(format!(
                "{} generator requires a non-empty field name.",
                self.kind()
            )));
        }
        if let Some((ty, field)) = raw.split_once('.') {
            let ty = ty.trim();
            let field = field.trim();
            if ty.is_empty() || field.is_empty() {
                return Err(MeridiasBeaconError::Execution(format!(
                    "Invalid field coordinate `{raw}`: expected `Type.field`."
                )));
            }
            return Ok((ty.to_owned(), field.to_owned()));
        }
        let type_name = options
            .type_name
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| self.root_type_name())
            .to_owned();
        Ok((type_name, raw.to_owned()))
    }

    /// Standard placeholder set for field resolver stubs (`namespace`, `type_name`, `field_name`,
    /// `fn_name`, `struct_name`).
    fn field_placeholders(
        &self,
        options: &GeneratorOptions,
        namespace: &str,
    ) -> Result<BTreeMap<String, String>> {
        let (type_name, field_name) = self.split_coordinate(options)?;
        let fn_name = to_snake_case(&field_name);
        let struct_name = to_pascal_case(&field_name);
        let mut vars = BTreeMap::new();
        vars.insert("namespace".to_owned(), namespace.to_owned());
        vars.insert("type_name".to_owned(), type_name);
        vars.insert("field_name".to_owned(), field_name);
        vars.insert("fn_name".to_owned(), fn_name);
        vars.insert("struct_name".to_owned(), struct_name);
        Ok(vars)
    }
}

/// Generator backing `meridias:query`.
#[derive(Debug, Default, Clone, Copy)]
pub struct QueryGenerator;

impl MeridiasBeaconGeneratorCommand for QueryGenerator {
    fn kind(&self) -> &'static str {
        "Query"
    }

    fn stub_template(&self) -> &'static str {
        QUERY_STUB
    }

    fn default_namespace<'a>(&self, config: &'a MeridiasBeaconConfig) -> &'a str {
        config
            .namespaces
            .queries
            .first()
            .map_or("crate::graphql::queries", String::as_str)
    }

    fn placeholders(
        &self,
        options: &GeneratorOptions,
        namespace: &str,
    ) -> Result<BTreeMap<String, String>> {
        self.field_placeholders(options, namespace)
    }
}

impl FieldGeneratorCommand for QueryGenerator {
    fn root_type_name(&self) -> &'static str {
        "Query"
    }
}

/// Generator backing `meridias:mutation`.
#[derive(Debug, Default, Clone, Copy)]
pub struct MutationGenerator;

impl MeridiasBeaconGeneratorCommand for MutationGenerator {
    fn kind(&self) -> &'static str {
        "Mutation"
    }

    fn stub_template(&self) -> &'static str {
        MUTATION_STUB
    }

    fn default_namespace<'a>(&self, config: &'a MeridiasBeaconConfig) -> &'a str {
        config
            .namespaces
            .mutations
            .first()
            .map_or("crate::graphql::mutations", String::as_str)
    }

    fn placeholders(
        &self,
        options: &GeneratorOptions,
        namespace: &str,
    ) -> Result<BTreeMap<String, String>> {
        self.field_placeholders(options, namespace)
    }
}

impl FieldGeneratorCommand for MutationGenerator {
    fn root_type_name(&self) -> &'static str {
        "Mutation"
    }
}

/// Generator backing `meridias:subscription`.
#[derive(Debug, Default, Clone, Copy)]
pub struct SubscriptionGenerator;

impl MeridiasBeaconGeneratorCommand for SubscriptionGenerator {
    fn kind(&self) -> &'static str {
        "Subscription"
    }

    fn stub_template(&self) -> &'static str {
        SUBSCRIPTION_STUB
    }

    fn default_namespace<'a>(&self, config: &'a MeridiasBeaconConfig) -> &'a str {
        config
            .namespaces
            .subscriptions
            .first()
            .map_or("crate::graphql::subscriptions", String::as_str)
    }

    fn placeholders(
        &self,
        options: &GeneratorOptions,
        namespace: &str,
    ) -> Result<BTreeMap<String, String>> {
        self.field_placeholders(options, namespace)
    }
}

impl FieldGeneratorCommand for SubscriptionGenerator {
    fn root_type_name(&self) -> &'static str {
        "Subscription"
    }
}

/// Generator backing `meridias:field`.
#[derive(Debug, Default, Clone, Copy)]
pub struct FieldGenerator;

impl MeridiasBeaconGeneratorCommand for FieldGenerator {
    fn kind(&self) -> &'static str {
        "Field"
    }

    fn stub_template(&self) -> &'static str {
        FIELD_STUB
    }

    fn default_namespace<'a>(&self, config: &'a MeridiasBeaconConfig) -> &'a str {
        config
            .namespaces
            .queries
            .first()
            .map_or("crate::graphql::fields", String::as_str)
    }

    fn file_stem(&self, options: &GeneratorOptions) -> Result<String> {
        let (ty, field) = self.split_coordinate(options)?;
        Ok(format!("{}_{}", to_snake_case(&ty), to_snake_case(&field)))
    }

    fn placeholders(
        &self,
        options: &GeneratorOptions,
        namespace: &str,
    ) -> Result<BTreeMap<String, String>> {
        self.field_placeholders(options, namespace)
    }
}

impl FieldGeneratorCommand for FieldGenerator {
    fn root_type_name(&self) -> &'static str {
        "Query"
    }
}

/// Generator backing `meridias:directive`.
#[derive(Debug, Default, Clone, Copy)]
pub struct DirectiveGenerator;

impl MeridiasBeaconGeneratorCommand for DirectiveGenerator {
    fn kind(&self) -> &'static str {
        "Directive"
    }

    fn stub_template(&self) -> &'static str {
        DIRECTIVE_STUB
    }

    fn default_namespace<'a>(&self, config: &'a MeridiasBeaconConfig) -> &'a str {
        config
            .namespaces
            .directives
            .first()
            .map_or("crate::graphql::directives", String::as_str)
    }

    fn placeholders(
        &self,
        options: &GeneratorOptions,
        namespace: &str,
    ) -> Result<BTreeMap<String, String>> {
        let raw = options.name.trim().trim_start_matches('@');
        if raw.is_empty() {
            return Err(MeridiasBeaconError::Execution(
                "Directive generator requires a non-empty directive name.".to_owned(),
            ));
        }
        let stripped = raw.strip_suffix("Directive").unwrap_or(raw);
        let directive_name = to_camel_case(stripped);
        let base_pascal = to_pascal_case(stripped);
        let struct_name = format!("{base_pascal}Directive");

        let mut vars = BTreeMap::new();
        vars.insert("namespace".to_owned(), namespace.to_owned());
        vars.insert("directive_name".to_owned(), directive_name);
        vars.insert("struct_name".to_owned(), struct_name);
        Ok(vars)
    }
}

/// Generator backing `meridias:scalar`.
#[derive(Debug, Default, Clone, Copy)]
pub struct ScalarGenerator;

impl MeridiasBeaconGeneratorCommand for ScalarGenerator {
    fn kind(&self) -> &'static str {
        "Scalar"
    }

    fn stub_template(&self) -> &'static str {
        SCALAR_STUB
    }

    fn default_namespace<'a>(&self, config: &'a MeridiasBeaconConfig) -> &'a str {
        config
            .namespaces
            .scalars
            .first()
            .map_or("crate::graphql::scalars", String::as_str)
    }

    fn placeholders(
        &self,
        options: &GeneratorOptions,
        namespace: &str,
    ) -> Result<BTreeMap<String, String>> {
        simple_struct_placeholders("Scalar", options, namespace)
    }
}

/// Generator backing `meridias:interface`.
#[derive(Debug, Default, Clone, Copy)]
pub struct InterfaceGenerator;

impl MeridiasBeaconGeneratorCommand for InterfaceGenerator {
    fn kind(&self) -> &'static str {
        "Interface"
    }

    fn stub_template(&self) -> &'static str {
        INTERFACE_STUB
    }

    fn default_namespace<'a>(&self, config: &'a MeridiasBeaconConfig) -> &'a str {
        config
            .namespaces
            .interfaces
            .first()
            .map_or("crate::graphql::interfaces", String::as_str)
    }

    fn placeholders(
        &self,
        options: &GeneratorOptions,
        namespace: &str,
    ) -> Result<BTreeMap<String, String>> {
        simple_struct_placeholders("Interface", options, namespace)
    }
}

/// Generator backing `meridias:union`.
#[derive(Debug, Default, Clone, Copy)]
pub struct UnionGenerator;

impl MeridiasBeaconGeneratorCommand for UnionGenerator {
    fn kind(&self) -> &'static str {
        "Union"
    }

    fn stub_template(&self) -> &'static str {
        UNION_STUB
    }

    fn default_namespace<'a>(&self, config: &'a MeridiasBeaconConfig) -> &'a str {
        config
            .namespaces
            .unions
            .first()
            .map_or("crate::graphql::unions", String::as_str)
    }

    fn placeholders(
        &self,
        options: &GeneratorOptions,
        namespace: &str,
    ) -> Result<BTreeMap<String, String>> {
        simple_struct_placeholders("Union", options, namespace)
    }
}

/// Generator backing `meridias:validator`.
#[derive(Debug, Default, Clone, Copy)]
pub struct ValidatorGenerator;

impl MeridiasBeaconGeneratorCommand for ValidatorGenerator {
    fn kind(&self) -> &'static str {
        "Validator"
    }

    fn stub_template(&self) -> &'static str {
        VALIDATOR_STUB
    }

    fn default_namespace<'a>(&self, config: &'a MeridiasBeaconConfig) -> &'a str {
        config
            .namespaces
            .validators
            .first()
            .map_or("crate::graphql::validators", String::as_str)
    }

    fn placeholders(
        &self,
        options: &GeneratorOptions,
        namespace: &str,
    ) -> Result<BTreeMap<String, String>> {
        let raw = options.name.trim();
        if raw.is_empty() {
            return Err(MeridiasBeaconError::Execution(
                "Validator generator requires a non-empty name.".to_owned(),
            ));
        }
        let pascal = to_pascal_case(raw);
        let struct_name = if pascal.ends_with("Validator") {
            pascal
        } else {
            format!("{pascal}Validator")
        };
        let mut vars = BTreeMap::new();
        vars.insert("namespace".to_owned(), namespace.to_owned());
        vars.insert("struct_name".to_owned(), struct_name);
        Ok(vars)
    }
}

fn simple_struct_placeholders(
    kind: &str,
    options: &GeneratorOptions,
    namespace: &str,
) -> Result<BTreeMap<String, String>> {
    let raw = options.name.trim();
    if raw.is_empty() {
        return Err(MeridiasBeaconError::Execution(format!(
            "{kind} generator requires a non-empty name."
        )));
    }
    let mut vars = BTreeMap::new();
    vars.insert("namespace".to_owned(), namespace.to_owned());
    vars.insert("struct_name".to_owned(), to_pascal_case(raw));
    Ok(vars)
}

/// Replaces every `{{key}}` placeholder in `template` using `vars`.
#[must_use]
pub fn render_stub(template: &str, vars: &BTreeMap<String, String>) -> String {
    let mut rendered = template.to_owned();
    for (key, value) in vars {
        let token = format!("{{{{{key}}}}}");
        rendered = rendered.replace(&token, value);
    }
    rendered
}

/// Converts a Rust module namespace such as `"crate::graphql::queries"` into a relative source
/// directory path (`src/graphql/queries`).
#[must_use]
pub fn namespace_to_dir(namespace: &str) -> PathBuf {
    let mut path = PathBuf::from("src");
    for segment in namespace.split("::") {
        let trimmed = segment.trim();
        if trimmed.is_empty() || trimmed == "crate" {
            continue;
        }
        path.push(trimmed);
    }
    path
}

/// Converts an identifier (`"CreatePost"`, `"create-post"`, `"create_post"`) into `snake_case`.
#[must_use]
pub fn to_snake_case(input: &str) -> String {
    let mut out = String::with_capacity(input.len() + 4);
    let mut prev_is_lower_or_digit = false;
    for ch in input.chars() {
        if !ch.is_ascii_alphanumeric() {
            if !out.is_empty() && !out.ends_with('_') {
                out.push('_');
            }
            prev_is_lower_or_digit = false;
            continue;
        }
        if ch.is_ascii_uppercase() {
            if prev_is_lower_or_digit && !out.ends_with('_') {
                out.push('_');
            }
            out.push(ch.to_ascii_lowercase());
            prev_is_lower_or_digit = false;
        } else {
            out.push(ch);
            prev_is_lower_or_digit = true;
        }
    }
    let trimmed = out.trim_matches('_').to_owned();
    if trimmed.is_empty() {
        "item".to_owned()
    } else {
        trimmed
    }
}

/// Converts an identifier (`"create_post"`, `"create-post"`, `"CreatePost"`) into `PascalCase`.
#[must_use]
pub fn to_pascal_case(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut capitalize_next = true;
    for ch in input.chars() {
        if !ch.is_ascii_alphanumeric() {
            capitalize_next = true;
            continue;
        }
        if capitalize_next {
            out.push(ch.to_ascii_uppercase());
            capitalize_next = false;
        } else {
            out.push(ch);
        }
    }
    if out.is_empty() {
        "Item".to_owned()
    } else {
        out
    }
}

/// Converts an identifier into `camelCase` (used for GraphQL directive names like `@upperCase`).
#[must_use]
pub fn to_camel_case(input: &str) -> String {
    let pascal = to_pascal_case(input);
    let mut chars = pascal.chars();
    match chars.next() {
        Some(first) => format!("{}{}", first.to_ascii_lowercase(), chars.as_str()),
        None => "directive".to_owned(),
    }
}
