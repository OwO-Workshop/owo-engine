//! Validated execution and memory budgets for [`crate::ScriptHost`].

use crate::error::{ScriptError, ScriptErrorCode};

/// Hard resource caps enforced on every compiled and executed Rhai script.
///
/// Every field must be strictly greater than zero; Rhai interprets `0` as
/// unlimited, so [`ScriptLimits::validate`] fails closed with
/// [`ScriptErrorCode::InvalidConfig`] if any cap is zero.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ScriptLimits {
    /// Maximum Rhai VM operations allowed in a single evaluation or call.
    pub max_operations: u64,
    /// Maximum nested Rhai function call depth.
    pub max_call_levels: usize,
    /// Maximum expression nesting depth at top level.
    pub max_expr_depth: usize,
    /// Maximum expression nesting depth inside function bodies.
    pub max_function_expr_depth: usize,
    /// Maximum local variables in scope.
    pub max_variables: usize,
    /// Maximum script-defined functions per compiled script.
    pub max_functions: usize,
    /// Maximum byte length of any single Rhai string value.
    pub max_string_size: usize,
    /// Maximum number of elements in any single Rhai array.
    pub max_array_size: usize,
    /// Maximum number of entries in any single Rhai ordered map (`BTreeMap`).
    pub max_map_size: usize,
    /// Maximum source payload size in bytes accepted by [`crate::ScriptHost::compile`].
    pub max_source_bytes: usize,
    /// Maximum interned strings retained by the host engine.
    pub max_strings_interned: usize,
}

impl Default for ScriptLimits {
    fn default() -> Self {
        Self {
            max_operations: 100_000,
            max_call_levels: 32,
            max_expr_depth: 32,
            max_function_expr_depth: 32,
            max_variables: 128,
            max_functions: 64,
            max_string_size: 16 * 1024,
            max_array_size: 1_024,
            max_map_size: 256,
            max_source_bytes: 64 * 1024,
            max_strings_interned: 1_024,
        }
    }
}

impl ScriptLimits {
    /// Validates that every cap is strictly positive (never Rhai's `0 = unlimited`).
    pub fn validate(&self) -> Result<(), ScriptError> {
        let checks: [(&str, bool); 11] = [
            ("max_operations", self.max_operations > 0),
            ("max_call_levels", self.max_call_levels > 0),
            ("max_expr_depth", self.max_expr_depth > 0),
            ("max_function_expr_depth", self.max_function_expr_depth > 0),
            ("max_variables", self.max_variables > 0),
            ("max_functions", self.max_functions > 0),
            ("max_string_size", self.max_string_size > 0),
            ("max_array_size", self.max_array_size > 0),
            ("max_map_size", self.max_map_size > 0),
            ("max_source_bytes", self.max_source_bytes > 0),
            ("max_strings_interned", self.max_strings_interned > 0),
        ];

        for (field, ok) in checks {
            if !ok {
                return Err(ScriptError::new(
                    ScriptErrorCode::InvalidConfig,
                    None,
                    None,
                    format!("{field} must be > 0 (Rhai treats 0 as unlimited)"),
                ));
            }
        }

        Ok(())
    }
}
