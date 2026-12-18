//! Field argument preparation, `@spread` / `@rename` synchronization, and input coercion.

use std::collections::BTreeMap;

use apollo_compiler::ast::Type as AstType;
use apollo_compiler::executable::Field;
use apollo_compiler::schema::ExtendedType;
use serde_json::{Map as JsonMap, Value as JsonValue};

use crate::directives::arguments::{ArgPipelineContext, apply_arg_directives};
use crate::directives::types::{DeprecatedDirective, DeprecatedKind, DeprecatedUsage};
use crate::error::{MeridiasBeaconError, Result};
use crate::scalars::UploadedFile;

use crate::execution::arguments::{
    Argument, ArgumentSet, ArgumentSetFactory, ArgumentType, NamedType as ArgNamedType,
    ast_value_to_json,
};
use crate::execution::context::GraphQLContext;
use crate::execution::introspection::is_ast_element_visible;
use crate::execution::schema::{ExecutableSchema, directive_string_arg};

pub(in crate::execution) async fn prepare_field_arguments(
    schema: &ExecutableSchema,
    parent_type: &str,
    field: &Field,
    variables: &JsonMap<String, JsonValue>,
    context: &dyn GraphQLContext,
) -> Result<ArgumentSet> {
    if field.arguments.is_empty()
        && field.definition.arguments.is_empty()
        && field.definition.directives.is_empty()
    {
        return Ok(ArgumentSet::new());
    }

    let mut set = ArgumentSetFactory::from_field(schema.schema(), field, variables)?;

    let mut raw_map = JsonMap::new();
    for arg_def in &field.definition.arguments {
        let sdl_name = arg_def.name.as_str();
        let ast_val = field
            .specified_argument_by_name(sdl_name)
            .or(arg_def.default_value.as_ref());

        if field.specified_argument_by_name(sdl_name).is_some() {
            if !is_ast_element_visible(&arg_def.directives, schema.app_env()) {
                return Err(MeridiasBeaconError::Execution(format!(
                    "Argument `{sdl_name}` on `{parent_type}.{}` is hidden in environment `{}`",
                    field.name,
                    schema.app_env()
                )));
            }
            if let Some(dep_dir) = arg_def.directives.get("deprecated") {
                schema.deprecated_usage().record(DeprecatedUsage {
                    coordinate: format!("{parent_type}.{}({sdl_name}:)", field.name),
                    kind: DeprecatedKind::Argument,
                    reason: DeprecatedDirective::from_directive(dep_dir).reason,
                });
            }
        }

        let Some(ast_val) = ast_val else {
            continue;
        };
        let Some(raw_json) = ast_value_to_json(ast_val, variables) else {
            continue;
        };

        let coerced = coerce_input_value(
            schema,
            &arg_def.ty,
            raw_json,
            arg_def.directives.has("upload"),
            context,
        )?;
        raw_map.insert(sdl_name.to_owned(), coerced);
    }

    let mut pipeline_ctx =
        ArgPipelineContext::new(schema.schema(), context.uploads()).with_context(context);
    if let Some(local_root) = schema.upload_local_root() {
        pipeline_ctx = pipeline_ctx.with_upload_local_root(local_root);
    }

    let transformed_map = apply_arg_directives(
        raw_map,
        &field.definition.arguments,
        &field.definition.directives,
        &pipeline_ctx,
    )
    .await?;

    // Sync ArgumentSet with transformed_map while keeping directive/type metadata where keys align,
    // lifting child Argument metadata from `@spread` arguments so nested input directives survive.
    let mut prev_pool = flatten_spread_arguments(&mut set);
    let mut synced = ArgumentSet {
        arguments: BTreeMap::new(),
        directives: set.directives.clone(),
    };
    for (k, v) in transformed_map {
        if let Some(mut existing) = take_matching_argument(&mut prev_pool, &k) {
            sync_argument_value(&mut existing, v);
            synced.arguments.insert(k, existing);
        } else {
            synced.arguments.insert(
                k.clone(),
                Argument::simple(
                    k,
                    v,
                    ArgumentType::Named(ArgNamedType {
                        name: "String".to_owned(),
                        non_null: false,
                    }),
                ),
            );
        }
    }

    crate::execution::ecosystem::decode_global_id_arguments(schema, field, &mut synced)?;
    Ok(synced)
}

fn flatten_spread_arguments(set: &mut ArgumentSet) -> BTreeMap<String, Argument> {
    let mut pool = BTreeMap::new();
    for (k, mut arg) in std::mem::take(&mut set.arguments) {
        if arg.directive("spread").is_some()
            && let Some(mut nested) = arg.nested.take()
        {
            for (nk, narg) in flatten_spread_arguments(&mut nested) {
                pool.insert(nk, narg);
            }
        } else {
            pool.insert(k, arg);
        }
    }
    pool
}

fn take_matching_argument(prev: &mut BTreeMap<String, Argument>, key: &str) -> Option<Argument> {
    if let Some(arg) = prev.remove(key) {
        return Some(arg);
    }
    let renamed_orig = prev
        .iter()
        .find(|(_, arg)| {
            arg.directive("rename")
                .and_then(|d| directive_string_arg(d, "attribute"))
                .is_some_and(|attr| attr == key)
        })
        .map(|(orig_k, _)| orig_k.clone());
    renamed_orig.and_then(|orig| {
        prev.remove(&orig).map(|mut arg| {
            arg.name = key.to_owned();
            arg
        })
    })
}

fn sync_argument_value(arg: &mut Argument, value: JsonValue) {
    arg.value = value;
    match &arg.value {
        JsonValue::Object(map) => {
            if let Some(nested) = arg.nested.as_deref_mut() {
                sync_argument_set_from_map(nested, map);
            }
        }
        JsonValue::Array(items) if !arg.nested_list.is_empty() => {
            for (idx, nested_set) in arg.nested_list.iter_mut().enumerate() {
                if let Some(JsonValue::Object(map)) = items.get(idx) {
                    sync_argument_set_from_map(nested_set, map);
                }
            }
        }
        _ => {}
    }
}

fn sync_argument_set_from_map(set: &mut ArgumentSet, map: &JsonMap<String, JsonValue>) {
    let mut prev = flatten_spread_arguments(set);
    for (k, v) in map {
        if let Some(mut existing) = take_matching_argument(&mut prev, k) {
            sync_argument_value(&mut existing, v.clone());
            set.arguments.insert(k.clone(), existing);
        } else {
            set.arguments.insert(
                k.clone(),
                Argument::simple(
                    k.clone(),
                    v.clone(),
                    ArgumentType::Named(ArgNamedType {
                        name: "String".to_owned(),
                        non_null: false,
                    }),
                ),
            );
        }
    }
}

fn coerce_input_value(
    schema: &ExecutableSchema,
    ty: &AstType,
    value: JsonValue,
    has_upload_directive: bool,
    context: &dyn GraphQLContext,
) -> Result<JsonValue> {
    if value.is_null() {
        return Ok(JsonValue::Null);
    }

    match ty {
        AstType::List(inner) | AstType::NonNullList(inner) => match value {
            JsonValue::Array(items) => {
                let mut out = Vec::with_capacity(items.len());
                for item in items {
                    out.push(coerce_input_value(
                        schema,
                        inner,
                        item,
                        has_upload_directive,
                        context,
                    )?);
                }
                Ok(JsonValue::Array(out))
            }
            other => coerce_input_value(schema, inner, other, has_upload_directive, context),
        },
        AstType::Named(name) | AstType::NonNullNamed(name) => {
            let type_name = name.as_str();
            match schema.schema().types.get(type_name) {
                Some(ExtendedType::InputObject(input_obj)) => {
                    let JsonValue::Object(map) = value else {
                        return Ok(value);
                    };
                    let mut out = JsonMap::new();
                    for (k, v) in map {
                        if let Some(field_def) = input_obj.fields.get(k.as_str()) {
                            if !is_ast_element_visible(&field_def.directives, schema.app_env()) {
                                return Err(MeridiasBeaconError::Execution(format!(
                                    "Input field `{}.{k}` is hidden in environment `{}`",
                                    input_obj.name,
                                    schema.app_env()
                                )));
                            }
                            if let Some(dep_dir) = field_def.directives.get("deprecated") {
                                schema.deprecated_usage().record(DeprecatedUsage {
                                    coordinate: format!("{}.{k}", input_obj.name),
                                    kind: DeprecatedKind::InputField,
                                    reason: DeprecatedDirective::from_directive(dep_dir).reason,
                                });
                            }
                            let coerced = coerce_input_value(
                                schema,
                                &field_def.ty,
                                v,
                                field_def.directives.has("upload"),
                                context,
                            )?;
                            out.insert(k, coerced);
                        } else {
                            out.insert(k, v);
                        }
                    }
                    Ok(JsonValue::Object(out))
                }
                Some(ExtendedType::Enum(enum_def)) => {
                    if let JsonValue::String(member) = &value {
                        if let Some(enum_val_def) = enum_def.values.get(member.as_str())
                            && let Some(dep_dir) = enum_val_def.directives.get("deprecated")
                        {
                            schema.deprecated_usage().record(DeprecatedUsage {
                                coordinate: format!("{}.{member}", enum_def.name),
                                kind: DeprecatedKind::EnumValue,
                                reason: DeprecatedDirective::from_directive(dep_dir).reason,
                            });
                        }
                        if let Some(enum_impl) = schema.enums().get(enum_def.name.as_str())
                            && let Some(mapped) = enum_impl.resolve_graphql_name(member)
                        {
                            return Ok(mapped);
                        }
                    }
                    Ok(value)
                }
                Some(ExtendedType::Scalar(_)) => {
                    if type_name == "Upload" {
                        if has_upload_directive {
                            // Validate the upload descriptor exists while preserving `{ "__upload__": true, ... }`
                            // for `@upload` in `apply_arg_directives`.
                            let _ = UploadedFile::from_json_and_uploads(&value, context.uploads())?;
                            return Ok(value);
                        }
                        let hydrated =
                            UploadedFile::from_json_and_uploads(&value, context.uploads())?;
                        return Ok(serde_json::to_value(hydrated)?);
                    }
                    if let Some(scalar_impl) = schema.scalar_for(type_name) {
                        return scalar_impl.parse_value(&value);
                    }
                    Ok(value)
                }
                _ => Ok(value),
            }
        }
    }
}
