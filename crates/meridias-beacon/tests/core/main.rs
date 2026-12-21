//! Grouped integration tests for core framework, scalars, directives, validation, security, and console commands.

#![forbid(unsafe_code)]

mod argument_validation;
mod config_provider_errors;
mod console_commands;
mod core_proc_macros;
mod directives_execution;
mod scalars_and_directives;
mod security_and_throttling;
mod validator_macro;
mod void_directive;
