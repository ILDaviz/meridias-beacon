//! Deterministic AST builder executing Lighthouse AST manipulators.

use std::collections::BTreeMap;
use std::sync::Arc;

use apollo_compiler::schema::{ComponentOrigin, ExtendedType, ExtensionId};

use crate::ast::DocumentAST;
use crate::ast::manipulator::{
    ArgManipulator, FieldManipulator, InputFieldManipulator, ManipulatorSet,
    TypeExtensionManipulator, TypeManipulator,
};
use crate::error::Result;

/// Builds a [`DocumentAST`] and runs registered AST manipulators deterministically
/// in phase order:
/// `TypeManipulator` -> `TypeExtensionManipulator` -> `FieldManipulator` ->
/// `ArgManipulator` -> `InputFieldManipulator`.
#[derive(Debug, Default, Clone)]
pub struct ASTBuilder {
    manipulators: BTreeMap<String, ManipulatorSet>,
}

impl ASTBuilder {
    /// Creates an empty [`ASTBuilder`].
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Registers a [`TypeManipulator`] for directives matching `directive_name`.
    pub fn register_type_manipulator(
        &mut self,
        directive_name: impl Into<String>,
        manipulator: Arc<dyn TypeManipulator>,
    ) -> &mut Self {
        self.manipulators
            .entry(directive_name.into())
            .or_default()
            .type_manipulators
            .push(manipulator);
        self
    }

    /// Registers a [`TypeExtensionManipulator`] for directives matching `directive_name`.
    pub fn register_type_extension_manipulator(
        &mut self,
        directive_name: impl Into<String>,
        manipulator: Arc<dyn TypeExtensionManipulator>,
    ) -> &mut Self {
        self.manipulators
            .entry(directive_name.into())
            .or_default()
            .type_extension_manipulators
            .push(manipulator);
        self
    }

    /// Registers a [`FieldManipulator`] for directives matching `directive_name`.
    pub fn register_field_manipulator(
        &mut self,
        directive_name: impl Into<String>,
        manipulator: Arc<dyn FieldManipulator>,
    ) -> &mut Self {
        self.manipulators
            .entry(directive_name.into())
            .or_default()
            .field_manipulators
            .push(manipulator);
        self
    }

    /// Registers an [`ArgManipulator`] for directives matching `directive_name`.
    pub fn register_arg_manipulator(
        &mut self,
        directive_name: impl Into<String>,
        manipulator: Arc<dyn ArgManipulator>,
    ) -> &mut Self {
        self.manipulators
            .entry(directive_name.into())
            .or_default()
            .arg_manipulators
            .push(manipulator);
        self
    }

    /// Registers an [`InputFieldManipulator`] for directives matching `directive_name`.
    pub fn register_input_field_manipulator(
        &mut self,
        directive_name: impl Into<String>,
        manipulator: Arc<dyn InputFieldManipulator>,
    ) -> &mut Self {
        self.manipulators
            .entry(directive_name.into())
            .or_default()
            .input_field_manipulators
            .push(manipulator);
        self
    }

    /// Merges a pre-built [`ManipulatorSet`] for `directive_name`.
    pub fn register_manipulator_set(
        &mut self,
        directive_name: impl Into<String>,
        set: ManipulatorSet,
    ) -> &mut Self {
        let target = self.manipulators.entry(directive_name.into()).or_default();
        target.type_manipulators.extend(set.type_manipulators);
        target
            .type_extension_manipulators
            .extend(set.type_extension_manipulators);
        target.field_manipulators.extend(set.field_manipulators);
        target.arg_manipulators.extend(set.arg_manipulators);
        target
            .input_field_manipulators
            .extend(set.input_field_manipulators);
        self
    }

    /// Parses `sdl` (together with `DEFAULT_SCHEMA`) into a [`DocumentAST`] and runs all manipulators.
    pub fn build(&self, sdl: &str) -> Result<DocumentAST> {
        let mut document = DocumentAST::from_sdl(sdl)?;
        self.manipulate(&mut document)?;
        Ok(document)
    }

    /// Runs all registered AST manipulators against `document` in deterministic phase order.
    pub fn manipulate(&self, document: &mut DocumentAST) -> Result<()> {
        if self.manipulators.is_empty() {
            return Ok(());
        }

        self.run_type_manipulators(document)?;
        self.run_type_extension_manipulators(document)?;
        self.run_field_manipulators(document)?;
        self.run_arg_manipulators(document)?;
        self.run_input_field_manipulators(document)?;

        Ok(())
    }

    fn run_type_manipulators(&self, document: &mut DocumentAST) -> Result<()> {
        let targets: Vec<(String, Vec<String>)> = document
            .schema()
            .types
            .iter()
            .filter(|(_, ty)| !ty.is_built_in())
            .map(|(name, ty)| {
                let directives = ty
                    .directives()
                    .iter()
                    .filter(|d| matches!(d.origin, ComponentOrigin::Definition))
                    .map(|d| d.name.as_str().to_owned())
                    .collect();
                (name.as_str().to_owned(), directives)
            })
            .collect();

        for (type_name, directives) in targets {
            for dir_name in directives {
                if let Some(set) = self.manipulators.get(&dir_name) {
                    for m in &set.type_manipulators {
                        m.manipulate_type(document, &type_name)?;
                    }
                }
            }
        }
        Ok(())
    }

    fn run_type_extension_manipulators(&self, document: &mut DocumentAST) -> Result<()> {
        let mut targets: Vec<(String, ExtensionId, String)> = Vec::new();
        for (name, ty) in &document.schema().types {
            if ty.is_built_in() {
                continue;
            }
            for dir in ty.directives() {
                if let ComponentOrigin::Extension(ext_id) = &dir.origin {
                    targets.push((
                        name.as_str().to_owned(),
                        ext_id.clone(),
                        dir.name.as_str().to_owned(),
                    ));
                }
            }
        }

        for (type_name, ext_id, dir_name) in targets {
            if let Some(set) = self.manipulators.get(&dir_name) {
                for m in &set.type_extension_manipulators {
                    m.manipulate_type_extension(document, &type_name, &ext_id)?;
                }
            }
        }
        Ok(())
    }

    fn run_field_manipulators(&self, document: &mut DocumentAST) -> Result<()> {
        let mut targets: Vec<(String, String, Vec<String>)> = Vec::new();
        for (type_name, ty) in &document.schema().types {
            if ty.is_built_in() {
                continue;
            }
            let fields = match ty {
                ExtendedType::Object(obj) => Some(&obj.fields),
                ExtendedType::Interface(iface) => Some(&iface.fields),
                _ => None,
            };
            if let Some(fields) = fields {
                for (field_name, field) in fields {
                    let directives = field
                        .directives
                        .iter()
                        .map(|d| d.name.as_str().to_owned())
                        .collect();
                    targets.push((
                        type_name.as_str().to_owned(),
                        field_name.as_str().to_owned(),
                        directives,
                    ));
                }
            }
        }

        for (type_name, field_name, directives) in targets {
            for dir_name in directives {
                if let Some(set) = self.manipulators.get(&dir_name) {
                    for m in &set.field_manipulators {
                        m.manipulate_field(document, &type_name, &field_name)?;
                    }
                }
            }
        }
        Ok(())
    }

    fn run_arg_manipulators(&self, document: &mut DocumentAST) -> Result<()> {
        let mut targets: Vec<(String, String, String, Vec<String>)> = Vec::new();
        for (type_name, ty) in &document.schema().types {
            if ty.is_built_in() {
                continue;
            }
            let fields = match ty {
                ExtendedType::Object(obj) => Some(&obj.fields),
                ExtendedType::Interface(iface) => Some(&iface.fields),
                _ => None,
            };
            if let Some(fields) = fields {
                for (field_name, field) in fields {
                    for arg in &field.arguments {
                        let directives = arg
                            .directives
                            .iter()
                            .map(|d| d.name.as_str().to_owned())
                            .collect();
                        targets.push((
                            type_name.as_str().to_owned(),
                            field_name.as_str().to_owned(),
                            arg.name.as_str().to_owned(),
                            directives,
                        ));
                    }
                }
            }
        }

        for (type_name, field_name, arg_name, directives) in targets {
            for dir_name in directives {
                if let Some(set) = self.manipulators.get(&dir_name) {
                    for m in &set.arg_manipulators {
                        m.manipulate_argument(document, &type_name, &field_name, &arg_name)?;
                    }
                }
            }
        }
        Ok(())
    }

    fn run_input_field_manipulators(&self, document: &mut DocumentAST) -> Result<()> {
        let mut targets: Vec<(String, String, Vec<String>)> = Vec::new();
        for (type_name, ty) in &document.schema().types {
            if ty.is_built_in() {
                continue;
            }
            if let ExtendedType::InputObject(input) = ty {
                for (field_name, field) in &input.fields {
                    let directives = field
                        .directives
                        .iter()
                        .map(|d| d.name.as_str().to_owned())
                        .collect();
                    targets.push((
                        type_name.as_str().to_owned(),
                        field_name.as_str().to_owned(),
                        directives,
                    ));
                }
            }
        }

        for (input_name, field_name, directives) in targets {
            for dir_name in directives {
                if let Some(set) = self.manipulators.get(&dir_name) {
                    for m in &set.input_field_manipulators {
                        m.manipulate_input_field(document, &input_name, &field_name)?;
                    }
                }
            }
        }
        Ok(())
    }
}
