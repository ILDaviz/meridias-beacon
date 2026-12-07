//! Rule gathering (`RulesGatherer`), directive models (`@rules`, `@rulesForArray`,
//! `@validate`, `@validator`), `ArgumentValidation`, `ArgumentSetValidation`, and
//! `WithReferenceRule` path rewriting for nested inputs and lists.

use std::collections::BTreeMap;
use std::fmt;
use std::sync::Arc;

use apollo_compiler::ast;
use apollo_compiler::schema::ExtendedType;
use apollo_compiler::{Node, Schema};
use laravel::validation::Rules as LaravelRules;
use serde_json::{Map as JsonMap, Value as JsonValue};

use crate::directives::{ArgDirective, ArgDirectiveForArray, Directive};
use crate::error::{MeridiasBeaconError, Result};
use crate::execution::{Argument, ArgumentSet};

use super::validator::{AsyncValidationRule, ValidatorRegistry};

/// SDL definition of `@rules`.
pub const RULES_DIRECTIVE_SDL: &str = "directive @rules(apply: [String!]!, messages: [RulesMessage!], attribute: String) repeatable on ARGUMENT_DEFINITION | INPUT_FIELD_DEFINITION";

/// SDL definition of `@rulesForArray`.
pub const RULES_FOR_ARRAY_DIRECTIVE_SDL: &str = "directive @rulesForArray(apply: [String!]!, messages: [RulesMessage!], attribute: String) repeatable on ARGUMENT_DEFINITION | INPUT_FIELD_DEFINITION";

/// SDL definition of `@validate`.
pub const VALIDATE_DIRECTIVE_SDL: &str = "directive @validate on FIELD_DEFINITION | INPUT_OBJECT";

/// SDL definition of `@validator`.
pub const VALIDATOR_DIRECTIVE_SDL: &str =
    "directive @validator(class: String) on FIELD_DEFINITION | INPUT_OBJECT";

/// Built-in `@rules` directive parsed from an SDL argument or input field.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RulesDirective {
    /// Validation rules to apply (e.g. `["required", "email", "min:5"]`).
    pub apply: Vec<String>,
    /// Custom rule-specific error messages (`rule_name -> message`).
    pub messages: BTreeMap<String, String>,
    /// Optional human-readable `:attribute` label override.
    pub attribute: Option<String>,
}

impl RulesDirective {
    /// Parses a `@rules` SDL directive node.
    pub fn from_ast(directive: &ast::Directive) -> Result<Self> {
        parse_rules_like_directive(directive, "@rules")
    }
}

impl Directive for RulesDirective {
    fn name(&self) -> &str {
        "rules"
    }

    fn definition(&self) -> &str {
        RULES_DIRECTIVE_SDL
    }
}

impl ArgDirective for RulesDirective {}

/// Built-in `@rulesForArray` directive validating a list argument as a whole.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RulesForArrayDirective {
    /// Validation rules applied to the array itself (e.g. `["min:1", "max:5", "distinct"]`).
    pub apply: Vec<String>,
    /// Custom rule-specific error messages (`rule_name -> message`).
    pub messages: BTreeMap<String, String>,
    /// Optional human-readable `:attribute` label override.
    pub attribute: Option<String>,
}

impl RulesForArrayDirective {
    /// Parses a `@rulesForArray` SDL directive node.
    pub fn from_ast(directive: &ast::Directive) -> Result<Self> {
        let parsed = parse_rules_like_directive(directive, "@rulesForArray")?;
        Ok(Self {
            apply: parsed.apply,
            messages: parsed.messages,
            attribute: parsed.attribute,
        })
    }
}

impl Directive for RulesForArrayDirective {
    fn name(&self) -> &str {
        "rulesForArray"
    }

    fn definition(&self) -> &str {
        RULES_FOR_ARRAY_DIRECTIVE_SDL
    }
}

impl ArgDirectiveForArray for RulesForArrayDirective {}

/// Built-in `@validate` directive enabling recursive validation of nested arguments/inputs.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ValidateDirective;

impl Directive for ValidateDirective {
    fn name(&self) -> &str {
        "validate"
    }

    fn definition(&self) -> &str {
        VALIDATE_DIRECTIVE_SDL
    }
}

/// Built-in `@validator` directive binding a registered [`Validator`](super::Validator)
/// to a field or input object.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ValidatorDirective {
    /// Explicit registered validator name, or `None` to use the default naming convention.
    pub class: Option<String>,
}

impl ValidatorDirective {
    /// Parses a `@validator` SDL directive node.
    pub fn from_ast(directive: &ast::Directive) -> Result<Self> {
        let mut class = None;
        for arg in &directive.arguments {
            if arg.name == "class"
                && let Some(s) = arg.value.as_str()
            {
                class = Some(s.to_owned());
            }
        }
        Ok(Self { class })
    }

    /// Resolves the validator class name for a field (`<ParentType><PascalField>Validator`).
    #[must_use]
    pub fn resolve_field_class(&self, parent_type: &str, field_name: &str) -> String {
        if let Some(class) = &self.class {
            return class.clone();
        }
        format!("{parent_type}{}Validator", to_pascal_case(field_name))
    }

    /// Resolves the validator class name for an input object (`<InputType>Validator`).
    #[must_use]
    pub fn resolve_input_class(&self, input_type_name: &str) -> String {
        if let Some(class) = &self.class {
            return class.clone();
        }
        format!("{input_type_name}Validator")
    }
}

impl Directive for ValidatorDirective {
    fn name(&self) -> &str {
        "validator"
    }

    fn definition(&self) -> &str {
        VALIDATOR_DIRECTIVE_SDL
    }
}

/// Rewrites relative sibling field references inside validation rule strings when nested
/// inside input objects or lists (matching Lighthouse's `WithReferenceRule`).
///
/// Examples with `scope_prefix = "input.items.0"`:
/// - `"same:password"` -> `"same:input.items.0.password"`
/// - `"required_with:first_name,last_name"` -> `"required_with:input.items.0.first_name,input.items.0.last_name"`
/// - `"required_if:kind,company"` -> `"required_if:input.items.0.kind,company"`
/// - `"same:^global_password"` -> `"same:global_password"` (`^` anchors to root arguments)
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WithReferenceRule {
    raw_rule: String,
}

impl WithReferenceRule {
    /// Wraps a validation rule string for scope-relative reference qualification.
    #[must_use]
    pub fn new(rule: impl Into<String>) -> Self {
        Self {
            raw_rule: rule.into(),
        }
    }

    /// Returns the original unrewritten rule string.
    #[must_use]
    pub fn raw(&self) -> &str {
        &self.raw_rule
    }

    /// Qualifies any relative field reference arguments using `scope_prefix`.
    #[must_use]
    pub fn qualify(&self, scope_prefix: &str) -> String {
        Self::qualify_rule(&self.raw_rule, scope_prefix)
    }

    /// Rewrites relative field references in `rule` against `scope_prefix`.
    #[must_use]
    pub fn qualify_rule(rule: &str, scope_prefix: &str) -> String {
        let Some((rule_name, param_str)) = rule.split_once(':') else {
            return rule.to_owned();
        };

        let normalized = rule_name.trim().to_ascii_lowercase();
        match normalized.as_str() {
            // Single field-reference parameter: `same:other`, `different:other`, `gt:other`, etc.
            "same" | "different" | "gt" | "gte" | "lt" | "lte" | "before" | "before_or_equal"
            | "after" | "after_or_equal" => {
                let target = qualify_field_ref(param_str.trim(), scope_prefix);
                format!("{rule_name}:{target}")
            }
            // All comma-separated parameters are field references.
            "required_with"
            | "required_with_all"
            | "required_without"
            | "required_without_all"
            | "present_with"
            | "present_with_all"
            | "missing_with"
            | "missing_with_all"
            | "prohibits" => {
                let parts: Vec<String> = param_str
                    .split(',')
                    .map(|p| qualify_field_ref(p.trim(), scope_prefix))
                    .collect();
                format!("{rule_name}:{}", parts.join(","))
            }
            // First parameter is a field reference; remaining parameters are comparison values.
            "required_if" | "required_unless" | "prohibited_if" | "prohibited_unless"
            | "present_if" | "present_unless" | "missing_if" | "missing_unless" | "accepted_if"
            | "declined_if" => {
                let mut parts = param_str.split(',');
                let Some(first) = parts.next() else {
                    return rule.to_owned();
                };
                let qualified_first = qualify_field_ref(first.trim(), scope_prefix);
                let rest: Vec<&str> = parts.collect();
                if rest.is_empty() {
                    format!("{rule_name}:{qualified_first}")
                } else {
                    format!("{rule_name}:{qualified_first},{}", rest.join(","))
                }
            }
            _ => rule.to_owned(),
        }
    }
}

/// Gathered validation rules, custom messages, and attribute label for a single argument path.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ArgumentValidation {
    /// Dotted argument path (e.g. `"email"`, `"input.email"`, `"items.0.sku"`).
    pub path: String,
    /// Ordered list of validation rule strings.
    pub rules: Vec<String>,
    /// Custom error messages keyed by rule name (e.g. `"required"` -> `"..."`).
    pub messages: BTreeMap<String, String>,
    /// Optional human-readable `:attribute` label.
    pub attribute: Option<String>,
}

/// Complete gathered validation plan for an [`ArgumentSet`] (matching Lighthouse's
/// `ArgumentSetValidation`).
#[derive(Default)]
pub struct ArgumentSetValidation {
    /// Validation rules keyed by dotted argument path.
    pub rules: BTreeMap<String, Vec<String>>,
    /// Custom error messages keyed by `"<path>.<rule>"` or `"<rule>"`.
    pub messages: BTreeMap<String, String>,
    /// Custom `:attribute` labels keyed by dotted argument path.
    pub attributes: BTreeMap<String, String>,
    /// Collected `(scope_prefix, validator_name)` bindings from `@validator`.
    pub validators: Vec<(String, String)>,
    /// Custom async validation rules keyed by dotted argument path.
    pub async_rules: BTreeMap<String, Vec<Arc<dyn AsyncValidationRule>>>,
    /// Native `laravel::validation::Rules` sets collected from [`Validator::laravel_rules`](super::Validator::laravel_rules).
    pub laravel_rules: Vec<(String, LaravelRules)>,
}

impl fmt::Debug for ArgumentSetValidation {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ArgumentSetValidation")
            .field("rules", &self.rules)
            .field("messages", &self.messages)
            .field("attributes", &self.attributes)
            .field("validators", &self.validators)
            .field(
                "async_rules",
                &self.async_rules.keys().collect::<Vec<_>>(),
            )
            .field("laravel_rules_count", &self.laravel_rules.len())
            .finish()
    }
}

impl ArgumentSetValidation {
    /// Creates an empty [`ArgumentSetValidation`].
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Returns `true` when no rules, validators, async rules, or Laravel rules were gathered.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.rules.is_empty()
            && self.validators.is_empty()
            && self.async_rules.is_empty()
            && self.laravel_rules.is_empty()
    }

    /// Adds a single [`ArgumentValidation`] entry into this set.
    pub fn add_argument(&mut self, validation: ArgumentValidation) {
        if !validation.rules.is_empty() {
            self.rules
                .entry(validation.path.clone())
                .or_default()
                .extend(validation.rules);
        }
        for (rule_name, msg) in validation.messages {
            self.messages
                .insert(format!("{}.{rule_name}", validation.path), msg);
        }
        if let Some(attr) = validation.attribute {
            self.attributes.insert(validation.path, attr);
        }
    }

    /// Merges another [`ArgumentSetValidation`] into `self`.
    pub fn merge(&mut self, other: Self) {
        for (path, rules) in other.rules {
            self.rules.entry(path).or_default().extend(rules);
        }
        for (k, v) in other.messages {
            self.messages.insert(k, v);
        }
        for (k, v) in other.attributes {
            self.attributes.insert(k, v);
        }
        self.validators.extend(other.validators);
        for (path, rules) in other.async_rules {
            self.async_rules.entry(path).or_default().extend(rules);
        }
        self.laravel_rules.extend(other.laravel_rules);
    }
}

/// Recursively gathers validation rules from field directives (`@validate`, `@validator`),
/// argument/input-field directives (`@rules`, `@rulesForArray`), input-object `@validator`,
/// omitted required SDL fields, and registered [`Validator`](super::Validator) instances.
#[derive(Debug, Default, Clone, Copy)]
pub struct RulesGatherer;

impl RulesGatherer {
    /// Gathers all validation rules for a GraphQL field invocation.
    pub fn gather(
        parent_type: &str,
        field_name: &str,
        field_directives: &[Node<ast::Directive>],
        args: &ArgumentSet,
        schema: Option<&Schema>,
        validator_registry: Option<&ValidatorRegistry>,
    ) -> Result<ArgumentSetValidation> {
        let mut out = ArgumentSetValidation::new();

        // 1. Field-level @validator directives.
        for dir in field_directives {
            if dir.name == "validator" {
                let parsed = ValidatorDirective::from_ast(dir)?;
                let class = parsed.resolve_field_class(parent_type, field_name);
                out.validators.push((String::new(), class));
            }
        }

        // 2. Gather from present arguments in ArgumentSet.
        let arg_defs = schema.and_then(|s| find_field_arg_defs(s, parent_type, field_name));
        Self::gather_argument_set(&mut out, args, "", schema, arg_defs)?;

        // 3. Expand registered Validator instances if registry is provided.
        if let Some(registry) = validator_registry {
            let root_json = args.to_json_map();
            let validator_bindings = out.validators.clone();
            for (scope_prefix, validator_name) in validator_bindings {
                let validator = registry.get(&validator_name).ok_or_else(|| {
                    MeridiasBeaconError::directive(format!(
                        "Validator `{validator_name}` is not registered."
                    ))
                })?;

                let scoped_args = extract_scoped_object(&root_json, &scope_prefix);
                let rules_map = validator.rules(&scoped_args);
                for (field_path, rule_list) in rules_map {
                    let full_path = join_path(&scope_prefix, &field_path);
                    let qualified: Vec<String> = rule_list
                        .into_iter()
                        .map(|r| WithReferenceRule::qualify_rule(&r, &scope_prefix))
                        .collect();
                    out.rules.entry(full_path).or_default().extend(qualified);
                }

                for (msg_key, msg_val) in validator.messages() {
                    let full_key = if scope_prefix.is_empty() || !msg_key.contains('.') {
                        msg_key
                    } else {
                        format!("{scope_prefix}.{msg_key}")
                    };
                    out.messages.insert(full_key, msg_val);
                }

                for (attr_key, attr_val) in validator.attributes() {
                    let full_key = join_path(&scope_prefix, &attr_key);
                    out.attributes.insert(full_key, attr_val);
                }

                for (async_field, rules) in validator.async_rules() {
                    let full_key = join_path(&scope_prefix, &async_field);
                    out.async_rules.entry(full_key).or_default().extend(rules);
                }

                if let Some(laravel_rules) = validator.laravel_rules(&scoped_args) {
                    out.laravel_rules.push((scope_prefix, laravel_rules));
                }
            }
        }

        Ok(out)
    }

    fn gather_argument_set(
        out: &mut ArgumentSetValidation,
        args: &ArgumentSet,
        scope_prefix: &str,
        schema: Option<&Schema>,
        input_field_defs: Option<&[Node<ast::InputValueDefinition>]>,
    ) -> Result<()> {
        // Check omitted arguments/input fields from SDL that carry @rules or @rulesForArray.
        if let Some(defs) = input_field_defs {
            for def in defs {
                let name = def.name.as_str();
                if !args.has(name) {
                    let full_path = join_path(scope_prefix, name);
                    Self::collect_directives_on_value(
                        out,
                        &def.directives,
                        &full_path,
                        scope_prefix,
                        is_ast_list_type(&def.ty),
                        None,
                    )?;
                }
            }
        }

        for (name, arg) in &args.arguments {
            let full_path = join_path(scope_prefix, name);
            Self::gather_argument(out, arg, &full_path, scope_prefix, schema)?;
        }

        Ok(())
    }

    fn gather_argument(
        out: &mut ArgumentSetValidation,
        arg: &Argument,
        full_path: &str,
        scope_prefix: &str,
        schema: Option<&Schema>,
    ) -> Result<()> {
        let is_list = arg.type_info.is_list() || arg.value.is_array();
        Self::collect_directives_on_value(
            out,
            &arg.directives,
            full_path,
            scope_prefix,
            is_list,
            Some(&arg.value),
        )?;

        let inner_type_name = arg.type_info.inner_named().name.as_str();
        let input_obj_def = schema.and_then(|s| match s.types.get(inner_type_name) {
            Some(ExtendedType::InputObject(io)) => Some(io),
            _ => None,
        });

        // Recurse into nested input object.
        if let Some(nested) = &arg.nested {
            // Check @validator on the nested input object type (either via ArgumentSet.directives or schema).
            let mut saw_validator = false;
            for dir in &nested.directives {
                if dir.name == "validator" {
                    let parsed = ValidatorDirective::from_ast(dir)?;
                    let class = parsed.resolve_input_class(inner_type_name);
                    out.validators.push((full_path.to_owned(), class));
                    saw_validator = true;
                }
            }
            if !saw_validator && let Some(io_def) = input_obj_def {
                for dir in io_def.directives.iter() {
                    if dir.name == "validator" {
                        let parsed = ValidatorDirective::from_ast(dir)?;
                        let class = parsed.resolve_input_class(inner_type_name);
                        out.validators.push((full_path.to_owned(), class));
                    }
                }
            }

            let field_defs = input_obj_def.map(|io| {
                io.fields
                    .values()
                    .map(|f| f.node.clone())
                    .collect::<Vec<_>>()
            });
            Self::gather_argument_set(
                out,
                nested,
                full_path,
                schema,
                field_defs.as_deref(),
            )?;
        }

        // Recurse into list of nested input objects.
        if !arg.nested_list.is_empty() {
            let field_defs = input_obj_def.map(|io| {
                io.fields
                    .values()
                    .map(|f| f.node.clone())
                    .collect::<Vec<_>>()
            });
            for (idx, item_set) in arg.nested_list.iter().enumerate() {
                let item_path = format!("{full_path}.{idx}");

                let mut saw_validator = false;
                for dir in &item_set.directives {
                    if dir.name == "validator" {
                        let parsed = ValidatorDirective::from_ast(dir)?;
                        let class = parsed.resolve_input_class(inner_type_name);
                        out.validators.push((item_path.clone(), class));
                        saw_validator = true;
                    }
                }
                if !saw_validator && let Some(io_def) = input_obj_def {
                    for dir in io_def.directives.iter() {
                        if dir.name == "validator" {
                            let parsed = ValidatorDirective::from_ast(dir)?;
                            let class = parsed.resolve_input_class(inner_type_name);
                            out.validators.push((item_path.clone(), class));
                        }
                    }
                }

                Self::gather_argument_set(
                    out,
                    item_set,
                    &item_path,
                    schema,
                    field_defs.as_deref(),
                )?;
            }
        }

        Ok(())
    }

    fn collect_directives_on_value(
        out: &mut ArgumentSetValidation,
        directives: &[Node<ast::Directive>],
        full_path: &str,
        scope_prefix: &str,
        is_list: bool,
        value: Option<&JsonValue>,
    ) -> Result<()> {
        for dir in directives {
            if dir.name == "rulesForArray" {
                let parsed = RulesForArrayDirective::from_ast(dir)?;
                let qualified_rules = parsed
                    .apply
                    .into_iter()
                    .map(|r| WithReferenceRule::qualify_rule(&r, scope_prefix))
                    .collect();
                out.add_argument(ArgumentValidation {
                    path: full_path.to_owned(),
                    rules: qualified_rules,
                    messages: parsed.messages,
                    attribute: parsed.attribute,
                });
            } else if dir.name == "rules" {
                let parsed = RulesDirective::from_ast(dir)?;
                if is_list {
                    if let Some(JsonValue::Array(items)) = value {
                        for idx in 0..items.len() {
                            let elem_path = format!("{full_path}.{idx}");
                            let qualified_rules = parsed
                                .apply
                                .iter()
                                .map(|r| WithReferenceRule::qualify_rule(r, scope_prefix))
                                .collect();
                            out.add_argument(ArgumentValidation {
                                path: elem_path,
                                rules: qualified_rules,
                                messages: parsed.messages.clone(),
                                attribute: parsed.attribute.clone(),
                            });
                        }
                    } else {
                        // Missing or null list with @rules (e.g. `required`): validate at list path.
                        let qualified_rules = parsed
                            .apply
                            .into_iter()
                            .map(|r| WithReferenceRule::qualify_rule(&r, scope_prefix))
                            .collect();
                        out.add_argument(ArgumentValidation {
                            path: full_path.to_owned(),
                            rules: qualified_rules,
                            messages: parsed.messages,
                            attribute: parsed.attribute,
                        });
                    }
                } else {
                    let qualified_rules = parsed
                        .apply
                        .into_iter()
                        .map(|r| WithReferenceRule::qualify_rule(&r, scope_prefix))
                        .collect();
                    out.add_argument(ArgumentValidation {
                        path: full_path.to_owned(),
                        rules: qualified_rules,
                        messages: parsed.messages,
                        attribute: parsed.attribute,
                    });
                }
            }
        }
        Ok(())
    }
}

fn parse_rules_like_directive(
    directive: &ast::Directive,
    directive_label: &str,
) -> Result<RulesDirective> {
    let mut apply = Vec::new();
    let mut messages = BTreeMap::new();
    let mut attribute = None;

    for arg in &directive.arguments {
        match arg.name.as_str() {
            "apply" => match arg.value.as_ref() {
                ast::Value::List(items) => {
                    for item in items {
                        if let Some(s) = item.as_str() {
                            apply.push(s.to_owned());
                        } else {
                            return Err(MeridiasBeaconError::directive(format!(
                                "{directive_label}(apply) entries must be strings"
                            )));
                        }
                    }
                }
                ast::Value::String(s) => {
                    apply.push(s.to_string());
                }
                other => {
                    return Err(MeridiasBeaconError::directive(format!(
                        "{directive_label}(apply) expects [String!]!, got {other:?}"
                    )));
                }
            },
            "messages" => {
                if let ast::Value::List(items) = arg.value.as_ref() {
                    for item in items {
                        if let ast::Value::Object(fields) = item.as_ref() {
                            let mut rule_name = None;
                            let mut message_text = None;
                            for (k, v) in fields {
                                match k.as_str() {
                                    "rule" => rule_name = v.as_str().map(str::to_owned),
                                    "message" => message_text = v.as_str().map(str::to_owned),
                                    _ => {}
                                }
                            }
                            if let (Some(r), Some(m)) = (rule_name, message_text) {
                                messages.insert(r, m);
                            }
                        }
                    }
                }
            }
            "attribute" => {
                if let Some(s) = arg.value.as_str() {
                    attribute = Some(s.to_owned());
                }
            }
            _ => {}
        }
    }

    Ok(RulesDirective {
        apply,
        messages,
        attribute,
    })
}

fn qualify_field_ref(field_ref: &str, scope_prefix: &str) -> String {
    if let Some(root_anchored) = field_ref.strip_prefix('^') {
        return root_anchored.to_owned();
    }
    if scope_prefix.is_empty() || field_ref.is_empty() {
        return field_ref.to_owned();
    }
    if field_ref.starts_with(&format!("{scope_prefix}.")) {
        return field_ref.to_owned();
    }
    format!("{scope_prefix}.{field_ref}")
}

fn join_path(prefix: &str, segment: &str) -> String {
    if prefix.is_empty() {
        segment.to_owned()
    } else if segment.is_empty() {
        prefix.to_owned()
    } else {
        format!("{prefix}.{segment}")
    }
}

fn to_pascal_case(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut capitalize_next = true;
    for ch in input.chars() {
        if ch == '_' || ch == '-' {
            capitalize_next = true;
        } else if capitalize_next {
            out.extend(ch.to_uppercase());
            capitalize_next = false;
        } else {
            out.push(ch);
        }
    }
    out
}

fn is_ast_list_type(ty: &ast::Type) -> bool {
    matches!(ty, ast::Type::List(_) | ast::Type::NonNullList(_))
}

fn find_field_arg_defs<'a>(
    schema: &'a Schema,
    parent_type: &str,
    field_name: &str,
) -> Option<&'a [Node<ast::InputValueDefinition>]> {
    match schema.types.get(parent_type)? {
        ExtendedType::Object(obj) => obj
            .fields
            .get(field_name)
            .map(|f| f.node.arguments.as_slice()),
        ExtendedType::Interface(iface) => iface
            .fields
            .get(field_name)
            .map(|f| f.node.arguments.as_slice()),
        _ => None,
    }
}

fn extract_scoped_object(
    root: &JsonMap<String, JsonValue>,
    scope_prefix: &str,
) -> JsonMap<String, JsonValue> {
    if scope_prefix.is_empty() {
        return root.clone();
    }
    let mut current: Option<&JsonValue> = None;
    for (i, segment) in scope_prefix.split('.').enumerate() {
        let next = if i == 0 {
            root.get(segment)
        } else {
            match current {
                Some(JsonValue::Object(map)) => map.get(segment),
                Some(JsonValue::Array(arr)) => segment.parse::<usize>().ok().and_then(|idx| arr.get(idx)),
                _ => None,
            }
        };
        current = next;
    }
    match current {
        Some(JsonValue::Object(map)) => map.clone(),
        _ => JsonMap::new(),
    }
}
