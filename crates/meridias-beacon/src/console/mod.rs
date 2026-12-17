//! Artisan console CLI commands (`meridias:*`) and scaffolding generators built on `laravel::console`.

pub mod commands;
pub mod generator;

pub use commands::{
    CacheCommand, ClearCacheCommand, ClearQueryCacheCommand, ClearSchemaCacheCommand,
    DirectiveCommand, FieldCommand, IdeHelperCommand, InterfaceCommand,
    MERIDIAS_BEACON_CONSOLE_COMMANDS, MutationCommand, PrintSchemaCommand, QueryCommand, ScalarCommand,
    SubscriptionCommand, UnionCommand, ValidateSchemaCommand, ValidatorCommand,
    all_console_commands, register_console_commands,
};
pub use generator::{
    DIRECTIVE_STUB, DirectiveGenerator, FIELD_STUB, FieldGenerator, FieldGeneratorCommand,
    GeneratedFile, GeneratorOptions, INTERFACE_STUB, InterfaceGenerator,
    MeridiasBeaconGeneratorCommand, MUTATION_STUB, MutationGenerator, QUERY_STUB, QueryGenerator,
    SCALAR_STUB, SUBSCRIPTION_STUB, ScalarGenerator, SubscriptionGenerator, UNION_STUB,
    UnionGenerator, VALIDATOR_STUB, ValidatorGenerator, namespace_to_dir, render_stub,
    to_camel_case, to_pascal_case, to_snake_case,
};
