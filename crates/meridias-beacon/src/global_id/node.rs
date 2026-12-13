//! Relay `Node` interface AST manipulation and `NodeRegistry` resolution.

use std::collections::BTreeMap;
use std::fmt;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use apollo_compiler::schema::{ComponentName, ExtendedType};
use apollo_compiler::{Name, Schema};
use serde_json::Value as JsonValue;

use crate::ast::{ASTHelper, DocumentAST, TypeManipulator};
use crate::error::{MeridiasBeaconError, Result};
use crate::execution::{GraphQLContext, ResolvedValue};

use super::GlobalId;
use super::directives::NodeDirective;

/// Boxed async future returned by a registered Relay node resolver.
pub type BoxNodeFuture<'a> =
    Pin<Box<dyn Future<Output = Result<Option<ResolvedValue>>> + Send + 'a>>;

/// Type-erased async node resolver callback taking `(decoded_id, context)`.
pub type NodeResolverFn =
    Arc<dyn Fn(String, Arc<dyn GraphQLContext>) -> BoxNodeFuture<'static> + Send + Sync + 'static>;

/// Registry of Relay `Node` resolvers keyed by GraphQL type name or custom `@node(resolver: "...")` key.
///
/// Mirrors `Nuwave\Lighthouse\GlobalId\NodeRegistry`.
#[derive(Clone, Default)]
pub struct NodeRegistry {
    resolvers: BTreeMap<String, NodeResolverFn>,
    type_directives: BTreeMap<String, NodeDirective>,
}

impl fmt::Debug for NodeRegistry {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("NodeRegistry")
            .field("resolvers", &self.resolvers.keys().collect::<Vec<_>>())
            .field("type_directives", &self.type_directives)
            .finish()
    }
}

impl NodeRegistry {
    /// Creates an empty [`NodeRegistry`].
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Registers an async node resolver under a GraphQL type name or custom `@node(resolver: ...)` key.
    pub fn register_resolver<F, Fut>(&mut self, key: impl Into<String>, resolver: F)
    where
        F: Fn(String, Arc<dyn GraphQLContext>) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<Option<ResolvedValue>>> + Send + 'static,
    {
        self.resolvers.insert(
            key.into(),
            Arc::new(move |id, ctx| Box::pin(resolver(id, ctx))),
        );
    }

    /// Registers a pre-boxed [`NodeResolverFn`] under `key`.
    pub fn register_resolver_fn(&mut self, key: impl Into<String>, resolver: NodeResolverFn) {
        self.resolvers.insert(key.into(), resolver);
    }

    /// Records parsed [`NodeDirective`] metadata for a GraphQL object type name.
    pub fn register_type(&mut self, type_name: impl Into<String>, directive: NodeDirective) {
        self.type_directives.insert(type_name.into(), directive);
    }

    /// Returns `true` if an explicit resolver is registered under `key`.
    #[must_use]
    pub fn has_resolver(&self, key: &str) -> bool {
        self.resolvers.contains_key(key)
    }

    /// Returns all registered resolver keys.
    #[must_use]
    pub fn keys(&self) -> Vec<&str> {
        self.resolvers.keys().map(String::as_str).collect()
    }

    /// Resolves a node by `(type_name, decoded_id)` using registered custom resolvers.
    pub async fn resolve_node(
        &self,
        type_name: &str,
        id: &str,
        ctx: Arc<dyn GraphQLContext>,
        directive: Option<&NodeDirective>,
    ) -> Result<Option<ResolvedValue>> {
        let effective_directive = directive.or_else(|| self.type_directives.get(type_name));
        let resolver = effective_directive
            .and_then(|dir| dir.resolver.as_deref())
            .and_then(|key| self.resolvers.get(key))
            .or_else(|| self.resolvers.get(type_name));

        let Some(resolver) = resolver else {
            return Err(MeridiasBeaconError::Execution(format!(
                "No Relay `@node` resolver registered for type `{type_name}`."
            )));
        };

        let resolved = resolver(id.to_owned(), ctx).await?;
        Ok(resolved.map(|val| attach_typename(val, type_name)))
    }

    /// Resolves a node by `(type_name, decoded_id)`, falling back to [`crate::orm::ModelRegistry`]
    /// when no explicit resolver is registered for `type_name`.
    #[cfg(feature = "database")]
    pub async fn resolve_node_with_models(
        &self,
        type_name: &str,
        id: &str,
        ctx: Arc<dyn GraphQLContext>,
        directive: Option<&NodeDirective>,
        models: Option<&crate::orm::ModelRegistry>,
    ) -> Result<Option<ResolvedValue>> {
        let effective_directive = directive.or_else(|| self.type_directives.get(type_name));
        let explicit = effective_directive
            .and_then(|dir| dir.resolver.as_deref())
            .and_then(|key| self.resolvers.get(key))
            .or_else(|| self.resolvers.get(type_name));

        if let Some(resolver) = explicit {
            let resolved = resolver(id.to_owned(), ctx).await?;
            return Ok(resolved.map(|val| attach_typename(val, type_name)));
        }

        if let Some(model_registry) = models {
            let model_name = effective_directive
                .and_then(|dir| dir.model.as_deref())
                .unwrap_or(type_name);
            if let Some(model) = model_registry.get(model_name) {
                let id_json = id
                    .parse::<i64>()
                    .map_or_else(|_| JsonValue::String(id.to_owned()), JsonValue::from);
                let mut rows = model
                    .fetch_by_column_in(
                        model.primary_key(),
                        &[id_json],
                        &crate::orm::QuerySpec::default(),
                    )
                    .await?;
                return Ok(rows.drain(..).next().map(ResolvedValue::Object));
            }
        }

        Err(MeridiasBeaconError::Execution(format!(
            "No Relay `@node` resolver or model registered for type `{type_name}`."
        )))
    }

    /// Decodes a Relay global ID with `codec`, looks up `@node` metadata on `schema` (if provided),
    /// and resolves the node.
    pub async fn resolve_global_id(
        &self,
        codec: &dyn GlobalId,
        raw_global_id: &str,
        ctx: Arc<dyn GraphQLContext>,
        schema: Option<&Schema>,
    ) -> Result<Option<ResolvedValue>> {
        let (type_name, id) = codec.decode(raw_global_id)?;
        if let Some(s) = schema {
            ensure_schema_node_type(s, &type_name)?;
        }
        let directive = schema.and_then(|s| node_directive_on_schema(s, &type_name));
        self.resolve_node(&type_name, &id, ctx, directive.as_ref())
            .await
    }

    /// Decodes a Relay global ID with `codec`, looks up `@node` metadata on `schema` (if provided),
    /// and resolves the node using custom resolvers or [`crate::orm::ModelRegistry`] fallback.
    #[cfg(feature = "database")]
    pub async fn resolve_global_id_with_models(
        &self,
        codec: &dyn GlobalId,
        raw_global_id: &str,
        ctx: Arc<dyn GraphQLContext>,
        schema: Option<&Schema>,
        models: Option<&crate::orm::ModelRegistry>,
    ) -> Result<Option<ResolvedValue>> {
        let (type_name, id) = codec.decode(raw_global_id)?;
        if let Some(s) = schema {
            ensure_schema_node_type(s, &type_name)?;
        }
        let directive = schema.and_then(|s| node_directive_on_schema(s, &type_name));
        self.resolve_node_with_models(&type_name, &id, ctx, directive.as_ref(), models)
            .await
    }
}

fn ensure_schema_node_type(schema: &Schema, type_name: &str) -> Result<()> {
    let Some(ExtendedType::Object(obj)) = schema.types.get(type_name) else {
        return Err(MeridiasBeaconError::authorization(format!(
            "Type `{type_name}` does not implement Relay `Node`."
        )));
    };
    let implements_node = obj
        .implements_interfaces
        .iter()
        .any(|iface| iface.as_str() == "Node");
    let has_node_directive = ASTHelper::has_schema_directive(&obj.directives, "node");
    if !implements_node && !has_node_directive {
        return Err(MeridiasBeaconError::authorization(format!(
            "Type `{type_name}` does not implement Relay `Node`."
        )));
    }
    Ok(())
}

/// Looks up a parsed [`NodeDirective`] on `type_name` inside `schema`, if present.
#[must_use]
pub fn node_directive_on_schema(schema: &Schema, type_name: &str) -> Option<NodeDirective> {
    let ExtendedType::Object(obj) = schema.types.get(type_name)? else {
        return None;
    };
    let dir = ASTHelper::find_schema_directive(&obj.directives, "node")?;
    Some(NodeDirective::from_directive(dir))
}

fn attach_typename(value: ResolvedValue, type_name: &str) -> ResolvedValue {
    match value {
        ResolvedValue::Map(mut map) => {
            map.entry("__typename".to_owned())
                .or_insert_with(|| ResolvedValue::Scalar(JsonValue::String(type_name.to_owned())));
            ResolvedValue::Map(map)
        }
        other => other,
    }
}

/// AST manipulator for `@node`.
///
/// When a schema contains one or more object types annotated with `@node`:
/// 1. Idempotently defines `interface Node { id: ID! }` if absent.
/// 2. Adds `implements Node` to each `@node`-annotated object type (validating that an `id` field exists).
/// 3. Idempotently adds `node(id: ID!): Node` to the root `Query` type if absent.
#[derive(Debug, Default, Clone, Copy)]
pub struct NodeManipulator;

impl NodeManipulator {
    /// Creates a new [`NodeManipulator`].
    #[must_use]
    pub const fn new() -> Self {
        Self
    }

    /// Returns all object type names annotated with `@node` in `schema`.
    #[must_use]
    pub fn node_types(schema: &Schema) -> Vec<String> {
        let mut names = Vec::new();
        for (name, ty) in &schema.types {
            if let ExtendedType::Object(obj) = ty
                && ASTHelper::has_schema_directive(&obj.directives, "node")
            {
                names.push(name.as_str().to_owned());
            }
        }
        names
    }

    /// Scans `document` for `@node`-annotated object types and applies Relay `Node` AST mutations.
    ///
    /// Returns `Ok(true)` if any `@node` types were found and processed, or `Ok(false)` when the
    /// schema has no `@node` types (leaving non-Relay schemas untouched).
    pub fn manipulate_document(&self, document: &mut DocumentAST) -> Result<bool> {
        let node_types = Self::node_types(document.schema());
        if node_types.is_empty() {
            return Ok(false);
        }

        ensure_node_interface(document)?;
        for type_name in &node_types {
            attach_node_interface_to_object(document, type_name)?;
        }
        ensure_query_node_field(document)?;
        Ok(true)
    }
}

impl TypeManipulator for NodeManipulator {
    fn manipulate_type(&self, document: &mut DocumentAST, type_name: &str) -> Result<()> {
        let has_node = match document.schema().types.get(type_name) {
            Some(ExtendedType::Object(obj)) => {
                ASTHelper::has_schema_directive(&obj.directives, "node")
            }
            _ => false,
        };
        if !has_node {
            return Ok(());
        }

        ensure_node_interface(document)?;
        attach_node_interface_to_object(document, type_name)?;
        ensure_query_node_field(document)?;
        Ok(())
    }
}

fn ensure_node_interface(document: &mut DocumentAST) -> Result<()> {
    if document.schema().types.contains_key("Node") {
        return Ok(());
    }
    document.apply_extension_sdl(
        r#"
        "An object with a globally unique Relay ID."
        interface Node {
            "Globally unique identifier."
            id: ID!
        }
        "#,
    )
}

fn attach_node_interface_to_object(document: &mut DocumentAST, type_name: &str) -> Result<()> {
    let Some(ExtendedType::Object(obj_node)) = document.schema_mut().types.get_mut(type_name) else {
        return Err(MeridiasBeaconError::definition(format!(
            "`@node` can only be applied to object types, got `{type_name}`."
        )));
    };

    if !obj_node.fields.contains_key("id") {
        return Err(MeridiasBeaconError::definition(format!(
            "Object type `{type_name}` annotated with `@node` must declare an `id: ID!` field."
        )));
    }

    let already_implements = obj_node
        .implements_interfaces
        .iter()
        .any(|iface| iface.as_str() == "Node");
    if !already_implements {
        let iface_name = Name::new("Node").map_err(|err| {
            MeridiasBeaconError::definition(format!("Invalid interface name `Node`: {err}"))
        })?;
        obj_node
            .make_mut()
            .implements_interfaces
            .insert(ComponentName::from(iface_name));
    }

    Ok(())
}

fn ensure_query_node_field(document: &mut DocumentAST) -> Result<()> {
    let query_name = document
        .schema()
        .schema_definition
        .query
        .as_ref()
        .map_or_else(|| "Query".to_owned(), |name| name.as_str().to_owned());

    let Some(ExtendedType::Object(query_obj)) = document.schema().types.get(query_name.as_str()) else {
        return Ok(());
    };
    if query_obj.fields.contains_key("node") {
        return Ok(());
    }

    document.apply_extension_sdl(&format!(
        "extend type {query_name} {{ node(id: ID!): Node }}"
    ))
}
