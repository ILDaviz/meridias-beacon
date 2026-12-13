//! `Upload` scalar and [`UploadedFile`] bridging GraphQL Multipart Requests.

use std::collections::BTreeMap;
use std::path::Path;

use serde::{Deserialize, Serialize};
use serde_json::{Value as JsonValue, json};

use crate::error::{MeridiasBeaconError, Result};
use crate::execution::ResolvedValue;
use crate::execution::context::UploadedPart;
use crate::scalars::GraphQLScalar;

/// Uploaded file extracted from a GraphQL Multipart Request (`operations` + `map`).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct UploadedFile {
    /// Multipart variable path (e.g. `"variables.file"`).
    pub path: Option<String>,
    /// Original filename from `Content-Disposition`, if provided.
    pub filename: Option<String>,
    /// MIME content type, if provided.
    pub content_type: Option<String>,
    /// Byte length of the upload.
    pub size: usize,
    /// Raw file bytes.
    #[serde(default)]
    pub bytes: Vec<u8>,
}

impl UploadedFile {
    /// Creates an [`UploadedFile`] from a multipart [`UploadedPart`].
    #[must_use]
    pub fn from_part(path: impl Into<String>, part: &UploadedPart) -> Self {
        Self {
            path: Some(path.into()),
            filename: part.filename.clone(),
            content_type: part.content_type.clone(),
            size: part.bytes.len(),
            bytes: part.bytes.clone(),
        }
    }

    /// Hydrates an [`UploadedFile`] from a JSON upload descriptor emitted by
    /// `GraphQLController` (`{ "__upload__": true, "path": "..." }`) and `uploads`.
    pub fn from_json_and_uploads(
        value: &JsonValue,
        uploads: &BTreeMap<String, UploadedPart>,
    ) -> Result<Self> {
        let Some(obj) = value.as_object() else {
            return Err(MeridiasBeaconError::Execution(
                "Expected an Upload multipart file payload".to_owned(),
            ));
        };

        let is_marker = obj
            .get("__upload__")
            .and_then(JsonValue::as_bool)
            .unwrap_or(false);
        if !is_marker {
            return Err(MeridiasBeaconError::Execution(
                "Upload argument must be provided via multipart/form-data".to_owned(),
            ));
        }

        let path = obj
            .get("path")
            .and_then(JsonValue::as_str)
            .map(str::to_owned);

        if let Some(ref p) = path
            && let Some(part) = uploads.get(p)
        {
            return Ok(Self::from_part(p.clone(), part));
        }

        if let Some(bytes_val) = obj.get("bytes").and_then(JsonValue::as_array) {
            let bytes: Vec<u8> = bytes_val
                .iter()
                .filter_map(|v| v.as_u64().and_then(|n| u8::try_from(n).ok()))
                .collect();
            return Ok(Self {
                path,
                filename: obj
                    .get("filename")
                    .and_then(JsonValue::as_str)
                    .map(str::to_owned),
                content_type: obj
                    .get("content_type")
                    .and_then(JsonValue::as_str)
                    .map(str::to_owned),
                size: bytes.len(),
                bytes,
            });
        }

        Err(MeridiasBeaconError::Execution(format!(
            "Uploaded file payload missing for path `{}`",
            path.as_deref().unwrap_or("<unknown>")
        )))
    }

    /// Returns a sanitized ASCII alphanumeric file extension from [`Self::filename`], if present.
    #[must_use]
    pub fn extension(&self) -> Option<&str> {
        self.filename
            .as_deref()
            .and_then(|name| Path::new(name).extension())
            .and_then(|ext| ext.to_str())
            .filter(|ext| !ext.is_empty() && ext.len() <= 16 && ext.chars().all(|c| c.is_ascii_alphanumeric()))
    }
}

/// Built-in `Upload` scalar (GraphQL Multipart Request spec).
#[derive(Debug, Clone, Copy, Default)]
pub struct Upload;

impl GraphQLScalar for Upload {
    fn name(&self) -> &str {
        "Upload"
    }

    fn serialize(&self, value: &ResolvedValue) -> Result<JsonValue> {
        match value {
            ResolvedValue::Null => Ok(JsonValue::Null),
            _ => Err(MeridiasBeaconError::Execution(
                "`Upload` is an input-only scalar and cannot be serialized in GraphQL responses"
                    .to_owned(),
            )),
        }
    }

    fn parse_value(&self, value: &JsonValue) -> Result<JsonValue> {
        let Some(obj) = value.as_object() else {
            return Err(MeridiasBeaconError::Execution(
                "Invalid `Upload` scalar value: expected multipart upload payload".to_owned(),
            ));
        };
        if obj
            .get("__upload__")
            .and_then(JsonValue::as_bool)
            .unwrap_or(false)
        {
            return Ok(value.clone());
        }
        if let Some(filename) = obj.get("filename").and_then(JsonValue::as_str) {
            return Ok(json!({
                "__upload__": true,
                "filename": filename,
                "content_type": obj.get("content_type").cloned().unwrap_or(JsonValue::Null),
                "size": obj.get("size").cloned().unwrap_or(json!(0)),
            }));
        }
        Err(MeridiasBeaconError::Execution(
            "Invalid `Upload` scalar value: expected multipart upload descriptor".to_owned(),
        ))
    }
}
