//! Asynchronous GraphQL argument validation engine supporting Laravel-style rules,
//! custom [`AsyncValidationRule`]s, native `laravel::validation::Rules`, and database
//! `unique` / `exists` rules via `laravel::db`.

use std::collections::{BTreeMap, HashSet};
use std::fmt;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::sync::Arc;

use apollo_compiler::{Node, Schema, ast};
use laravel::validation::ValidationError;
use laravel::validation::regex::Regex;
use serde_json::{Map as JsonMap, Value as JsonValue};

use crate::error::{MeridiasBeaconError, Result};
use crate::execution::ArgumentSet;

use super::error_handler::ValidationErrorHandler;
use super::gatherer::{ArgumentSetValidation, RulesGatherer};
use super::validator::{AsyncValidationRule, ValidatorRegistry};

/// Executes gathered [`ArgumentSetValidation`] plans against GraphQL argument maps.
#[derive(Clone, Default)]
pub struct ValidationEngine {
    validators: ValidatorRegistry,
    async_rules: BTreeMap<String, Arc<dyn AsyncValidationRule>>,
}

impl fmt::Debug for ValidationEngine {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ValidationEngine")
            .field("validators", &self.validators)
            .field("async_rules", &self.async_rules.keys().collect::<Vec<_>>())
            .finish()
    }
}

impl ValidationEngine {
    /// Creates an empty [`ValidationEngine`].
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Creates a [`ValidationEngine`] backed by `validators`.
    #[must_use]
    pub fn with_validators(validators: ValidatorRegistry) -> Self {
        Self {
            validators,
            async_rules: BTreeMap::new(),
        }
    }

    /// Registers a named custom [`AsyncValidationRule`] usable directly in `@rules(apply: ["my_rule"])`.
    pub fn register_async_rule(&mut self, rule: Arc<dyn AsyncValidationRule>) {
        self.async_rules.insert(rule.name().to_owned(), rule);
    }

    /// Returns a reference to the underlying [`ValidatorRegistry`].
    #[must_use]
    pub const fn validators(&self) -> &ValidatorRegistry {
        &self.validators
    }

    /// Gathers and executes all validation rules for a GraphQL field invocation.
    pub async fn validate_field(
        &self,
        parent_type: &str,
        field_name: &str,
        field_directives: &[Node<ast::Directive>],
        args: &ArgumentSet,
        schema: Option<&Schema>,
    ) -> Result<()> {
        let gathered = RulesGatherer::gather(
            parent_type,
            field_name,
            field_directives,
            args,
            schema,
            Some(&self.validators),
        )?;

        if gathered.is_empty() {
            return Ok(());
        }

        let json_args = args.to_json_map();
        let field_label = format!("{parent_type}.{field_name}");
        self.validate_with_label(&gathered, &json_args, Some(&field_label))
            .await
    }

    /// Executes an already-gathered [`ArgumentSetValidation`] against `args`.
    pub async fn validate(
        &self,
        validation: &ArgumentSetValidation,
        args: &JsonMap<String, JsonValue>,
    ) -> Result<()> {
        self.validate_with_label(validation, args, None).await
    }

    /// Executes `validation` against `args` with an optional field label for the summary message.
    pub async fn validate_with_label(
        &self,
        validation: &ArgumentSetValidation,
        args: &JsonMap<String, JsonValue>,
        field_label: Option<&str>,
    ) -> Result<()> {
        let mut errors: BTreeMap<String, Vec<String>> = BTreeMap::new();

        // 1. Evaluate string rules for each dotted field path.
        for (path, rules) in &validation.rules {
            let value_opt = lookup_path(args, path);
            let is_nullable = rules.iter().any(|r| r.eq_ignore_ascii_case("nullable"));
            let is_sometimes = rules.iter().any(|r| r.eq_ignore_ascii_case("sometimes"));
            let bail = rules.iter().any(|r| r.eq_ignore_ascii_case("bail"));

            if is_sometimes && value_opt.is_none() {
                continue;
            }

            let attr_label = attribute_label(path, &validation.attributes);

            for raw_rule in rules {
                let (rule_name, params) = split_rule(raw_rule);
                if matches!(rule_name.as_str(), "nullable" | "sometimes" | "bail") {
                    continue;
                }

                // Non-implicit rules skip missing or null values when nullable (or absent).
                if !is_implicit_rule(&rule_name) {
                    match value_opt {
                        None => continue,
                        Some(JsonValue::Null) if is_nullable => continue,
                        Some(JsonValue::Null) => continue,
                        Some(JsonValue::String(s)) if s.is_empty() && is_nullable => continue,
                        _ => {}
                    }
                }

                // Check custom registered named async rule first.
                if let Some(custom_rule) = self.async_rules.get(&rule_name) {
                    let val = value_opt.unwrap_or(&JsonValue::Null);
                    if let Some(msg) = custom_rule.validate(path, val, args).await? {
                        errors.entry(path.clone()).or_default().push(msg);
                        if bail {
                            break;
                        }
                    }
                    continue;
                }

                let check = evaluate_builtin_rule(
                    &rule_name,
                    params,
                    path,
                    value_opt,
                    args,
                    &attr_label,
                    &validation.messages,
                )
                .await?;

                if let Some(err_msg) = check {
                    errors.entry(path.clone()).or_default().push(err_msg);
                    if bail {
                        break;
                    }
                }
            }
        }

        // 2. Evaluate validator-supplied AsyncValidationRule instances.
        for (path, async_rules) in &validation.async_rules {
            let val = lookup_path(args, path).unwrap_or(&JsonValue::Null);
            for rule in async_rules {
                if let Some(msg) = rule.validate(path, val, args).await? {
                    errors.entry(path.clone()).or_default().push(msg);
                }
            }
        }

        // 3. Evaluate native `laravel::validation::Rules` sets.
        for (scope_prefix, laravel_rules) in &validation.laravel_rules {
            let scoped_map = if scope_prefix.is_empty() {
                args.clone()
            } else {
                match lookup_path(args, scope_prefix) {
                    Some(JsonValue::Object(m)) => m.clone(),
                    _ => JsonMap::new(),
                }
            };
            match laravel_rules.validate(&scoped_map).await {
                Ok(()) => {}
                Err(ValidationError::Invalid(invalid)) => {
                    let converted = ValidationErrorHandler::from_invalid_input(field_label, &invalid);
                    if let MeridiasBeaconError::Validation {
                        errors: laravel_errs,
                        ..
                    } = converted
                    {
                        for (k, msgs) in laravel_errs {
                            let full_k = if scope_prefix.is_empty() {
                                k
                            } else {
                                format!("{scope_prefix}.{k}")
                            };
                            errors.entry(full_k).or_default().extend(msgs);
                        }
                    }
                }
                Err(ValidationError::Failed(err)) => {
                    return Err(MeridiasBeaconError::Execution(format!(
                        "Laravel validation failed unexpectedly: {err}"
                    )));
                }
            }
        }

        if !errors.is_empty() {
            let message = match field_label {
                Some(label) => format!("Validation failed for the field [{label}]."),
                None => "Validation failed.".to_owned(),
            };
            return Err(MeridiasBeaconError::validation(message, errors));
        }

        Ok(())
    }
}

fn split_rule(raw: &str) -> (String, Option<&str>) {
    match raw.split_once(':') {
        Some((name, params)) => (name.trim().to_ascii_lowercase(), Some(params)),
        None => (raw.trim().to_ascii_lowercase(), None),
    }
}

fn is_implicit_rule(rule: &str) -> bool {
    matches!(
        rule,
        "required"
            | "present"
            | "filled"
            | "accepted"
            | "declined"
            | "prohibited"
            | "required_with"
            | "required_with_all"
            | "required_without"
            | "required_without_all"
            | "required_if"
            | "required_unless"
            | "prohibited_if"
            | "prohibited_unless"
    )
}

fn is_empty_value(val: Option<&JsonValue>) -> bool {
    match val {
        None | Some(JsonValue::Null) => true,
        Some(JsonValue::String(s)) => s.trim().is_empty(),
        Some(JsonValue::Array(arr)) => arr.is_empty(),
        Some(JsonValue::Object(map)) => map.is_empty(),
        _ => false,
    }
}

fn lookup_path<'a>(root: &'a JsonMap<String, JsonValue>, path: &str) -> Option<&'a JsonValue> {
    let mut segments = path.split('.');
    let first = segments.next()?;
    let mut current = root.get(first)?;
    for segment in segments {
        current = match current {
            JsonValue::Object(map) => map.get(segment)?,
            JsonValue::Array(arr) => {
                let idx = segment.parse::<usize>().ok()?;
                arr.get(idx)?
            }
            _ => return None,
        };
    }
    Some(current)
}

fn attribute_label(path: &str, overrides: &BTreeMap<String, String>) -> String {
    if let Some(custom) = overrides.get(path) {
        return custom.clone();
    }
    path.replace('_', " ")
}

fn resolve_message(
    path: &str,
    rule_name: &str,
    default_template: &str,
    attr_label: &str,
    custom_messages: &BTreeMap<String, String>,
    replacements: &[(&str, &str)],
) -> String {
    let exact_key = format!("{path}.{rule_name}");
    let template = custom_messages
        .get(&exact_key)
        .or_else(|| custom_messages.get(rule_name))
        .map(String::as_str)
        .unwrap_or(default_template);

    let mut msg = template.replace(":attribute", attr_label);
    for (placeholder, value) in replacements {
        msg = msg.replace(placeholder, value);
    }
    msg
}

async fn evaluate_builtin_rule(
    rule_name: &str,
    params: Option<&str>,
    path: &str,
    value_opt: Option<&JsonValue>,
    all_args: &JsonMap<String, JsonValue>,
    attr_label: &str,
    custom_messages: &BTreeMap<String, String>,
) -> Result<Option<String>> {
    let fail = |default_tpl: &str, repls: &[(&str, &str)]| -> Result<Option<String>> {
        Ok(Some(resolve_message(
            path,
            rule_name,
            default_tpl,
            attr_label,
            custom_messages,
            repls,
        )))
    };

    match rule_name {
        "required" => {
            if is_empty_value(value_opt) {
                return fail("The :attribute field is required.", &[]);
            }
        }
        "present" => {
            if value_opt.is_none() {
                return fail("The :attribute field must be present.", &[]);
            }
        }
        "filled" => {
            if value_opt.is_some() && is_empty_value(value_opt) {
                return fail("The :attribute field must have a value.", &[]);
            }
        }
        "prohibited" => {
            if !is_empty_value(value_opt) {
                return fail("The :attribute field is prohibited.", &[]);
            }
        }
        "accepted" => {
            let ok = matches!(value_opt, Some(JsonValue::Bool(true)))
                || matches!(value_opt, Some(JsonValue::Number(n)) if n.as_i64() == Some(1))
                || matches!(
                    value_opt.and_then(JsonValue::as_str),
                    Some("yes" | "on" | "1" | "true")
                );
            if !ok {
                return fail("The :attribute field must be accepted.", &[]);
            }
        }
        "declined" => {
            let ok = matches!(value_opt, Some(JsonValue::Bool(false)))
                || matches!(value_opt, Some(JsonValue::Number(n)) if n.as_i64() == Some(0))
                || matches!(
                    value_opt.and_then(JsonValue::as_str),
                    Some("no" | "off" | "0" | "false")
                );
            if !ok {
                return fail("The :attribute field must be declined.", &[]);
            }
        }
        "required_with" => {
            let fields: Vec<&str> = params
                .unwrap_or("")
                .split(',')
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .collect();
            let any_present = fields.iter().any(|f| !is_empty_value(lookup_path(all_args, f)));
            if any_present && is_empty_value(value_opt) {
                let joined = fields.join(" / ");
                return fail(
                    "The :attribute field is required when :values is present.",
                    &[(":values", &joined)],
                );
            }
        }
        "required_with_all" => {
            let fields: Vec<&str> = params
                .unwrap_or("")
                .split(',')
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .collect();
            let all_present =
                !fields.is_empty() && fields.iter().all(|f| !is_empty_value(lookup_path(all_args, f)));
            if all_present && is_empty_value(value_opt) {
                let joined = fields.join(" / ");
                return fail(
                    "The :attribute field is required when :values are present.",
                    &[(":values", &joined)],
                );
            }
        }
        "required_without" => {
            let fields: Vec<&str> = params
                .unwrap_or("")
                .split(',')
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .collect();
            let any_missing = fields.iter().any(|f| is_empty_value(lookup_path(all_args, f)));
            if any_missing && is_empty_value(value_opt) {
                let joined = fields.join(" / ");
                return fail(
                    "The :attribute field is required when :values is not present.",
                    &[(":values", &joined)],
                );
            }
        }
        "required_without_all" => {
            let fields: Vec<&str> = params
                .unwrap_or("")
                .split(',')
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .collect();
            let none_present =
                !fields.is_empty() && fields.iter().all(|f| is_empty_value(lookup_path(all_args, f)));
            if none_present && is_empty_value(value_opt) {
                let joined = fields.join(" / ");
                return fail(
                    "The :attribute field is required when none of :values are present.",
                    &[(":values", &joined)],
                );
            }
        }
        "required_if" => {
            let mut parts = params.unwrap_or("").split(',').map(str::trim);
            if let Some(other_field) = parts.next() {
                let expected: Vec<&str> = parts.collect();
                let other_str = lookup_path(all_args, other_field).and_then(json_to_comparable_string);
                if let Some(actual) = other_str
                    && expected.iter().any(|e| *e == actual)
                    && is_empty_value(value_opt)
                {
                    let vals = expected.join(", ");
                    return fail(
                        "The :attribute field is required when :other is :value.",
                        &[(":other", other_field), (":value", &vals)],
                    );
                }
            }
        }
        "required_unless" => {
            let mut parts = params.unwrap_or("").split(',').map(str::trim);
            if let Some(other_field) = parts.next() {
                let expected: Vec<&str> = parts.collect();
                let other_str = lookup_path(all_args, other_field).and_then(json_to_comparable_string);
                let matches_expected = other_str
                    .as_deref()
                    .is_some_and(|actual| expected.contains(&actual));
                if !matches_expected && is_empty_value(value_opt) {
                    let vals = expected.join(", ");
                    return fail(
                        "The :attribute field is required unless :other is in :values.",
                        &[(":other", other_field), (":values", &vals)],
                    );
                }
            }
        }
        "string" => {
            if !matches!(value_opt, Some(JsonValue::String(_))) {
                return fail("The :attribute field must be a string.", &[]);
            }
        }
        "integer" | "int" => {
            let ok = match value_opt {
                Some(JsonValue::Number(n)) => n.is_i64() || n.is_u64(),
                Some(JsonValue::String(s)) => s.parse::<i64>().is_ok(),
                _ => false,
            };
            if !ok {
                return fail("The :attribute field must be an integer.", &[]);
            }
        }
        "numeric" => {
            if json_as_f64(value_opt).is_none() {
                return fail("The :attribute field must be a number.", &[]);
            }
        }
        "boolean" | "bool" => {
            let ok = match value_opt {
                Some(JsonValue::Bool(_)) => true,
                Some(JsonValue::Number(n)) => matches!(n.as_i64(), Some(0 | 1)),
                Some(JsonValue::String(s)) => matches!(s.as_str(), "0" | "1" | "true" | "false"),
                _ => false,
            };
            if !ok {
                return fail("The :attribute field must be true or false.", &[]);
            }
        }
        "array" | "list" => {
            if !matches!(value_opt, Some(JsonValue::Array(_))) {
                return fail("The :attribute field must be an array.", &[]);
            }
        }
        "json" => {
            let ok = match value_opt {
                Some(JsonValue::String(s)) => serde_json::from_str::<JsonValue>(s).is_ok(),
                _ => false,
            };
            if !ok {
                return fail("The :attribute field must be a valid JSON string.", &[]);
            }
        }
        "email" => {
            let ok = value_opt
                .and_then(JsonValue::as_str)
                .is_some_and(is_valid_email);
            if !ok {
                return fail("The :attribute field must be a valid email address.", &[]);
            }
        }
        "url" => {
            let ok = value_opt
                .and_then(JsonValue::as_str)
                .is_some_and(|s| s.starts_with("http://") || s.starts_with("https://"));
            if !ok {
                return fail("The :attribute field must be a valid URL.", &[]);
            }
        }
        "alpha" => {
            let ok = value_opt
                .and_then(JsonValue::as_str)
                .is_some_and(|s| !s.is_empty() && s.chars().all(char::is_alphabetic));
            if !ok {
                return fail("The :attribute field must only contain letters.", &[]);
            }
        }
        "alpha_num" => {
            let ok = value_opt
                .and_then(JsonValue::as_str)
                .is_some_and(|s| !s.is_empty() && s.chars().all(char::is_alphanumeric));
            if !ok {
                return fail(
                    "The :attribute field must only contain letters and numbers.",
                    &[],
                );
            }
        }
        "alpha_dash" => {
            let ok = value_opt.and_then(JsonValue::as_str).is_some_and(|s| {
                !s.is_empty()
                    && s.chars()
                        .all(|c| c.is_alphanumeric() || c == '-' || c == '_')
            });
            if !ok {
                return fail(
                    "The :attribute field must only contain letters, numbers, dashes, and underscores.",
                    &[],
                );
            }
        }
        "ascii" => {
            let ok = value_opt
                .and_then(JsonValue::as_str)
                .is_some_and(str::is_ascii);
            if !ok {
                return fail(
                    "The :attribute field must only contain single-byte alphanumeric characters and symbols.",
                    &[],
                );
            }
        }
        "lowercase" => {
            let ok = value_opt
                .and_then(JsonValue::as_str)
                .is_some_and(|s| s == s.to_lowercase());
            if !ok {
                return fail("The :attribute field must be lowercase.", &[]);
            }
        }
        "uppercase" => {
            let ok = value_opt
                .and_then(JsonValue::as_str)
                .is_some_and(|s| s == s.to_uppercase());
            if !ok {
                return fail("The :attribute field must be uppercase.", &[]);
            }
        }
        "uuid" => {
            let ok = value_opt
                .and_then(JsonValue::as_str)
                .is_some_and(is_valid_uuid);
            if !ok {
                return fail("The :attribute field must be a valid UUID.", &[]);
            }
        }
        "ip" => {
            let ok = value_opt
                .and_then(JsonValue::as_str)
                .is_some_and(|s| s.parse::<IpAddr>().is_ok());
            if !ok {
                return fail("The :attribute field must be a valid IP address.", &[]);
            }
        }
        "ipv4" => {
            let ok = value_opt
                .and_then(JsonValue::as_str)
                .is_some_and(|s| s.parse::<Ipv4Addr>().is_ok());
            if !ok {
                return fail("The :attribute field must be a valid IPv4 address.", &[]);
            }
        }
        "ipv6" => {
            let ok = value_opt
                .and_then(JsonValue::as_str)
                .is_some_and(|s| s.parse::<Ipv6Addr>().is_ok());
            if !ok {
                return fail("The :attribute field must be a valid IPv6 address.", &[]);
            }
        }
        "starts_with" => {
            let prefixes: Vec<&str> = params
                .unwrap_or("")
                .split(',')
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .collect();
            let ok = value_opt
                .and_then(JsonValue::as_str)
                .is_some_and(|s| prefixes.iter().any(|p| s.starts_with(p)));
            if !ok {
                let joined = prefixes.join(", ");
                return fail(
                    "The :attribute field must start with one of the following: :values.",
                    &[(":values", &joined)],
                );
            }
        }
        "doesnt_start_with" => {
            let prefixes: Vec<&str> = params
                .unwrap_or("")
                .split(',')
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .collect();
            let bad = value_opt
                .and_then(JsonValue::as_str)
                .is_some_and(|s| prefixes.iter().any(|p| s.starts_with(p)));
            if bad {
                let joined = prefixes.join(", ");
                return fail(
                    "The :attribute field must not start with one of the following: :values.",
                    &[(":values", &joined)],
                );
            }
        }
        "ends_with" => {
            let suffixes: Vec<&str> = params
                .unwrap_or("")
                .split(',')
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .collect();
            let ok = value_opt
                .and_then(JsonValue::as_str)
                .is_some_and(|s| suffixes.iter().any(|p| s.ends_with(p)));
            if !ok {
                let joined = suffixes.join(", ");
                return fail(
                    "The :attribute field must end with one of the following: :values.",
                    &[(":values", &joined)],
                );
            }
        }
        "doesnt_end_with" => {
            let suffixes: Vec<&str> = params
                .unwrap_or("")
                .split(',')
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .collect();
            let bad = value_opt
                .and_then(JsonValue::as_str)
                .is_some_and(|s| suffixes.iter().any(|p| s.ends_with(p)));
            if bad {
                let joined = suffixes.join(", ");
                return fail(
                    "The :attribute field must not end with one of the following: :values.",
                    &[(":values", &joined)],
                );
            }
        }
        "min" => {
            let raw_min = params.unwrap_or("0").trim();
            let min_val = raw_min.parse::<f64>().map_err(|_| {
                MeridiasBeaconError::directive(format!("Invalid min rule parameter `{raw_min}`"))
            })?;
            if let Some(size) = measure_value_size(value_opt)
                && size < min_val
            {
                return fail(
                    "The :attribute field must be at least :min.",
                    &[(":min", raw_min)],
                );
            }
        }
        "max" => {
            let raw_max = params.unwrap_or("0").trim();
            let max_val = raw_max.parse::<f64>().map_err(|_| {
                MeridiasBeaconError::directive(format!("Invalid max rule parameter `{raw_max}`"))
            })?;
            if let Some(size) = measure_value_size(value_opt)
                && size > max_val
            {
                return fail(
                    "The :attribute field must not be greater than :max.",
                    &[(":max", raw_max)],
                );
            }
        }
        "between" => {
            let parts: Vec<&str> = params.unwrap_or("").split(',').map(str::trim).collect();
            if parts.len() == 2 {
                let min_v = parts[0].parse::<f64>().map_err(|_| {
                    MeridiasBeaconError::directive(format!("Invalid between min `{}`", parts[0]))
                })?;
                let max_v = parts[1].parse::<f64>().map_err(|_| {
                    MeridiasBeaconError::directive(format!("Invalid between max `{}`", parts[1]))
                })?;
                if let Some(size) = measure_value_size(value_opt)
                    && (size < min_v || size > max_v)
                {
                    return fail(
                        "The :attribute field must be between :min and :max.",
                        &[(":min", parts[0]), (":max", parts[1])],
                    );
                }
            }
        }
        "size" => {
            let raw_size = params.unwrap_or("0").trim();
            let expected = raw_size.parse::<f64>().map_err(|_| {
                MeridiasBeaconError::directive(format!("Invalid size rule parameter `{raw_size}`"))
            })?;
            if let Some(actual) = measure_value_size(value_opt)
                && (actual - expected).abs() > f64::EPSILON
            {
                return fail(
                    "The :attribute field must be :size.",
                    &[(":size", raw_size)],
                );
            }
        }
        "digits" => {
            let raw_n = params.unwrap_or("0").trim();
            let n = raw_n.parse::<usize>().map_err(|_| {
                MeridiasBeaconError::directive(format!("Invalid digits rule parameter `{raw_n}`"))
            })?;
            let ok = value_opt
                .and_then(json_to_comparable_string)
                .is_some_and(|s| s.len() == n && s.chars().all(|c| c.is_ascii_digit()));
            if !ok {
                return fail(
                    "The :attribute field must be :digits digits.",
                    &[(":digits", raw_n)],
                );
            }
        }
        "in" => {
            let allowed: Vec<&str> = params
                .unwrap_or("")
                .split(',')
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .collect();
            let ok = value_opt
                .and_then(json_to_comparable_string)
                .is_some_and(|s| allowed.contains(&s.as_str()));
            if !ok {
                return fail("The selected :attribute is invalid.", &[]);
            }
        }
        "not_in" => {
            let disallowed: Vec<&str> = params
                .unwrap_or("")
                .split(',')
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .collect();
            let bad = value_opt
                .and_then(json_to_comparable_string)
                .is_some_and(|s| disallowed.contains(&s.as_str()));
            if bad {
                return fail("The selected :attribute is invalid.", &[]);
            }
        }
        "regex" => {
            let pattern = strip_php_regex_delimiters(params.unwrap_or(""));
            let re = Regex::new(pattern).map_err(|err| {
                MeridiasBeaconError::directive(format!("Invalid regex pattern `{pattern}`: {err}"))
            })?;
            let ok = value_opt
                .and_then(JsonValue::as_str)
                .is_some_and(|s| re.is_match(s));
            if !ok {
                return fail("The :attribute field format is invalid.", &[]);
            }
        }
        "not_regex" => {
            let pattern = strip_php_regex_delimiters(params.unwrap_or(""));
            let re = Regex::new(pattern).map_err(|err| {
                MeridiasBeaconError::directive(format!("Invalid not_regex pattern `{pattern}`: {err}"))
            })?;
            let bad = value_opt
                .and_then(JsonValue::as_str)
                .is_some_and(|s| re.is_match(s));
            if bad {
                return fail("The :attribute field format is invalid.", &[]);
            }
        }
        "distinct" => {
            if let Some(JsonValue::Array(items)) = value_opt {
                let mut seen = HashSet::new();
                for item in items {
                    let key = item.to_string();
                    if !seen.insert(key) {
                        return fail("The :attribute field has a duplicate value.", &[]);
                    }
                }
            }
        }
        "confirmed" => {
            let confirm_path = format!("{path}_confirmation");
            let other = lookup_path(all_args, &confirm_path);
            if value_opt != other {
                return fail("The :attribute field confirmation does not match.", &[]);
            }
        }
        "same" => {
            let other_path = params.unwrap_or("").trim();
            let other = lookup_path(all_args, other_path);
            if value_opt != other {
                return fail(
                    "The :attribute field must match :other.",
                    &[(":other", other_path)],
                );
            }
        }
        "different" => {
            let other_path = params.unwrap_or("").trim();
            let other = lookup_path(all_args, other_path);
            if value_opt == other {
                return fail(
                    "The :attribute field and :other must be different.",
                    &[(":other", other_path)],
                );
            }
        }
        "gt" | "gte" | "lt" | "lte" => {
            let other_path = params.unwrap_or("").trim();
            let lhs = measure_value_size(value_opt);
            let rhs = measure_value_size(lookup_path(all_args, other_path));
            let ok = match (lhs, rhs) {
                (Some(a), Some(b)) => match rule_name {
                    "gt" => a > b,
                    "gte" => a >= b,
                    "lt" => a < b,
                    "lte" => a <= b,
                    _ => true,
                },
                _ => false,
            };
            if !ok {
                let tpl = match rule_name {
                    "gt" => "The :attribute field must be greater than :other.",
                    "gte" => "The :attribute field must be greater than or equal to :other.",
                    "lt" => "The :attribute field must be less than :other.",
                    _ => "The :attribute field must be less than or equal to :other.",
                };
                return fail(tpl, &[(":other", other_path)]);
            }
        }
        "unique" => {
            let is_taken = check_db_rule(true, params, path, value_opt).await?;
            if is_taken {
                return fail("The :attribute has already been taken.", &[]);
            }
        }
        "exists" => {
            let found = check_db_rule(false, params, path, value_opt).await?;
            if !found {
                return fail("The selected :attribute is invalid.", &[]);
            }
        }
        other => {
            return Err(MeridiasBeaconError::directive(format!(
                "Unknown validation rule `{other}` on `{path}`."
            )));
        }
    }

    Ok(None)
}

#[cfg(feature = "database")]
async fn check_db_rule(
    is_unique: bool,
    params: Option<&str>,
    path: &str,
    value_opt: Option<&JsonValue>,
) -> Result<bool> {
    use laravel::context::Context;
    use laravel::db::{Value as DbValue, col, table};

    let Some(value) = value_opt else {
        return Ok(!is_unique);
    };
    if value.is_null() {
        return Ok(!is_unique);
    }

    let parts: Vec<&str> = params
        .unwrap_or("")
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect();
    let Some(table_name) = parts.first().copied() else {
        return Err(MeridiasBeaconError::directive(
            "Database validation rule requires a table name (e.g. `unique:users,email`).",
        ));
    };
    let default_col = path.rsplit('.').next().unwrap_or(path);
    let column_name = parts
        .get(1)
        .copied()
        .filter(|c| *c != "NULL")
        .unwrap_or(default_col);
    let except_val = parts
        .get(2)
        .copied()
        .filter(|v| !v.eq_ignore_ascii_case("NULL"));
    let id_col = parts.get(3).copied().unwrap_or("id");

    for ident in [table_name, column_name, id_col] {
        if !is_safe_sql_identifier(ident) {
            return Err(MeridiasBeaconError::directive(format!(
                "Invalid SQL identifier `{ident}` in database validation rule."
            )));
        }
    }

    if Context::current().is_none() {
        return Err(MeridiasBeaconError::Execution(
            "Database validation rules (`unique`/`exists`) require an active Laravel application context."
                .to_owned(),
        ));
    }

    let db_val: DbValue<'static> = json_to_db_value(value);
    let mut query = table(table_name).filter(col(column_name).eq(db_val));

    if is_unique && let Some(except) = except_val {
        let except_db = if let Ok(n) = except.parse::<i64>() {
            DbValue::BigInteger(Some(n))
        } else {
            DbValue::Text(Some(except.to_owned().into()))
        };
        query = query.filter(col(id_col).ne(except_db));
    }

    query.exists().await.map_err(|err| {
        MeridiasBeaconError::Execution(format!(
            "Database validation query failed on `{table_name}.{column_name}`: {err}"
        ))
    })
}

#[cfg(not(feature = "database"))]
async fn check_db_rule(
    _is_unique: bool,
    _params: Option<&str>,
    _path: &str,
    _value_opt: Option<&JsonValue>,
) -> Result<bool> {
    Err(MeridiasBeaconError::Execution(
        "Database validation rules (`unique`/`exists`) require the `database` crate feature."
            .to_owned(),
    ))
}

#[cfg(feature = "database")]
fn is_safe_sql_identifier(ident: &str) -> bool {
    !ident.is_empty()
        && ident.split('.').all(|seg| {
            let mut chars = seg.chars();
            let Some(first) = chars.next() else {
                return false;
            };
            (first.is_ascii_alphabetic() || first == '_')
                && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
        })
}

#[cfg(feature = "database")]
fn json_to_db_value(value: &JsonValue) -> laravel::db::Value<'static> {
    use laravel::db::Value as DbValue;
    match value {
        JsonValue::Null => DbValue::Text(None),
        JsonValue::Bool(b) => DbValue::Boolean(Some(*b)),
        JsonValue::Number(n) => {
            if let Some(i) = n.as_i64() {
                DbValue::BigInteger(Some(i))
            } else if let Some(u) = n.as_u64() {
                DbValue::UnsignedInteger(Some(u))
            } else if let Some(f) = n.as_f64() {
                DbValue::Double(Some(f))
            } else {
                DbValue::Text(Some(n.to_string().into()))
            }
        }
        JsonValue::String(s) => DbValue::Text(Some(s.clone().into())),
        other => DbValue::Text(Some(other.to_string().into())),
    }
}

fn measure_value_size(val: Option<&JsonValue>) -> Option<f64> {
    match val? {
        JsonValue::Number(n) => n.as_f64(),
        JsonValue::String(s) => Some(s.chars().count() as f64),
        JsonValue::Array(arr) => Some(arr.len() as f64),
        JsonValue::Object(map) => Some(map.len() as f64),
        _ => None,
    }
}

fn json_as_f64(val: Option<&JsonValue>) -> Option<f64> {
    match val? {
        JsonValue::Number(n) => n.as_f64(),
        JsonValue::String(s) => s.trim().parse::<f64>().ok(),
        _ => None,
    }
}

fn json_to_comparable_string(val: &JsonValue) -> Option<String> {
    match val {
        JsonValue::String(s) => Some(s.clone()),
        JsonValue::Number(n) => Some(n.to_string()),
        JsonValue::Bool(b) => Some(b.to_string()),
        _ => None,
    }
}

fn is_valid_email(s: &str) -> bool {
    let Some((local, domain)) = s.split_once('@') else {
        return false;
    };
    if local.is_empty()
        || domain.is_empty()
        || domain.contains('@')
        || s.chars().any(char::is_whitespace)
    {
        return false;
    }
    let Some((host, tld)) = domain.rsplit_once('.') else {
        return false;
    };
    !host.is_empty() && tld.len() >= 2 && !domain.starts_with('.') && !domain.ends_with('.')
}

fn is_valid_uuid(s: &str) -> bool {
    if s.len() != 36 {
        return false;
    }
    for (idx, b) in s.bytes().enumerate() {
        if matches!(idx, 8 | 13 | 18 | 23) {
            if b != b'-' {
                return false;
            }
        } else if !b.is_ascii_hexdigit() {
            return false;
        }
    }
    true
}

fn strip_php_regex_delimiters(raw: &str) -> &str {
    let trimmed = raw.trim();
    if trimmed.len() >= 2
        && trimmed.starts_with('/')
        && let Some(last_slash) = trimmed[1..].rfind('/')
    {
        return &trimmed[1..=last_slash];
    }
    trimmed
}
