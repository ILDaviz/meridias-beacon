//! Feature flag gating (`@feature`, `FeatureFlagRegistry`, `laravel::feature` bridge).

pub mod directives;

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use apollo_compiler::Schema;
use apollo_compiler::schema::ExtendedType;

use crate::error::{MeridiasBeaconError, Result};
use crate::execution::GraphQLContext;

pub use directives::{FEATURE_DIRECTIVE_SDL, FeatureDirective};

/// Boxed async future returned by a dynamic feature flag evaluator.
pub type BoxFeatureFuture<'a> = Pin<Box<dyn Future<Output = Result<bool>> + Send + 'a>>;

/// Type-erased async callback evaluating whether a feature flag is active for a [`GraphQLContext`].
pub type FeatureFlagCallback =
    Arc<dyn Fn(Arc<dyn GraphQLContext>) -> BoxFeatureFuture<'static> + Send + Sync + 'static>;

/// Computed visibility mask of schema elements hidden by `@feature` directives for a given context.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct FeatureVisibility {
    /// Type names hidden from introspection and execution.
    pub hidden_types: BTreeSet<String>,
    /// Field coordinates `(TypeName, fieldName)` hidden from introspection and execution.
    pub hidden_fields: BTreeSet<(String, String)>,
    /// Argument coordinates `(TypeName, fieldName, argName)` hidden from introspection and execution.
    pub hidden_arguments: BTreeSet<(String, String, String)>,
    /// Input field coordinates `(InputTypeName, fieldName)` hidden from introspection and execution.
    pub hidden_input_fields: BTreeSet<(String, String)>,
}

impl FeatureVisibility {
    /// Returns `true` if `type_name` is visible (not hidden by `@feature`).
    #[must_use]
    pub fn is_type_visible(&self, type_name: &str) -> bool {
        !self.hidden_types.contains(type_name)
    }

    /// Returns `true` if `parent_type.field_name` is visible.
    #[must_use]
    pub fn is_field_visible(&self, parent_type: &str, field_name: &str) -> bool {
        self.is_type_visible(parent_type)
            && !self
                .hidden_fields
                .contains(&(parent_type.to_owned(), field_name.to_owned()))
    }

    /// Returns `true` if argument `arg_name` on `parent_type.field_name` is visible.
    #[must_use]
    pub fn is_argument_visible(&self, parent_type: &str, field_name: &str, arg_name: &str) -> bool {
        self.is_field_visible(parent_type, field_name)
            && !self.hidden_arguments.contains(&(
                parent_type.to_owned(),
                field_name.to_owned(),
                arg_name.to_owned(),
            ))
    }

    /// Returns `true` if input field `field_name` on `input_type` is visible.
    #[must_use]
    pub fn is_input_field_visible(&self, input_type: &str, field_name: &str) -> bool {
        self.is_type_visible(input_type)
            && !self
                .hidden_input_fields
                .contains(&(input_type.to_owned(), field_name.to_owned()))
    }
}

/// Registry and runtime evaluator for `@feature` flags, integrating explicit static/dynamic flags
/// with `laravel::feature` (`#[laravel::feature::flag]`).
#[derive(Clone, Default)]
pub struct FeatureFlagRegistry {
    static_flags: BTreeMap<String, bool>,
    dynamic_flags: BTreeMap<String, FeatureFlagCallback>,
}

impl fmt::Debug for FeatureFlagRegistry {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("FeatureFlagRegistry")
            .field("static_flags", &self.static_flags)
            .field("dynamic_flags", &self.dynamic_flags.keys().collect::<Vec<_>>())
            .finish()
    }
}

impl FeatureFlagRegistry {
    /// Creates an empty [`FeatureFlagRegistry`].
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Registers or overrides a static boolean feature flag by exact name.
    pub fn register_static(&mut self, name: impl Into<String>, active: bool) {
        self.static_flags.insert(name.into(), active);
    }

    /// Registers a context-aware async feature flag evaluator by exact name.
    pub fn register_fn<F, Fut>(&mut self, name: impl Into<String>, callback: F)
    where
        F: Fn(Arc<dyn GraphQLContext>) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<bool>> + Send + 'static,
    {
        self.dynamic_flags
            .insert(name.into(), Arc::new(move |ctx| Box::pin(callback(ctx))));
    }

    /// Registers a pre-boxed [`FeatureFlagCallback`] by exact name.
    pub fn register_callback(&mut self, name: impl Into<String>, callback: FeatureFlagCallback) {
        self.dynamic_flags.insert(name.into(), callback);
    }

    /// Returns `true` if `name` is explicitly registered in this registry or defined via `laravel::feature`.
    #[must_use]
    pub fn has(&self, name: &str) -> bool {
        self.dynamic_flags.contains_key(name)
            || self.static_flags.contains_key(name)
            || laravel::feature::find(name).is_some()
    }

    /// Evaluates whether feature flag `name` is active for `ctx`.
    ///
    /// Resolution order:
    /// 1. Explicit dynamic callback in this registry.
    /// 2. Explicit static flag in this registry.
    /// 3. Global `laravel::feature::find(name)` when running inside an active `laravel::Application` context.
    /// 4. Defaults to `false` (inactive) when unknown.
    pub async fn is_active(&self, name: &str, ctx: Arc<dyn GraphQLContext>) -> Result<bool> {
        if let Some(callback) = self.dynamic_flags.get(name) {
            return callback(ctx).await;
        }
        if let Some(&active) = self.static_flags.get(name) {
            return Ok(active);
        }
        if laravel::context::Context::current().is_some()
            && let Some(flag) = laravel::feature::find(name)
            && flag.is_for::<laravel::feature::Global>()
        {
            return laravel::feature::active(flag).await.map_err(|err| {
                MeridiasBeaconError::Execution(format!(
                    "Failed to evaluate `laravel::feature` flag `{name}`: {err}"
                ))
            });
        }
        Ok(false)
    }

    /// Evaluates whether a single [`FeatureDirective`] permits access for `ctx`.
    pub async fn is_allowed(
        &self,
        directive: &FeatureDirective,
        ctx: Arc<dyn GraphQLContext>,
    ) -> Result<bool> {
        let active = self.is_active(&directive.name, ctx).await?;
        Ok(directive.matches(active))
    }

    /// Evaluates whether ALL [`FeatureDirective`] annotations on a schema element permit access.
    pub async fn are_all_allowed(
        &self,
        directives: &[FeatureDirective],
        ctx: Arc<dyn GraphQLContext>,
    ) -> Result<bool> {
        for directive in directives {
            if !self.is_allowed(directive, Arc::clone(&ctx)).await? {
                return Ok(false);
            }
        }
        Ok(true)
    }

    /// Computes a [`FeatureVisibility`] mask for `schema` under `ctx`, identifying every type,
    /// field, argument, and input field hidden by `@feature`.
    pub async fn compute_visibility(
        &self,
        schema: &Schema,
        ctx: Arc<dyn GraphQLContext>,
    ) -> Result<FeatureVisibility> {
        let mut visibility = FeatureVisibility::default();

        for (type_name, ty) in &schema.types {
            let type_dirs = FeatureDirective::from_schema_directives(ty.directives())?;
            if !type_dirs.is_empty() && !self.are_all_allowed(&type_dirs, Arc::clone(&ctx)).await? {
                visibility.hidden_types.insert(type_name.as_str().to_owned());
                continue;
            }

            match ty {
                ExtendedType::Object(obj) => {
                    for (field_name, field) in &obj.fields {
                        let field_dirs = FeatureDirective::from_directives(&field.directives)?;
                        if !field_dirs.is_empty()
                            && !self.are_all_allowed(&field_dirs, Arc::clone(&ctx)).await?
                        {
                            visibility.hidden_fields.insert((
                                type_name.as_str().to_owned(),
                                field_name.as_str().to_owned(),
                            ));
                            continue;
                        }
                        for arg in &field.arguments {
                            let arg_dirs = FeatureDirective::from_directives(&arg.directives)?;
                            if !arg_dirs.is_empty()
                                && !self.are_all_allowed(&arg_dirs, Arc::clone(&ctx)).await?
                            {
                                visibility.hidden_arguments.insert((
                                    type_name.as_str().to_owned(),
                                    field_name.as_str().to_owned(),
                                    arg.name.as_str().to_owned(),
                                ));
                            }
                        }
                    }
                }
                ExtendedType::Interface(iface) => {
                    for (field_name, field) in &iface.fields {
                        let field_dirs = FeatureDirective::from_directives(&field.directives)?;
                        if !field_dirs.is_empty()
                            && !self.are_all_allowed(&field_dirs, Arc::clone(&ctx)).await?
                        {
                            visibility.hidden_fields.insert((
                                type_name.as_str().to_owned(),
                                field_name.as_str().to_owned(),
                            ));
                            continue;
                        }
                        for arg in &field.arguments {
                            let arg_dirs = FeatureDirective::from_directives(&arg.directives)?;
                            if !arg_dirs.is_empty()
                                && !self.are_all_allowed(&arg_dirs, Arc::clone(&ctx)).await?
                            {
                                visibility.hidden_arguments.insert((
                                    type_name.as_str().to_owned(),
                                    field_name.as_str().to_owned(),
                                    arg.name.as_str().to_owned(),
                                ));
                            }
                        }
                    }
                }
                ExtendedType::InputObject(input) => {
                    for (field_name, field) in &input.fields {
                        let field_dirs = FeatureDirective::from_directives(&field.directives)?;
                        if !field_dirs.is_empty()
                            && !self.are_all_allowed(&field_dirs, Arc::clone(&ctx)).await?
                        {
                            visibility.hidden_input_fields.insert((
                                type_name.as_str().to_owned(),
                                field_name.as_str().to_owned(),
                            ));
                        }
                    }
                }
                _ => {}
            }
        }

        Ok(visibility)
    }
}
