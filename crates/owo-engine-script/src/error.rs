//! Deterministic, cross-target error types for `owo-engine-script`.

use core::fmt;
use rhai::{EvalAltResult, ParseError, ParseErrorType, Position};

/// Stable, deterministic error classification shared across native and `wasm32`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ScriptErrorCode {
    /// Invalid host configuration (e.g., a zero cap that Rhai would treat as unlimited).
    InvalidConfig,
    /// Source payload exceeded [`crate::ScriptLimits::max_source_bytes`].
    SourceTooLarge,
    /// Floating-point literal rejected under `no_float` determinism rules.
    FloatLiteralForbidden,
    /// Syntax or compilation error.
    ParseError,
    /// Script exceeded [`crate::ScriptLimits::max_operations`].
    OpLimitExceeded,
    /// Script exceeded [`crate::ScriptLimits::max_call_levels`].
    StackOverflow,
    /// Script exceeded a string, array, map, variable, or function cap.
    MemoryLimitExceeded,
    /// Checked integer arithmetic error (divide-by-zero, overflow, invalid shift).
    ArithmeticError,
    /// Value or return type did not match the requested Rust type.
    TypeMismatch,
    /// Unknown variable, property, function, or module.
    NotFound,
    /// Array, string, or bit-field index out of bounds.
    OutOfBounds,
    /// Script terminated early by progress hook or explicit `throw`/runtime error.
    RuntimeError,
    /// Script exceeded bounded command buffer capacity.
    CommandBufferOverflow,
    /// Underlying simulation driver rejected the tick (`SimError`).
    SimError,
    /// Host or unexpected internal scripting error.
    InternalError,
}

impl ScriptErrorCode {
    /// Stable machine-readable error code string.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::InvalidConfig => "SCRP_E_INVALID_CONFIG",
            Self::SourceTooLarge => "SCRP_E_SOURCE_TOO_LARGE",
            Self::FloatLiteralForbidden => "SCRP_E_FLOAT_FORBIDDEN",
            Self::ParseError => "SCRP_E_PARSE",
            Self::OpLimitExceeded => "SCRP_E_OP_LIMIT",
            Self::StackOverflow => "SCRP_E_STACK_OVERFLOW",
            Self::MemoryLimitExceeded => "SCRP_E_MEMORY_LIMIT",
            Self::ArithmeticError => "SCRP_E_ARITHMETIC",
            Self::TypeMismatch => "SCRP_E_TYPE_MISMATCH",
            Self::NotFound => "SCRP_E_NOT_FOUND",
            Self::OutOfBounds => "SCRP_E_OUT_OF_BOUNDS",
            Self::RuntimeError => "SCRP_E_RUNTIME",
            Self::CommandBufferOverflow => "SCRP_E_CMD_OVERFLOW",
            Self::SimError => "SCRP_E_SIM",
            Self::InternalError => "SCRP_E_INTERNAL",
        }
    }
}

impl fmt::Display for ScriptErrorCode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Deterministic error returned by [`crate::ScriptHost`] compilation and execution.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ScriptError {
    code: ScriptErrorCode,
    line: Option<u32>,
    column: Option<u32>,
    detail: String,
}

impl ScriptError {
    pub(crate) fn new(
        code: ScriptErrorCode,
        line: Option<u32>,
        column: Option<u32>,
        detail: impl Into<String>,
    ) -> Self {
        Self {
            code,
            line,
            column,
            detail: detail.into(),
        }
    }

    /// Returns the deterministic error code.
    #[must_use]
    pub const fn code(&self) -> ScriptErrorCode {
        self.code
    }

    /// Returns the 1-based source line where the error occurred, if known.
    #[must_use]
    pub const fn line(&self) -> Option<u32> {
        self.line
    }

    /// Returns the 1-based source column where the error occurred, if known.
    #[must_use]
    pub const fn column(&self) -> Option<u32> {
        self.column
    }

    /// Returns a human-readable diagnostic message.
    #[must_use]
    pub fn detail(&self) -> &str {
        &self.detail
    }

    pub(crate) fn from_parse_error(source: &str, err: ParseError) -> Self {
        let (line, column) = position_coords(err.position());
        let code = match err.err_type() {
            ParseErrorType::ExprTooDeep
            | ParseErrorType::TooManyFunctions
            | ParseErrorType::LiteralTooLarge(_, _) => ScriptErrorCode::MemoryLimitExceeded,
            _ if is_float_literal_at(source, err.position()) => {
                ScriptErrorCode::FloatLiteralForbidden
            }
            _ => ScriptErrorCode::ParseError,
        };
        Self::new(code, line, column, err.to_string())
    }

    pub(crate) fn from_eval_error(err: &EvalAltResult) -> Self {
        // Unwrap nested function-call frames so root sandbox aborts (op limit,
        // stack overflow, memory cap, arithmetic) keep their exact code while
        // preserving the innermost non-empty source position.
        let (root, pos) = unwrap_eval_error(err);
        let (line, column) = position_coords(pos);
        if let EvalAltResult::ErrorTerminated(token, _) = root
            && let Some(detail) = crate::command::extract_cmd_overflow_detail(token)
        {
            return Self::new(ScriptErrorCode::CommandBufferOverflow, line, column, detail);
        }
        let code = match root {
            EvalAltResult::ErrorTooManyOperations(_) => ScriptErrorCode::OpLimitExceeded,
            EvalAltResult::ErrorTerminated(token, _) if crate::host::is_op_limit_abort(token) => {
                ScriptErrorCode::OpLimitExceeded
            }
            EvalAltResult::ErrorStackOverflow(_) => ScriptErrorCode::StackOverflow,
            EvalAltResult::ErrorDataTooLarge(_, _)
            | EvalAltResult::ErrorTooManyVariables(_)
            | EvalAltResult::ErrorTooManyModules(_) => ScriptErrorCode::MemoryLimitExceeded,
            EvalAltResult::ErrorArithmetic(_, _) => ScriptErrorCode::ArithmeticError,
            EvalAltResult::ErrorMismatchDataType(_, _, _)
            | EvalAltResult::ErrorMismatchOutputType(_, _, _)
            | EvalAltResult::ErrorIndexingType(_, _)
            | EvalAltResult::ErrorFor(_) => ScriptErrorCode::TypeMismatch,
            EvalAltResult::ErrorVariableNotFound(_, _)
            | EvalAltResult::ErrorPropertyNotFound(_, _)
            | EvalAltResult::ErrorFunctionNotFound(_, _)
            | EvalAltResult::ErrorModuleNotFound(_, _) => ScriptErrorCode::NotFound,
            EvalAltResult::ErrorArrayBounds(_, _, _)
            | EvalAltResult::ErrorStringBounds(_, _, _)
            | EvalAltResult::ErrorBitFieldBounds(_, _, _)
            | EvalAltResult::ErrorIndexNotFound(_, _) => ScriptErrorCode::OutOfBounds,
            EvalAltResult::ErrorParsing(_, _) => ScriptErrorCode::ParseError,
            EvalAltResult::ErrorRuntime(_, _)
            | EvalAltResult::ErrorTerminated(_, _)
            | EvalAltResult::ErrorAssignmentToConstant(_, _)
            | EvalAltResult::ErrorNonPureMethodCallOnConstant(_, _)
            | EvalAltResult::ErrorVariableExists(_, _)
            | EvalAltResult::ErrorForbiddenVariable(_, _)
            | EvalAltResult::ErrorUnboundThis(_)
            | EvalAltResult::ErrorDotExpr(_, _)
            | EvalAltResult::ErrorDataRace(_, _) => ScriptErrorCode::RuntimeError,
            _ => ScriptErrorCode::InternalError,
        };
        Self::new(code, line, column, root.to_string())
    }
}

impl fmt::Display for ScriptError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match (self.line, self.column) {
            (Some(line), Some(col)) => {
                write!(f, "{} ({line}:{col}): {}", self.code, self.detail)
            }
            (Some(line), None) => write!(f, "{} (line {line}): {}", self.code, self.detail),
            _ => write!(f, "{}: {}", self.code, self.detail),
        }
    }
}

impl std::error::Error for ScriptError {}

fn unwrap_eval_error(mut err: &EvalAltResult) -> (&EvalAltResult, Position) {
    let mut best_pos = err.position();
    while let EvalAltResult::ErrorInFunctionCall(_, _, inner, call_pos)
    | EvalAltResult::ErrorInModule(_, inner, call_pos) = err
    {
        if !call_pos.is_none() {
            best_pos = *call_pos;
        }
        err = inner;
        if !err.position().is_none() {
            best_pos = err.position();
        }
    }
    (err, best_pos)
}

fn position_coords(pos: Position) -> (Option<u32>, Option<u32>) {
    let line = pos.line().and_then(|n| u32::try_from(n).ok());
    let col = pos.position().and_then(|n| u32::try_from(n).ok());
    (line, col)
}

/// Returns `true` if `chars[..end]` ends with a standalone integer literal
/// (not an identifier suffix like `a1`).
fn preceded_by_integer_literal(chars: &[char], end: usize) -> bool {
    if end == 0 || !chars[end - 1].is_ascii_digit() {
        return false;
    }
    let mut start = end;
    while start > 0 && (chars[start - 1].is_ascii_digit() || chars[start - 1] == '_') {
        start -= 1;
    }
    if start == 0 {
        return true;
    }
    let prev = chars[start - 1];
    !(prev.is_ascii_alphabetic() || prev == '_')
}

/// Checks whether a `no_float` parse error at `pos` landed on a float literal
/// such as `1.5`, `0.25`, `1e5`, or `1E-3` (while allowing `0..5`, `x.abs()`, and `a1.2`).
fn is_float_literal_at(source: &str, pos: Position) -> bool {
    let (Some(line_1), Some(col_1)) = (pos.line(), pos.position()) else {
        return false;
    };
    let Some(line_str) = source.lines().nth(line_1.saturating_sub(1)) else {
        return false;
    };
    let chars: Vec<char> = line_str.chars().collect();
    let idx = col_1.saturating_sub(1);
    if idx >= chars.len() {
        return false;
    }

    // Case 1: `<int>.<digit>` — Rhai reports position at the digit after `.` or at `.`.
    if chars[idx].is_ascii_digit()
        && idx >= 2
        && chars[idx - 1] == '.'
        && preceded_by_integer_literal(&chars, idx - 1)
    {
        return true;
    }
    if chars[idx] == '.'
        && idx + 1 < chars.len()
        && chars[idx + 1].is_ascii_digit()
        && preceded_by_integer_literal(&chars, idx)
    {
        return true;
    }

    // Case 2: `<int>[eE][+-]?<digit>` — Rhai tokenizes `1` then `e5` / `E`.
    if matches!(chars[idx], 'e' | 'E') && preceded_by_integer_literal(&chars, idx) {
        let next = chars.get(idx + 1).copied();
        let after = chars.get(idx + 2).copied();
        if next.is_some_and(|c| c.is_ascii_digit())
            || (matches!(next, Some('+' | '-')) && after.is_some_and(|c| c.is_ascii_digit()))
        {
            return true;
        }
    }

    false
}
