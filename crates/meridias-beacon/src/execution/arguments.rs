//! Structured GraphQL argument tree (`ArgumentSet`, `Argument`, `NamedType`, `ListType`),
//! recursive factory (`ArgumentSetFactory`), and partitioner (`ArgPartitioner`).

use std::collections::BTreeMap;

use apollo_compiler::ast::{
    Directive, FieldDefinition, InputValueDefinition, Type as AstType, Value as AstValue,
};
use apollo_compiler::executable::Field;
use apollo_compiler::schema::ExtendedType;
use apollo_compiler::{Node, Schema};
use serde_json::{Map as JsonMap, Value as JsonValue};

use crate::error::Result;

/// Named GraphQL type reference on an argument or input field.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NamedType {
    /// Exact GraphQL type name (e.g. `"String"`, `"CreatePostInput"`).
    pub name: String,
    /// Whether this type node is wrapped in `!`.
    pub non_null: bool,
}

/// List GraphQL type reference on an argument or input field.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ListType {
    /// Element type inside `[...]`.
    pub element_type: Box<ArgumentType>,
    /// Whether the outer list itself is wrapped in `!`.
    pub non_null: bool,
}

/// Recursive GraphQL type descriptor matching Lighthouse's `NamedType | ListType`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ArgumentType {
    /// Scalar, enum, or input object type.
    Named(NamedType),
    /// List type `[...]`.
    List(ListType),
}

impl ArgumentType {
    /// Converts an `apollo_compiler::ast::Type` into [`ArgumentType`].
    #[must_use]
    pub fn from_ast_type(ty: &AstType) -> Self {
        match ty {
            AstType::Named(name) => Self::Named(NamedType {
                name: name.as_str().to_owned(),
                non_null: false,
            }),
            AstType::NonNullNamed(name) => Self::Named(NamedType {
                name: name.as_str().to_owned(),
                non_null: true,
            }),
            AstType::List(inner) => Self::List(ListType {
                element_type: Box::new(Self::from_ast_type(inner)),
                non_null: false,
            }),
            AstType::NonNullList(inner) => Self::List(ListType {
                element_type: Box::new(Self::from_ast_type(inner)),
                non_null: true,
            }),
        }
    }

    /// Returns `true` when the outermost type wrapper is non-null (`!`).
    #[must_use]
    pub const fn is_non_null(&self) -> bool {
        match self {
            Self::Named(n) => n.non_null,
            Self::List(l) => l.non_null,
        }
    }

    /// Returns `true` when this type node is a list (`[...]`).
    #[must_use]
    pub const fn is_list(&self) -> bool {
        matches!(self, Self::List(_))
    }

    /// Returns the innermost [`NamedType`] after unwrapping list wrappers.
    #[must_use]
    pub fn inner_named(&self) -> &NamedType {
        match self {
            Self::Named(n) => n,
            Self::List(l) => l.element_type.inner_named(),
        }
    }
}

/// A single coerced GraphQL argument or input object field together with its SDL directives
/// and optional nested [`ArgumentSet`] structure.
#[derive(Debug, Clone)]
pub struct Argument {
    /// Exact argument or input-field name.
    pub name: String,
    /// Coerced JSON value.
    pub value: JsonValue,
    /// SDL directives applied on this `InputValueDefinition`.
    pub directives: Vec<Node<Directive>>,
    /// Type metadata for this argument.
    pub type_info: ArgumentType,
    /// Nested [`ArgumentSet`] when `value` is an input object.
    pub nested: Option<Box<ArgumentSet>>,
    /// Nested [`ArgumentSet`] elements when `value` is a list of input objects.
    pub nested_list: Vec<ArgumentSet>,
}

impl Argument {
    /// Creates an [`Argument`] with scalar/unstructured value and no directives.
    #[must_use]
    pub fn simple(name: impl Into<String>, value: JsonValue, type_info: ArgumentType) -> Self {
        Self {
            name: name.into(),
            value,
            directives: Vec::new(),
            type_info,
            nested: None,
            nested_list: Vec::new(),
        }
    }

    /// Returns `true` if a directive with exact `directive_name` (without `@`) is attached.
    #[must_use]
    pub fn has_directive(&self, directive_name: &str) -> bool {
        self.directives.iter().any(|d| d.name == directive_name)
    }

    /// Returns the first directive matching `directive_name` (without `@`).
    #[must_use]
    pub fn directive(&self, directive_name: &str) -> Option<&Node<Directive>> {
        self.directives.iter().find(|d| d.name == directive_name)
    }

    /// Reconstructs the effective [`JsonValue`] from `nested` / `nested_list` when present.
    #[must_use]
    pub fn to_json(&self) -> JsonValue {
        if let Some(nested) = &self.nested {
            return JsonValue::Object(nested.to_json_map());
        }
        if !self.nested_list.is_empty() {
            return JsonValue::Array(
                self.nested_list
                    .iter()
                    .map(|set| JsonValue::Object(set.to_json_map()))
                    .collect(),
            );
        }
        self.value.clone()
    }
}

/// Ordered collection of GraphQL arguments (or input object fields) preserving SDL directives
/// and nested input objects for argument traversal/transformation pipelines.
#[derive(Debug, Clone, Default)]
pub struct ArgumentSet {
    /// Arguments keyed by exact name (or transformed name after `@rename` / `@spread`).
    pub arguments: BTreeMap<String, Argument>,
    /// Directives defined on the enclosing input object type (if any).
    pub directives: Vec<Node<Directive>>,
}

impl ArgumentSet {
    /// Creates an empty [`ArgumentSet`].
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Returns `true` when an argument with `name` exists.
    #[must_use]
    pub fn has(&self, name: &str) -> bool {
        self.arguments.contains_key(name)
    }

    /// Looks up an argument by exact `name`.
    #[must_use]
    pub fn get(&self, name: &str) -> Option<&Argument> {
        self.arguments.get(name)
    }

    /// Looks up a mutable argument by exact `name`.
    pub fn get_mut(&mut self, name: &str) -> Option<&mut Argument> {
        self.arguments.get_mut(name)
    }

    /// Inserts or replaces an [`Argument`].
    pub fn insert(&mut self, arg: Argument) {
        self.arguments.insert(arg.name.clone(), arg);
    }

    /// Removes an argument by exact `name`, returning it if present.
    pub fn remove(&mut self, name: &str) -> Option<Argument> {
        self.arguments.remove(name)
    }

    /// Renames an argument key in place (used by `@rename` / `@renameArgs`).
    pub fn rename(&mut self, from: &str, to: impl Into<String>) -> bool {
        let Some(mut arg) = self.arguments.remove(from) else {
            return false;
        };
        let to_name = to.into();
        arg.name = to_name.clone();
        self.arguments.insert(to_name, arg);
        true
    }

    /// Flattens a nested input object argument (`name`) into this [`ArgumentSet`] (used by `@spread`).
    pub fn spread(&mut self, name: &str) -> bool {
        let Some(arg) = self.arguments.remove(name) else {
            return false;
        };
        if let Some(nested) = arg.nested {
            for (_, child) in nested.arguments {
                self.arguments.insert(child.name.clone(), child);
            }
        }
        true
    }

    /// Converts all arguments recursively to a `serde_json::Map`.
    #[must_use]
    pub fn to_json_map(&self) -> JsonMap<String, JsonValue> {
        let mut map = JsonMap::new();
        for (k, arg) in &self.arguments {
            map.insert(k.clone(), arg.to_json());
        }
        map
    }

    /// Converts all arguments recursively to a `BTreeMap<String, JsonValue>`.
    #[must_use]
    pub fn to_value_map(&self) -> BTreeMap<String, JsonValue> {
        let mut map = BTreeMap::new();
        for (k, arg) in &self.arguments {
            map.insert(k.clone(), arg.to_json());
        }
        map
    }

    /// Returns `true` if there are no arguments in this set.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.arguments.is_empty()
    }

    /// Returns the number of top-level arguments in this set.
    #[must_use]
    pub fn len(&self) -> usize {
        self.arguments.len()
    }
}

/// Builds recursive [`ArgumentSet`] instances from a `Field` selection, schema definitions,
/// and coerced request variables.
#[derive(Debug, Default, Clone, Copy)]
pub struct ArgumentSetFactory;

impl ArgumentSetFactory {
    /// Creates an [`ArgumentSet`] for `field` using `schema` and `variables`.
    pub fn from_field(
        schema: &Schema,
        field: &Field,
        variables: &JsonMap<String, JsonValue>,
    ) -> Result<ArgumentSet> {
        let mut set = ArgumentSet::new();

        for arg_def in &field.definition.arguments {
            let sdl_name = arg_def.name.as_str();
            let ast_val = field
                .specified_argument_by_name(sdl_name)
                .or(arg_def.default_value.as_ref());

            let Some(ast_val) = ast_val else {
                continue;
            };

            let Some(json_val) = ast_value_to_json(ast_val, variables) else {
                continue;
            };

            let arg = build_argument_from_def(schema, arg_def, json_val);
            set.insert(arg);
        }

        Ok(set)
    }

    /// Recursively builds an [`ArgumentSet`] for an `InputObject` type from a JSON object.
    #[must_use]
    pub fn from_input_object(
        schema: &Schema,
        input_type_name: &str,
        obj: &JsonMap<String, JsonValue>,
    ) -> ArgumentSet {
        let mut set = ArgumentSet::new();
        let Some(ExtendedType::InputObject(input_ty)) = schema.types.get(input_type_name) else {
            for (k, v) in obj {
                set.insert(Argument::simple(
                    k.clone(),
                    v.clone(),
                    ArgumentType::Named(NamedType {
                        name: "String".to_owned(),
                        non_null: false,
                    }),
                ));
            }
            return set;
        };

        set.directives = input_ty
            .directives
            .0
            .iter()
            .map(|c| c.node.clone())
            .collect();

        for (field_name, field_def) in &input_ty.fields {
            let key = field_name.as_str();
            let value = match obj.get(key) {
                Some(v) => v.clone(),
                None => match &field_def.default_value {
                    Some(default_ast) => {
                        let empty = JsonMap::new();
                        match ast_value_to_json(default_ast, &empty) {
                            Some(v) => v,
                            None => continue,
                        }
                    }
                    None => continue,
                },
            };

            set.insert(build_argument_from_def(schema, &field_def.node, value));
        }

        set
    }

    /// Reconstructs an [`ArgumentSet`] for `field_def` from a JSON map of coerced arguments
    /// (used when re-executing queued `@async` mutations).
    #[must_use]
    pub fn from_field_args_map(
        schema: &Schema,
        field_def: &FieldDefinition,
        raw_args: &BTreeMap<String, JsonValue>,
    ) -> ArgumentSet {
        let mut set = ArgumentSet::new();
        for arg_def in &field_def.arguments {
            let sdl_name = arg_def.name.as_str();
            let value = if let Some(v) = raw_args.get(sdl_name) {
                v.clone()
            } else if let Some(default_ast) = &arg_def.default_value {
                let empty = JsonMap::new();
                match ast_value_to_json(default_ast, &empty) {
                    Some(v) => v,
                    None => continue,
                }
            } else {
                continue;
            };
            set.insert(build_argument_from_def(schema, arg_def, value));
        }
        for (k, v) in raw_args {
            if !set.has(k) {
                set.insert(Argument::simple(
                    k.clone(),
                    v.clone(),
                    ArgumentType::Named(NamedType {
                        name: "Mixed".to_owned(),
                        non_null: false,
                    }),
                ));
            }
        }
        set
    }
}

fn build_argument_from_def(
    schema: &Schema,
    def: &InputValueDefinition,
    value: JsonValue,
) -> Argument {
    let type_info = ArgumentType::from_ast_type(&def.ty);
    let inner_name = type_info.inner_named().name.as_str();
    let is_input_obj = matches!(schema.types.get(inner_name), Some(ExtendedType::InputObject(_)));

    let mut nested = None;
    let mut nested_list = Vec::new();

    if is_input_obj {
        match (&type_info, &value) {
            (ArgumentType::Named(_), JsonValue::Object(map)) => {
                nested = Some(Box::new(ArgumentSetFactory::from_input_object(
                    schema, inner_name, map,
                )));
            }
            (ArgumentType::List(_), JsonValue::Array(items)) => {
                for item in items {
                    if let JsonValue::Object(map) = item {
                        nested_list.push(ArgumentSetFactory::from_input_object(
                            schema, inner_name, map,
                        ));
                    }
                }
            }
            _ => {}
        }
    }

    Argument {
        name: def.name.as_str().to_owned(),
        value,
        directives: def.directives.0.clone(),
        type_info,
        nested,
        nested_list,
    }
}

/// Converts an `apollo_compiler::ast::Value` to `Option<JsonValue>` using `variables`.
///
/// Returns `None` when the AST value is an unset variable with no value in `variables`.
#[must_use]
pub fn ast_value_to_json(
    value: &AstValue,
    variables: &JsonMap<String, JsonValue>,
) -> Option<JsonValue> {
    match value {
        AstValue::Null => Some(JsonValue::Null),
        AstValue::Boolean(b) => Some(JsonValue::Bool(*b)),
        AstValue::String(s) => Some(JsonValue::String(s.clone())),
        AstValue::Enum(e) => Some(JsonValue::String(e.as_str().to_owned())),
        AstValue::Int(i) => {
            let parsed = i
                .as_str()
                .parse::<i64>()
                .map(JsonValue::from)
                .unwrap_or_else(|_| JsonValue::String(i.as_str().to_owned()));
            Some(parsed)
        }
        AstValue::Float(f) => {
            let parsed = f
                .as_str()
                .parse::<f64>()
                .ok()
                .and_then(serde_json::Number::from_f64)
                .map_or_else(|| JsonValue::String(f.as_str().to_owned()), JsonValue::Number);
            Some(parsed)
        }
        AstValue::Variable(var_name) => variables.get(var_name.as_str()).cloned(),
        AstValue::List(items) => {
            let mut out = Vec::with_capacity(items.len());
            for item in items {
                out.push(ast_value_to_json(item, variables).unwrap_or(JsonValue::Null));
            }
            Some(JsonValue::Array(out))
        }
        AstValue::Object(entries) => {
            let mut map = JsonMap::new();
            for (k, v) in entries {
                if let Some(resolved) = ast_value_to_json(v, variables) {
                    map.insert(k.as_str().to_owned(), resolved);
                }
            }
            Some(JsonValue::Object(map))
        }
    }
}

/// Partitions an [`ArgumentSet`] into matching and remaining sets based on a predicate.
#[derive(Debug, Default, Clone, Copy)]
pub struct ArgPartitioner;

/// Result of partitioning an [`ArgumentSet`] into `(matched, rest)`.
#[derive(Debug, Clone)]
pub struct PartitionedArgs {
    /// Arguments matching the partition predicate.
    pub matched: ArgumentSet,
    /// Remaining arguments not matching the predicate.
    pub rest: ArgumentSet,
}

impl ArgPartitioner {
    /// Splits `set` into `(matched, rest)` where `predicate(&arg)` determines placement.
    #[must_use]
    pub fn partition<F>(set: &ArgumentSet, mut predicate: F) -> PartitionedArgs
    where
        F: FnMut(&Argument) -> bool,
    {
        let mut matched = ArgumentSet {
            arguments: BTreeMap::new(),
            directives: set.directives.clone(),
        };
        let mut rest = ArgumentSet {
            arguments: BTreeMap::new(),
            directives: set.directives.clone(),
        };

        for (name, arg) in &set.arguments {
            if predicate(arg) {
                matched.arguments.insert(name.clone(), arg.clone());
            } else {
                rest.arguments.insert(name.clone(), arg.clone());
            }
        }

        PartitionedArgs { matched, rest }
    }

    /// Splits `set` into arguments carrying at least one directive in `directive_names`
    /// versus all other arguments.
    #[must_use]
    pub fn partition_by_directives(set: &ArgumentSet, directive_names: &[&str]) -> PartitionedArgs {
        Self::partition(set, |arg| {
            arg.directives
                .iter()
                .any(|d| directive_names.contains(&d.name.as_str()))
        })
    }
}
