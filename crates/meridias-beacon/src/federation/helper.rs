//! Federation version detection, `FieldSet` parsing, and entity key extraction utilities.

use std::collections::{BTreeMap, HashSet};

use apollo_compiler::Schema;
use apollo_compiler::ast::{self, Selection};
use apollo_compiler::schema::ExtendedType;
use serde_json::{Map as JsonMap, Value as JsonValue};

use crate::error::{MeridiasBeaconError, Result};

use super::directives::{
    FEDERATION_V2_DIRECTIVE_NAMES, FEDERATION_V2_ONLY_DIRECTIVE_NAMES, KeyDirective, LinkDirective,
};

/// Detected Apollo Federation specification version for a subgraph schema.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum FederationVersion {
    /// Apollo Federation v1 (`@key`, `@extends`, `@external`, `@requires`, `@provides`).
    V1,
    /// Apollo Federation v2 (`@link`, `@shareable`, `@inaccessible`, `@override`, `@composeDirective`, `@interfaceObject`, or `resolvable: false`).
    V2,
}

/// Parsed Apollo Federation `FieldSet` (e.g. `"id"`, `"sku package"`, `"id org { id }"`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FieldSet {
    /// Top-level field selections in this `FieldSet`.
    pub fields: Vec<FieldSelection>,
}

/// A single field selection inside a [`FieldSet`], with optional nested subfields.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FieldSelection {
    /// Exact GraphQL field name.
    pub name: String,
    /// Nested subfield selections when this field selects an object or interface.
    pub subfields: Option<FieldSet>,
}

impl FieldSet {
    /// Parses a Federation `FieldSet` string (e.g. `"id org { id }"`).
    ///
    /// Rejects empty strings, syntax errors, aliases, arguments, variables,
    /// and fragment spreads.
    pub fn parse(raw: &str) -> Result<Self> {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return Err(MeridiasBeaconError::directive(
                "Federation FieldSet must not be empty",
            ));
        }

        let synthetic = format!("fragment _FederationFieldSet on _FederationRoot {{ {trimmed} }}");
        let doc = ast::Document::parse(&synthetic, "fieldset.graphql").map_err(|with_errs| {
            let msg = with_errs
                .errors
                .iter()
                .next()
                .map_or_else(|| "invalid FieldSet syntax".to_owned(), |e| e.to_string());
            MeridiasBeaconError::directive(format!("Invalid Federation FieldSet `{raw}`: {msg}"))
        })?;

        let Some(ast::Definition::FragmentDefinition(frag)) = doc.definitions.first() else {
            return Err(MeridiasBeaconError::directive(format!(
                "Invalid Federation FieldSet `{raw}`"
            )));
        };

        let fields = convert_selections(&frag.selection_set, raw)?;
        if fields.is_empty() {
            return Err(MeridiasBeaconError::directive(format!(
                "Federation FieldSet `{raw}` must select at least one field"
            )));
        }

        Ok(Self { fields })
    }

    /// Returns `true` if this `FieldSet` contains a top-level field named `name`.
    #[must_use]
    pub fn contains_field(&self, name: &str) -> bool {
        self.fields.iter().any(|f| f.name == name)
    }

    /// Returns the top-level field names in declaration order.
    #[must_use]
    pub fn top_level_names(&self) -> Vec<&str> {
        self.fields.iter().map(|f| f.name.as_str()).collect()
    }

    /// Returns `true` if every selection in this `FieldSet` is present in `representation`.
    #[must_use]
    pub fn matches_representation(&self, representation: &JsonMap<String, JsonValue>) -> bool {
        self.fields.iter().all(|sel| {
            let Some(val) = representation.get(&sel.name) else {
                return false;
            };
            match &sel.subfields {
                Some(sub) => match val {
                    JsonValue::Object(nested) => sub.matches_representation(nested),
                    _ => false,
                },
                None => !val.is_null(),
            }
        })
    }

    /// Extracts key-value pairs matching this `FieldSet` from `representation`.
    #[must_use]
    pub fn extract_values(
        &self,
        representation: &JsonMap<String, JsonValue>,
    ) -> Option<BTreeMap<String, JsonValue>> {
        if !self.matches_representation(representation) {
            return None;
        }
        let mut out = BTreeMap::new();
        for sel in &self.fields {
            if let Some(val) = representation.get(&sel.name) {
                out.insert(sel.name.clone(), val.clone());
            }
        }
        Some(out)
    }
}

fn convert_selections(selections: &[Selection], raw: &str) -> Result<Vec<FieldSelection>> {
    let mut out = Vec::with_capacity(selections.len());
    for sel in selections {
        match sel {
            Selection::Field(field) => {
                if field.alias.is_some() {
                    return Err(MeridiasBeaconError::directive(format!(
                        "Federation FieldSet `{raw}` must not contain field aliases"
                    )));
                }
                if !field.arguments.is_empty() {
                    return Err(MeridiasBeaconError::directive(format!(
                        "Federation FieldSet `{raw}` must not contain field arguments"
                    )));
                }
                if !field.directives.is_empty() {
                    return Err(MeridiasBeaconError::directive(format!(
                        "Federation FieldSet `{raw}` must not contain directives"
                    )));
                }
                let subfields = if field.selection_set.is_empty() {
                    None
                } else {
                    let children = convert_selections(&field.selection_set, raw)?;
                    if children.is_empty() {
                        None
                    } else {
                        Some(FieldSet { fields: children })
                    }
                };
                out.push(FieldSelection {
                    name: field.name.as_str().to_owned(),
                    subfields,
                });
            }
            Selection::InlineFragment(_) | Selection::FragmentSpread(_) => {
                return Err(MeridiasBeaconError::directive(format!(
                    "Federation FieldSet `{raw}` may only contain field selections"
                )));
            }
        }
    }
    Ok(out)
}

/// Parsed `@key` descriptor on a federated entity type.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EntityKey {
    /// Parsed `FieldSet` tree from `@key(fields: "...")`.
    pub fields: FieldSet,
    /// Original raw `fields` string from `@key(fields: "...")`.
    pub raw_fields: String,
    /// Whether this `@key` is resolvable by this subgraph (`true` by default).
    pub resolvable: bool,
}

/// Stateless utilities for inspecting Apollo Federation metadata on an `apollo_compiler::Schema`.
#[derive(Debug, Default, Clone, Copy)]
pub struct FederationHelper;

impl FederationHelper {
    /// Detects whether `schema` uses Apollo Federation v1 or v2.
    ///
    /// Returns [`FederationVersion::V2`] when `@link` or any v2-only directive
    /// (`@shareable`, `@inaccessible`, `@override`, `@composeDirective`, `@interfaceObject`),
    /// `@key(..., resolvable: ...)` with explicit `resolvable`, or `@external` on an `OBJECT`
    /// is present; otherwise returns [`FederationVersion::V1`].
    #[must_use]
    pub fn detect_version(schema: &Schema) -> FederationVersion {
        if schema.schema_definition.directives.has("link")
            || schema
                .schema_definition
                .directives
                .has("composeDirective")
        {
            return FederationVersion::V2;
        }

        for dir in &schema.schema_definition.directives.0 {
            if FEDERATION_V2_ONLY_DIRECTIVE_NAMES.contains(&dir.name.as_str()) {
                return FederationVersion::V2;
            }
        }

        for ty in schema.types.values() {
            if ty.is_built_in() {
                continue;
            }

            if let ExtendedType::Object(obj) = ty
                && obj.directives.has("external")
            {
                return FederationVersion::V2;
            }

            for dir in ty.directives() {
                let dname = dir.name.as_str();
                if FEDERATION_V2_ONLY_DIRECTIVE_NAMES.contains(&dname) {
                    return FederationVersion::V2;
                }
                if dname == "key" && dir.specified_argument_by_name("resolvable").is_some() {
                    return FederationVersion::V2;
                }
            }

            match ty {
                ExtendedType::Object(obj) => {
                    if fields_use_v2(&obj.fields) {
                        return FederationVersion::V2;
                    }
                }
                ExtendedType::Interface(iface) => {
                    if fields_use_v2(&iface.fields) {
                        return FederationVersion::V2;
                    }
                }
                ExtendedType::InputObject(input) => {
                    for dir in &input.directives.0 {
                        if FEDERATION_V2_ONLY_DIRECTIVE_NAMES.contains(&dir.name.as_str()) {
                            return FederationVersion::V2;
                        }
                    }
                    for f in input.fields.values() {
                        if f.directives
                            .iter()
                            .any(|d| FEDERATION_V2_ONLY_DIRECTIVE_NAMES.contains(&d.name.as_str()))
                        {
                            return FederationVersion::V2;
                        }
                    }
                }
                ExtendedType::Enum(e) => {
                    for val in e.values.values() {
                        if val
                            .directives
                            .iter()
                            .any(|d| FEDERATION_V2_ONLY_DIRECTIVE_NAMES.contains(&d.name.as_str()))
                        {
                            return FederationVersion::V2;
                        }
                    }
                }
                ExtendedType::Scalar(_) | ExtendedType::Union(_) => {}
            }
        }

        FederationVersion::V1
    }

    /// Returns `true` if [`Self::detect_version`] classifies `schema` as Federation v2.
    #[must_use]
    pub fn is_federation_v2(schema: &Schema) -> bool {
        Self::detect_version(schema) == FederationVersion::V2
    }

    /// Parses a `FieldSet` string (e.g. `"id org { id }"`).
    pub fn parse_field_set(raw: &str) -> Result<FieldSet> {
        FieldSet::parse(raw)
    }

    /// Returns all parsed `@link` directives attached to `schema.schema_definition`.
    #[must_use]
    pub fn link_directives(schema: &Schema) -> Vec<LinkDirective> {
        schema
            .schema_definition
            .directives
            .get_all("link")
            .filter_map(|comp| LinkDirective::from_directive(&comp.node))
            .collect()
    }

    /// Returns the `@link` directive targeting `specs.apollo.dev/federation/...`, if present.
    #[must_use]
    pub fn federation_link(schema: &Schema) -> Option<LinkDirective> {
        Self::link_directives(schema)
            .into_iter()
            .find(LinkDirective::is_federation_spec)
    }

    /// Returns the names (without `@`) of import-gated Apollo Federation v2 directives
    /// explicitly imported via a Federation v2 `@link` directive.
    ///
    /// Renamed imports (e.g. `{ name: "@policy", as: "@customPolicy" }`) do not register
    /// the original Federation directive name as imported.
    #[must_use]
    pub fn imported_v2_directives(schema: &Schema) -> Vec<String> {
        let mut imported = Vec::new();
        for link in Self::link_directives(schema) {
            if !link.is_federation_v2_spec() {
                continue;
            }
            for entry in link.import {
                let raw_name = entry.name.trim_start_matches('@');
                let alias_matches = entry
                    .alias
                    .as_deref()
                    .is_none_or(|a| a.trim_start_matches('@') == raw_name);
                if alias_matches
                    && FEDERATION_V2_DIRECTIVE_NAMES.contains(&raw_name)
                    && !imported.iter().any(|existing: &String| existing == raw_name)
                {
                    imported.push(raw_name.to_owned());
                }
            }
        }
        imported
    }

    /// Returns directive names that are explicitly defined by the application rather than
    /// coming from `default-schema.graphql`.
    ///
    /// When `metadata` contains [`crate::ast::document::USER_DIRECTIVES_METADATA_KEY`], it is
    /// consulted directly (preserving accuracy across `ASTCache` round-trips). Otherwise,
    /// `schema.sources` is inspected for definitions originating outside `default-schema.graphql`.
    #[must_use]
    pub fn app_defined_directives(
        schema: &Schema,
        metadata: Option<&BTreeMap<String, JsonValue>>,
    ) -> HashSet<String> {
        if let Some(meta) = metadata
            && let Some(JsonValue::Array(arr)) =
                meta.get(crate::ast::document::USER_DIRECTIVES_METADATA_KEY)
        {
            return arr
                .iter()
                .filter_map(JsonValue::as_str)
                .map(str::to_owned)
                .collect();
        }

        let mut app_defined = HashSet::new();
        for (name, def) in &schema.directive_definitions {
            if let Some(loc) = def.location()
                && schema.sources.get(&loc.file_id()).is_some_and(|src| {
                    src.path().file_name().and_then(|n| n.to_str())
                        != Some("default-schema.graphql")
                })
            {
                app_defined.insert(name.as_str().to_owned());
            }
        }
        app_defined
    }

    /// Returns all object type names carrying at least one `@key` directive (sorted deterministically).
    #[must_use]
    pub fn entity_types(schema: &Schema) -> Vec<String> {
        let mut entities: Vec<String> = schema
            .types
            .iter()
            .filter_map(|(name, ty)| match ty {
                ExtendedType::Object(obj) if !ty.is_built_in() && obj.directives.has("key") => {
                    Some(name.as_str().to_owned())
                }
                _ => None,
            })
            .collect();
        entities.sort();
        entities
    }

    /// Returns all object type names carrying at least one resolvable `@key` directive.
    #[must_use]
    pub fn resolvable_entity_types(schema: &Schema) -> Vec<String> {
        let mut entities: Vec<String> = schema
            .types
            .iter()
            .filter_map(|(name, ty)| match ty {
                ExtendedType::Object(obj) if !ty.is_built_in() => {
                    let has_resolvable_key = obj.directives.get_all("key").any(|dir| {
                        KeyDirective::from_directive(&dir.node).is_none_or(|k| k.resolvable)
                    });
                    has_resolvable_key.then(|| name.as_str().to_owned())
                }
                _ => None,
            })
            .collect();
        entities.sort();
        entities
    }

    /// Extracts all parsed `@key` descriptors for `type_name`.
    pub fn keys_for_type(schema: &Schema, type_name: &str) -> Result<Vec<EntityKey>> {
        let Some(ty) = schema.types.get(type_name) else {
            return Ok(Vec::new());
        };
        let key_dirs: Vec<_> = match ty {
            ExtendedType::Object(obj) => obj.directives.get_all("key").collect(),
            ExtendedType::Interface(iface) => iface.directives.get_all("key").collect(),
            _ => Vec::new(),
        };

        let mut out = Vec::with_capacity(key_dirs.len());
        for dir in key_dirs {
            let parsed = KeyDirective::from_ast(&dir.node)?;
            let fields = FieldSet::parse(&parsed.fields)?;
            out.push(EntityKey {
                fields,
                raw_fields: parsed.fields,
                resolvable: parsed.resolvable,
            });
        }
        Ok(out)
    }

    /// Extracts parsed `@key` descriptors for every entity type in `schema`.
    pub fn all_entity_keys(schema: &Schema) -> Result<BTreeMap<String, Vec<EntityKey>>> {
        let mut map = BTreeMap::new();
        for name in Self::entity_types(schema) {
            let keys = Self::keys_for_type(schema, &name)?;
            map.insert(name, keys);
        }
        Ok(map)
    }

    /// Finds the first [`EntityKey`] whose fields are all satisfied by `representation`.
    #[must_use]
    pub fn match_representation_key<'a>(
        keys: &'a [EntityKey],
        representation: &JsonMap<String, JsonValue>,
    ) -> Option<(&'a EntityKey, BTreeMap<String, JsonValue>)> {
        for key in keys {
            if let Some(vals) = key.fields.extract_values(representation) {
                return Some((key, vals));
            }
        }
        None
    }
}

fn fields_use_v2(
    fields: &apollo_compiler::collections::IndexMap<
        apollo_compiler::Name,
        apollo_compiler::schema::Component<ast::FieldDefinition>,
    >,
) -> bool {
    for field in fields.values() {
        for dir in &field.directives {
            if FEDERATION_V2_ONLY_DIRECTIVE_NAMES.contains(&dir.name.as_str()) {
                return true;
            }
        }
        for arg in &field.arguments {
            for dir in &arg.directives {
                if FEDERATION_V2_ONLY_DIRECTIVE_NAMES.contains(&dir.name.as_str()) {
                    return true;
                }
            }
        }
    }
    false
}
