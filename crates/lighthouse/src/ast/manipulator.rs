//! AST manipulator contracts matching `nuwave/lighthouse`'s `ManipulateAST` phase.

use std::fmt;
use std::sync::Arc;

use apollo_compiler::schema::ExtensionId;

use crate::ast::DocumentAST;
use crate::error::Result;

/// Manipulates a GraphQL type definition (`OBJECT`, `INTERFACE`, `UNION`, `ENUM`,
/// `INPUT_OBJECT`, `SCALAR`) during AST construction.
pub trait TypeManipulator: Send + Sync {
    /// Applies AST transformations for the type named `type_name`.
    fn manipulate_type(&self, document: &mut DocumentAST, type_name: &str) -> Result<()>;
}

/// Manipulates a GraphQL type extension (`extend type ...`, etc.) during AST construction.
pub trait TypeExtensionManipulator: Send + Sync {
    /// Applies AST transformations for an extension identified by `extension_id` on `type_name`.
    fn manipulate_type_extension(
        &self,
        document: &mut DocumentAST,
        type_name: &str,
        extension_id: &ExtensionId,
    ) -> Result<()>;
}

/// Manipulates a field definition on an object or interface type during AST construction.
pub trait FieldManipulator: Send + Sync {
    /// Applies AST transformations for `parent_type.field_name`.
    fn manipulate_field(
        &self,
        document: &mut DocumentAST,
        parent_type: &str,
        field_name: &str,
    ) -> Result<()>;
}

/// Manipulates a field argument definition during AST construction.
pub trait ArgManipulator: Send + Sync {
    /// Applies AST transformations for argument `arg_name` on `parent_type.field_name`.
    fn manipulate_argument(
        &self,
        document: &mut DocumentAST,
        parent_type: &str,
        field_name: &str,
        arg_name: &str,
    ) -> Result<()>;
}

/// Manipulates an input object field definition during AST construction.
pub trait InputFieldManipulator: Send + Sync {
    /// Applies AST transformations for `input_type.field_name`.
    fn manipulate_input_field(
        &self,
        document: &mut DocumentAST,
        input_type: &str,
        field_name: &str,
    ) -> Result<()>;
}

/// Collection of AST manipulators associated with a single SDL directive name.
#[derive(Clone, Default)]
pub struct ManipulatorSet {
    /// Type-level manipulators.
    pub type_manipulators: Vec<Arc<dyn TypeManipulator>>,
    /// Type-extension-level manipulators.
    pub type_extension_manipulators: Vec<Arc<dyn TypeExtensionManipulator>>,
    /// Field-level manipulators.
    pub field_manipulators: Vec<Arc<dyn FieldManipulator>>,
    /// Field-argument-level manipulators.
    pub arg_manipulators: Vec<Arc<dyn ArgManipulator>>,
    /// Input-field-level manipulators.
    pub input_field_manipulators: Vec<Arc<dyn InputFieldManipulator>>,
}

impl fmt::Debug for ManipulatorSet {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ManipulatorSet")
            .field("type_manipulators", &self.type_manipulators.len())
            .field(
                "type_extension_manipulators",
                &self.type_extension_manipulators.len(),
            )
            .field("field_manipulators", &self.field_manipulators.len())
            .field("arg_manipulators", &self.arg_manipulators.len())
            .field(
                "input_field_manipulators",
                &self.input_field_manipulators.len(),
            )
            .finish()
    }
}
