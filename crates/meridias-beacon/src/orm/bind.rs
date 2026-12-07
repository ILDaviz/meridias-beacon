//! Model binding (`@bind`): [`BindDirective`], [`BindDefinition`], [`ModelBinding`],
//! [`PendingBinding`], runtime resolution helpers, and schema-level [`validation`]
//! (`Bind/Validation/*`).

use std::collections::BTreeMap;
use std::sync::Arc;

use apollo_compiler::{Node, ast};
use serde_json::Value as JsonValue;

use crate::directives::Directive;
use crate::error::{MeridiasBeaconError, Result};
use crate::execution::{ArgumentSet, GraphQLObject, ResolvedValue, directive_string_arg};

use super::ModelRegistry;

/// SDL definition of `@bind`.
pub const BIND_DIRECTIVE_SDL: &str = "directive @bind(model: String, column: String, find: String) on ARGUMENT_DEFINITION | INPUT_FIELD_DEFINITION | FIELD_DEFINITION";

/// Built-in `@bind` directive parsed from SDL.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BindDirective {
    /// Target registered model name (e.g. `"Post"`).
    pub model: Option<String>,
    /// Database column used to look up the model (defaults to the model's primary key).
    pub column: Option<String>,
    /// Optional registered scope/finder name applied during lookup.
    pub find: Option<String>,
}

impl BindDirective {
    /// Parses a `@bind` SDL directive node.
    pub fn from_ast(directive: &ast::Directive) -> Result<Self> {
        let model = directive_string_arg(directive, "model");
        let column = directive_string_arg(directive, "column");
        let find = directive_string_arg(directive, "find");
        Ok(Self {
            model,
            column,
            find,
        })
    }
}

impl Directive for BindDirective {
    fn name(&self) -> &str {
        "bind"
    }

    fn definition(&self) -> &str {
        BIND_DIRECTIVE_SDL
    }
}

/// Resolved schema definition for a `@bind` target on a GraphQL argument.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BindDefinition {
    /// GraphQL argument name carrying `@bind`.
    pub argument_name: String,
    /// Exact registered model name to load.
    pub model_name: String,
    /// Database column used to match the argument value (e.g. `"id"`, `"slug"`).
    pub column: String,
    /// Optional registered finder/scope name.
    pub find: Option<String>,
    /// Whether the argument accepts a list of keys (`[ID!]`).
    pub is_list: bool,
    /// Whether the argument is non-null (`!`).
    pub non_null: bool,
}

/// Resolved model instance(s) produced by [`PendingBinding::resolve`].
#[derive(Debug, Clone)]
pub enum ModelBinding {
    /// Single model binding (`None` when nullable argument was `null`).
    Single(Option<Arc<dyn GraphQLObject>>),
    /// List model binding preserving input key order.
    Many(Vec<Arc<dyn GraphQLObject>>),
}

impl ModelBinding {
    /// Returns the bound single model if present.
    #[must_use]
    pub fn as_single(&self) -> Option<&Arc<dyn GraphQLObject>> {
        match self {
            Self::Single(opt) => opt.as_ref(),
            Self::Many(_) => None,
        }
    }

    /// Returns the slice of bound models for a list binding (empty for single bindings).
    #[must_use]
    pub fn as_many(&self) -> &[Arc<dyn GraphQLObject>] {
        match self {
            Self::Single(_) => &[],
            Self::Many(items) => items.as_slice(),
        }
    }

    /// Converts this binding into a [`ResolvedValue`].
    #[must_use]
    pub fn into_resolved_value(self) -> ResolvedValue {
        match self {
            Self::Single(Some(obj)) => ResolvedValue::Object(obj),
            Self::Single(None) => ResolvedValue::Null,
            Self::Many(items) => {
                ResolvedValue::List(items.into_iter().map(ResolvedValue::Object).collect())
            }
        }
    }
}

/// Unresolved model binding ready to be queried against a [`ModelRegistry`].
#[derive(Debug, Clone)]
pub struct PendingBinding {
    /// Schema definition describing the target model and lookup column.
    pub definition: BindDefinition,
    /// Coerced GraphQL argument key (or array of keys).
    pub raw_value: JsonValue,
}

impl PendingBinding {
    /// Creates a new [`PendingBinding`].
    #[must_use]
    pub fn new(definition: BindDefinition, raw_value: JsonValue) -> Self {
        Self {
            definition,
            raw_value,
        }
    }

    /// Resolves this binding against `models`.
    ///
    /// - Returns `ModelBinding::Single(None)` for a `null` value on a nullable single argument.
    /// - Returns `MeridiasBeaconError::ClientSafeModelNotFound` when a requested record does not exist.
    pub async fn resolve(&self, models: &ModelRegistry) -> Result<ModelBinding> {
        let model = models.get(&self.definition.model_name).ok_or_else(|| {
            MeridiasBeaconError::directive(format!(
                "@bind model `{}` is not registered.",
                self.definition.model_name
            ))
        })?;

        let column = if self.definition.column.is_empty() {
            model.primary_key()
        } else {
            self.definition.column.as_str()
        };

        if self.definition.is_list {
            if self.raw_value.is_null() {
                if self.definition.non_null {
                    return Err(MeridiasBeaconError::model_not_found(
                        self.definition.model_name.clone(),
                        format!(
                            "No query results for model [{}].",
                            self.definition.model_name
                        ),
                    ));
                }
                return Ok(ModelBinding::Many(Vec::new()));
            }

            let items = match &self.raw_value {
                JsonValue::Array(arr) => arr.as_slice(),
                other => std::slice::from_ref(other),
            };

            let mut resolved = Vec::with_capacity(items.len());
            for item in items {
                if item.is_null() {
                    return Err(MeridiasBeaconError::model_not_found(
                        self.definition.model_name.clone(),
                        format!(
                            "No query results for model [{}] with `{column}` = null.",
                            self.definition.model_name
                        ),
                    ));
                }
                let found = model
                    .find_by_column(column, item, self.definition.find.as_deref())
                    .await?
                    .ok_or_else(|| {
                        MeridiasBeaconError::model_not_found(
                            self.definition.model_name.clone(),
                            format!(
                                "No query results for model [{}] with `{column}` = {item}.",
                                self.definition.model_name
                            ),
                        )
                    })?;
                resolved.push(found);
            }

            return Ok(ModelBinding::Many(resolved));
        }

        // Single model binding.
        if self.raw_value.is_null() {
            if self.definition.non_null {
                return Err(MeridiasBeaconError::model_not_found(
                    self.definition.model_name.clone(),
                    format!(
                        "No query results for model [{}].",
                        self.definition.model_name
                    ),
                ));
            }
            return Ok(ModelBinding::Single(None));
        }

        let found = model
            .find_by_column(column, &self.raw_value, self.definition.find.as_deref())
            .await?
            .ok_or_else(|| {
                MeridiasBeaconError::model_not_found(
                    self.definition.model_name.clone(),
                    format!(
                        "No query results for model [{}] with `{column}` = {}.",
                        self.definition.model_name, self.raw_value
                    ),
                )
            })?;

        Ok(ModelBinding::Single(Some(found)))
    }
}

/// Collects all [`PendingBinding`]s declared via `@bind` on arguments (or field-level `@bind`)
/// of a GraphQL field invocation.
pub fn collect_pending_bindings(
    field_directives: &[Node<ast::Directive>],
    arg_set: &ArgumentSet,
    models: &ModelRegistry,
) -> Result<Vec<PendingBinding>> {
    let mut pending = Vec::new();

    // Optional field-level `@bind(model: "...")` fallback when an argument carries `@bind` without `model`.
    let field_bind = field_directives
        .iter()
        .find(|d| d.name == "bind")
        .map(|d| BindDirective::from_ast(d.as_ref()))
        .transpose()?;

    for arg in arg_set.arguments.values() {
        let Some(dir) = arg.directive("bind") else {
            continue;
        };
        let parsed = BindDirective::from_ast(dir.as_ref())?;
        let model_name = parsed
            .model
            .or_else(|| field_bind.as_ref().and_then(|fb| fb.model.clone()))
            .ok_or_else(|| {
                MeridiasBeaconError::directive(format!(
                    "@bind on argument `{}` requires a `model` name.",
                    arg.name
                ))
            })?;

        let default_pk = models
            .get(&model_name)
            .map(|m| m.primary_key().to_owned())
            .unwrap_or_else(|| "id".to_owned());

        let column = parsed
            .column
            .or_else(|| field_bind.as_ref().and_then(|fb| fb.column.clone()))
            .unwrap_or(default_pk);

        let find = parsed
            .find
            .or_else(|| field_bind.as_ref().and_then(|fb| fb.find.clone()));

        let def = BindDefinition {
            argument_name: arg.name.clone(),
            model_name,
            column,
            find,
            is_list: arg.type_info.is_list(),
            non_null: arg.type_info.is_non_null(),
        };

        pending.push(PendingBinding::new(def, arg.to_json()));
    }

    Ok(pending)
}

/// Collects and resolves all `@bind` arguments on a field into a map keyed by argument name.
pub async fn resolve_bindings(
    field_directives: &[Node<ast::Directive>],
    arg_set: &ArgumentSet,
    models: &ModelRegistry,
) -> Result<BTreeMap<String, ModelBinding>> {
    let pending = collect_pending_bindings(field_directives, arg_set, models)?;
    let mut resolved = BTreeMap::new();
    for item in pending {
        let name = item.definition.argument_name.clone();
        let binding = item.resolve(models).await?;
        resolved.insert(name, binding);
    }
    Ok(resolved)
}

/// Schema-time validation rules for `@bind` (mirroring `nuwave/lighthouse`'s `Bind/Validation/*`).
pub mod validation {
    use apollo_compiler::ast;

    use crate::error::{MeridiasBeaconError, Result};
    use crate::orm::ModelRegistry;

    use super::{BindDefinition, BindDirective};

    /// Validates a single `@bind` directive on an `InputValueDefinition` (argument or input field).
    ///
    /// Checks:
    /// 1. `model` is specified (either on the argument `@bind` or inherited from a field `@bind`) and non-empty.
    /// 2. `column` (when specified) is a valid SQL identifier.
    /// 3. When `models` is provided, verifies the target model is registered and (if `column` is specified)
    ///    matches an existing column on that model.
    pub fn validate_bind_directive(
        arg_def: &ast::InputValueDefinition,
        directive: &ast::Directive,
        inherited_field_bind: Option<&BindDirective>,
        models: Option<&ModelRegistry>,
    ) -> Result<BindDefinition> {
        let parsed = BindDirective::from_ast(directive)?;
        let model_name = parsed
            .model
            .or_else(|| inherited_field_bind.and_then(|fb| fb.model.clone()))
            .filter(|m| !m.trim().is_empty())
            .ok_or_else(|| {
                MeridiasBeaconError::definition(format!(
                    "@bind on argument `{}` requires a non-empty `model` argument.",
                    arg_def.name
                ))
            })?;

        let explicit_column = parsed
            .column
            .or_else(|| inherited_field_bind.and_then(|fb| fb.column.clone()));

        if let Some(col_name) = &explicit_column
            && !is_valid_column_identifier(col_name)
        {
            return Err(MeridiasBeaconError::definition(format!(
                "@bind on argument `{}` has invalid column identifier `{col_name}`.",
                arg_def.name
            )));
        }

        let column = if let Some(registry) = models {
            let model = registry.get(&model_name).ok_or_else(|| {
                MeridiasBeaconError::definition(format!(
                    "@bind on argument `{}` references unregistered model `{model_name}`.",
                    arg_def.name
                ))
            })?;

            if let Some(col_name) = explicit_column {
                let known_columns = model.columns();
                if !known_columns.is_empty()
                    && !known_columns
                        .iter()
                        .any(|c| c.name == col_name || c.field == col_name)
                {
                    return Err(MeridiasBeaconError::definition(format!(
                        "@bind on argument `{}` references unknown column `{col_name}` on model `{model_name}`.",
                        arg_def.name
                    )));
                }
                col_name
            } else {
                model.primary_key().to_owned()
            }
        } else {
            explicit_column.unwrap_or_else(|| "id".to_owned())
        };

        let is_list = matches!(arg_def.ty.as_ref(), ast::Type::List(_) | ast::Type::NonNullList(_));
        let non_null = matches!(
            arg_def.ty.as_ref(),
            ast::Type::NonNullNamed(_) | ast::Type::NonNullList(_)
        );

        let find = parsed
            .find
            .or_else(|| inherited_field_bind.and_then(|fb| fb.find.clone()));

        Ok(BindDefinition {
            argument_name: arg_def.name.as_str().to_owned(),
            model_name,
            column,
            find,
            is_list,
            non_null,
        })
    }

    /// Validates all `@bind` directives declared on `field_def` and its arguments.
    pub fn validate_field_bindings(
        field_def: &ast::FieldDefinition,
        models: Option<&ModelRegistry>,
    ) -> Result<Vec<BindDefinition>> {
        let field_bind = field_def
            .directives
            .get("bind")
            .map(|d| BindDirective::from_ast(d.as_ref()))
            .transpose()?;

        let mut defs = Vec::new();
        for arg_def in &field_def.arguments {
            if let Some(dir) = arg_def.directives.get("bind") {
                defs.push(validate_bind_directive(
                    arg_def,
                    dir,
                    field_bind.as_ref(),
                    models,
                )?);
            }
        }

        if let Some(fb) = &field_bind
            && defs.is_empty()
            && fb.model.as_deref().is_none_or(|m| m.trim().is_empty())
        {
            return Err(MeridiasBeaconError::definition(format!(
                "@bind on field `{}` requires a non-empty `model` argument.",
                field_def.name
            )));
        }

        Ok(defs)
    }

    fn is_valid_column_identifier(ident: &str) -> bool {
        let mut chars = ident.chars();
        let Some(first) = chars.next() else {
            return false;
        };
        (first.is_ascii_alphabetic() || first == '_')
            && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
    }
}
