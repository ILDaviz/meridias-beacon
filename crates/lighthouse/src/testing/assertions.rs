//! GraphQL response assertions (`GraphQLTestResponseExt`) on `laravel::testing::TestResponse`.

use laravel::testing::TestResponse;
use serde::Serialize;
use serde_json::Value as JsonValue;

/// Extension trait adding GraphQL-specific assertions to [`laravel::testing::TestResponse`].
pub trait GraphQLTestResponseExt {
    /// Returns the parsed `"data"` field from the GraphQL response (or `Value::Null` if absent).
    fn graphql_data(&self) -> JsonValue;

    /// Returns the parsed `"errors"` array from the GraphQL response (empty if absent).
    fn graphql_errors(&self) -> Vec<JsonValue>;

    /// Asserts HTTP 200 OK, `"data"` present, and no GraphQL errors.
    #[track_caller]
    fn assert_graphql_ok(&self) -> &Self;

    /// Asserts that `"data"` equals `expected` (and no errors occurred).
    #[track_caller]
    fn assert_graphql_data(&self, expected: impl Serialize) -> &Self;

    /// Asserts that the value at dot-notation `path` inside `"data"` equals `expected`.
    ///
    /// Supports object keys and numeric array indices (e.g. `"posts.0.title"`).
    #[track_caller]
    fn assert_graphql_data_path(&self, path: &str, expected: impl Serialize) -> &Self;

    /// Asserts that the response contains at least one GraphQL error whose `message`
    /// contains `message_fragment`.
    #[track_caller]
    fn assert_graphql_error(&self, message_fragment: &str) -> &Self;

    /// Asserts that the response contains at least one GraphQL error with
    /// `extensions.category == category`.
    #[track_caller]
    fn assert_graphql_error_category(&self, category: &str) -> &Self;

    /// Asserts that the response contains exactly `count` GraphQL errors.
    #[track_caller]
    fn assert_graphql_error_count(&self, count: usize) -> &Self;

    /// Asserts that the response contains a validation error (`extensions.category == "validation"`)
    /// referencing `field` in `extensions.validation` (or in the error message when `validation` map is absent).
    #[track_caller]
    fn assert_graphql_validation_error(&self, field: &str) -> &Self;

    /// Asserts that a batched GraphQL response is a JSON array of length `count`.
    #[track_caller]
    fn assert_graphql_batch_count(&self, count: usize) -> &Self;
}

impl GraphQLTestResponseExt for TestResponse {
    fn graphql_data(&self) -> JsonValue {
        self.json()
            .get("data")
            .cloned()
            .unwrap_or(JsonValue::Null)
    }

    fn graphql_errors(&self) -> Vec<JsonValue> {
        self.json()
            .get("errors")
            .and_then(JsonValue::as_array)
            .cloned()
            .unwrap_or_default()
    }

    #[track_caller]
    fn assert_graphql_ok(&self) -> &Self {
        self.assert_ok();
        let body = self.json();
        let errors = body
            .get("errors")
            .and_then(JsonValue::as_array)
            .cloned()
            .unwrap_or_default();
        assert!(
            errors.is_empty(),
            "expected GraphQL response without errors, got errors:\n{}",
            pretty_json(&JsonValue::Array(errors))
        );
        assert!(
            body.get("data").is_some(),
            "expected GraphQL response to include `data`, got:\n{}",
            pretty_json(&body)
        );
        self
    }

    #[track_caller]
    fn assert_graphql_data(&self, expected: impl Serialize) -> &Self {
        self.assert_graphql_ok();
        let expected_val =
            serde_json::to_value(expected).expect("expected GraphQL data should serialize");
        let actual = self.graphql_data();
        assert_eq!(
            actual,
            expected_val,
            "GraphQL `data` mismatch.\nExpected:\n{}\nActual:\n{}",
            pretty_json(&expected_val),
            pretty_json(&actual)
        );
        self
    }

    #[track_caller]
    fn assert_graphql_data_path(&self, path: &str, expected: impl Serialize) -> &Self {
        let body = self.json();
        let data = body.get("data").unwrap_or_else(|| {
            panic!(
                "expected GraphQL `data` field for path `{path}`, got:\n{}",
                pretty_json(&body)
            )
        });
        let expected_val =
            serde_json::to_value(expected).expect("expected GraphQL path value should serialize");
        let actual = descend_path(data, path).unwrap_or_else(|| {
            panic!(
                "GraphQL `data` path `{path}` was missing in:\n{}",
                pretty_json(data)
            )
        });
        assert_eq!(
            actual,
            &expected_val,
            "GraphQL `data.{path}` mismatch.\nExpected:\n{}\nActual:\n{}",
            pretty_json(&expected_val),
            pretty_json(actual)
        );
        self
    }

    #[track_caller]
    fn assert_graphql_error(&self, message_fragment: &str) -> &Self {
        let errors = self.graphql_errors();
        assert!(
            !errors.is_empty(),
            "expected GraphQL error containing `{message_fragment}`, but response had no errors:\n{}",
            pretty_json(&self.json())
        );
        let matched = errors.iter().any(|err| {
            err.get("message")
                .and_then(JsonValue::as_str)
                .is_some_and(|msg| msg.contains(message_fragment))
        });
        assert!(
            matched,
            "expected a GraphQL error containing `{message_fragment}`, got:\n{}",
            pretty_json(&JsonValue::Array(errors))
        );
        self
    }

    #[track_caller]
    fn assert_graphql_error_category(&self, category: &str) -> &Self {
        let errors = self.graphql_errors();
        assert!(
            !errors.is_empty(),
            "expected GraphQL error with category `{category}`, but response had no errors:\n{}",
            pretty_json(&self.json())
        );
        let matched = errors.iter().any(|err| {
            err.get("extensions")
                .and_then(|ext| ext.get("category"))
                .and_then(JsonValue::as_str)
                == Some(category)
        });
        assert!(
            matched,
            "expected a GraphQL error with extensions.category == `{category}`, got:\n{}",
            pretty_json(&JsonValue::Array(errors))
        );
        self
    }

    #[track_caller]
    fn assert_graphql_error_count(&self, count: usize) -> &Self {
        let errors = self.graphql_errors();
        assert_eq!(
            errors.len(),
            count,
            "expected {count} GraphQL error(s), got {}:\n{}",
            errors.len(),
            pretty_json(&JsonValue::Array(errors))
        );
        self
    }

    #[track_caller]
    fn assert_graphql_validation_error(&self, field: &str) -> &Self {
        let errors = self.graphql_errors();
        assert!(
            !errors.is_empty(),
            "expected GraphQL validation error for `{field}`, but response had no errors:\n{}",
            pretty_json(&self.json())
        );
        let matched = errors.iter().any(|err| {
            let ext = err.get("extensions");
            let is_validation =
                ext.and_then(|e| e.get("category")).and_then(JsonValue::as_str)
                    == Some("validation");
            if !is_validation {
                return false;
            }
            if field.is_empty() {
                return true;
            }
            if let Some(validation_map) = ext.and_then(|e| e.get("validation")) {
                return validation_map.get(field).is_some();
            }
            err.get("message")
                .and_then(JsonValue::as_str)
                .is_some_and(|msg| msg.contains(field))
        });
        assert!(
            matched,
            "expected GraphQL validation error for field `{field}`, got:\n{}",
            pretty_json(&JsonValue::Array(errors))
        );
        self
    }

    #[track_caller]
    fn assert_graphql_batch_count(&self, count: usize) -> &Self {
        self.assert_ok();
        let body = self.json();
        let items = body.as_array().unwrap_or_else(|| {
            panic!(
                "expected batched GraphQL JSON array response, got:\n{}",
                pretty_json(&body)
            )
        });
        assert_eq!(
            items.len(),
            count,
            "expected {count} batched GraphQL response(s), got {}:\n{}",
            items.len(),
            pretty_json(&body)
        );
        self
    }
}

fn descend_path<'a>(value: &'a JsonValue, path: &str) -> Option<&'a JsonValue> {
    if path.is_empty() {
        return Some(value);
    }
    path.split('.').try_fold(value, |curr, segment| match curr {
        JsonValue::Object(map) => map.get(segment),
        JsonValue::Array(items) => segment.parse::<usize>().ok().and_then(|idx| items.get(idx)),
        _ => None,
    })
}

fn pretty_json(value: &JsonValue) -> String {
    serde_json::to_string_pretty(value).unwrap_or_else(|_| value.to_string())
}
