//! GraphQL test request helpers (`MakesGraphQLRequests`) for `laravel::Application`.

use std::fmt::Write as _;

use laravel::Application;
use laravel::http::client::Attachment;
use laravel::testing::{MakesHttpRequests, TestRequest};
use serde::Serialize;
use serde_json::{Value as JsonValue, json};

use crate::config::MeridiasBeaconConfig;

/// Extension trait on [`laravel::Application`] for sending GraphQL HTTP requests in tests.
///
/// Mirrors `Nuwave\Lighthouse\Testing\MakesGraphQLRequests`.
pub trait MakesGraphQLRequests {
    /// Sends a `POST` JSON GraphQL request with `{ "query": query }`.
    #[track_caller]
    fn graphql(&self, query: impl AsRef<str>) -> TestRequest;

    /// Sends a `POST` JSON GraphQL request with `{ "query": query, "variables": variables }`.
    #[track_caller]
    fn graphql_with_variables(
        &self,
        query: impl AsRef<str>,
        variables: impl Serialize,
    ) -> TestRequest;

    /// Sends a `POST` JSON GraphQL request with an arbitrary serializable payload
    /// (e.g. `{ "query": ..., "operationName": ..., "variables": ... }`).
    #[track_caller]
    fn graphql_request(&self, payload: impl Serialize) -> TestRequest;

    /// Sends a `POST` JSON batched GraphQL request (`[{ "query": ... }, ...]`).
    #[track_caller]
    fn graphql_batch(&self, operations: impl Serialize) -> TestRequest;

    /// Sends an HTTP `GET` GraphQL request (`?query=...`).
    #[track_caller]
    fn graphql_get(&self, query: impl AsRef<str>) -> TestRequest;

    /// Sends an HTTP `GET` GraphQL request with optional `operationName` and `variables`.
    #[track_caller]
    fn graphql_get_with(
        &self,
        query: impl AsRef<str>,
        operation_name: Option<&str>,
        variables: Option<&JsonValue>,
    ) -> TestRequest;

    /// Sends a `POST multipart/form-data` request following the GraphQL Multipart Request spec.
    #[track_caller]
    fn multipart_graphql<I, K, A>(
        &self,
        operations: impl Serialize,
        map: impl Serialize,
        files: I,
    ) -> TestRequest
    where
        I: IntoIterator<Item = (K, A)>,
        K: AsRef<str>,
        A: Into<Attachment>;
}

impl MakesGraphQLRequests for Application {
    #[track_caller]
    fn graphql(&self, query: impl AsRef<str>) -> TestRequest {
        let endpoint = graphql_endpoint_uri(self);
        self.post(endpoint).json(json!({
            "query": query.as_ref(),
        }))
    }

    #[track_caller]
    fn graphql_with_variables(
        &self,
        query: impl AsRef<str>,
        variables: impl Serialize,
    ) -> TestRequest {
        let endpoint = graphql_endpoint_uri(self);
        self.post(endpoint).json(json!({
            "query": query.as_ref(),
            "variables": variables,
        }))
    }

    #[track_caller]
    fn graphql_request(&self, payload: impl Serialize) -> TestRequest {
        let endpoint = graphql_endpoint_uri(self);
        self.post(endpoint).json(payload)
    }

    #[track_caller]
    fn graphql_batch(&self, operations: impl Serialize) -> TestRequest {
        let endpoint = graphql_endpoint_uri(self);
        self.post(endpoint).json(operations)
    }

    #[track_caller]
    fn graphql_get(&self, query: impl AsRef<str>) -> TestRequest {
        self.graphql_get_with(query, None, None)
    }

    #[track_caller]
    fn graphql_get_with(
        &self,
        query: impl AsRef<str>,
        operation_name: Option<&str>,
        variables: Option<&JsonValue>,
    ) -> TestRequest {
        let endpoint = graphql_endpoint_uri(self);
        let mut qs = format!("query={}", percent_encode(query.as_ref()));
        if let Some(op_name) = operation_name {
            let _ = write!(qs, "&operationName={}", percent_encode(op_name));
        }
        if let Some(vars) = variables {
            let vars_str = serde_json::to_string(vars).expect("GraphQL variables should serialize");
            let _ = write!(qs, "&variables={}", percent_encode(&vars_str));
        }
        let uri = format!("{endpoint}?{qs}");
        self.get(uri).header("accept", "application/json")
    }

    #[track_caller]
    fn multipart_graphql<I, K, A>(
        &self,
        operations: impl Serialize,
        map: impl Serialize,
        files: I,
    ) -> TestRequest
    where
        I: IntoIterator<Item = (K, A)>,
        K: AsRef<str>,
        A: Into<Attachment>,
    {
        let endpoint = graphql_endpoint_uri(self);
        let ops_json = serde_json::to_string(&operations)
            .expect("multipart GraphQL operations should serialize");
        let map_json =
            serde_json::to_string(&map).expect("multipart GraphQL map should serialize");

        let collected_files: Vec<(String, Attachment)> = files
            .into_iter()
            .map(|(k, a)| (k.as_ref().to_owned(), a.into()))
            .collect();

        if collected_files.is_empty() {
            const BOUNDARY: &str = "lighthouse-graphql-multipart-boundary";
            let body = format!(
                "--{BOUNDARY}\r\n\
                 Content-Disposition: form-data; name=\"operations\"\r\n\r\n\
                 {ops_json}\r\n\
                 --{BOUNDARY}\r\n\
                 Content-Disposition: form-data; name=\"map\"\r\n\r\n\
                 {map_json}\r\n\
                 --{BOUNDARY}--\r\n"
            );
            return self
                .post(endpoint)
                .header(
                    "content-type",
                    format!("multipart/form-data; boundary={BOUNDARY}"),
                )
                .header("accept", "application/json")
                .body(body);
        }

        let mut req = self
            .post(endpoint)
            .header("accept", "application/json")
            .form(&[("operations", ops_json), ("map", map_json)]);
        for (name, attachment) in collected_files {
            req = req.attach(&name, attachment);
        }
        req
    }
}

/// Computes the configured GraphQL endpoint URI from [`MeridiasBeaconConfig::route`].
#[must_use]
pub fn graphql_endpoint_uri(app: &Application) -> String {
    let config = app.config().section::<MeridiasBeaconConfig>();
    let prefix = config.route.prefix.trim_matches('/');
    let uri = config.route.uri.trim_start_matches('/');
    if prefix.is_empty() {
        format!("/{uri}")
    } else if uri.is_empty() {
        format!("/{prefix}")
    } else {
        format!("/{prefix}/{uri}")
    }
}

fn percent_encode(input: &str) -> String {
    let mut encoded = String::with_capacity(input.len());
    for byte in input.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                encoded.push(byte as char);
            }
            _ => {
                let _ = write!(encoded, "%{byte:02X}");
            }
        }
    }
    encoded
}
