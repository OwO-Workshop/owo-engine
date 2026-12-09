//! Sandboxed deterministic Rhai (`no_float`) host runtime.

use core::fmt;
use std::cell::Cell;
use std::rc::Rc;

use rhai::packages::{Package, StandardPackage};
use rhai::{AST, Dynamic, Engine, FuncArgs, Module, Scope};

use crate::config::ScriptLimits;
use crate::error::{ScriptError, ScriptErrorCode};

/// Compiled Rhai script AST produced by [`ScriptHost::compile`].
#[derive(Clone, Debug)]
pub struct CompiledScript {
    ast: AST,
}

impl CompiledScript {
    /// Returns a read-only reference to the underlying compiled Rhai AST.
    #[must_use]
    pub const fn ast(&self) -> &AST {
        &self.ast
    }
}

/// Deterministic execution result paired with the exact Rhai op count.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EvalReport<T> {
    /// Value produced by the script or function call.
    pub value: T,
    /// Exact number of Rhai VM operations executed (identical on native and `wasm32`).
    pub ops_executed: u64,
}

/// Sandboxed Rhai (`no_float`) scripting host for native and `wasm32`.
///
/// Built from [`Engine::new_raw`] + [`StandardPackage`] with:
/// - `no_float`, `no_time`, `no_module`, and `only_i64` compiled in at the Cargo level,
/// - `BTreeMap`-backed [`crate::OrderedMap`] (`rhai::Map`),
/// - `eval` disabled and `print`/`debug` silenced to deterministic no-ops,
/// - strictly positive op, call-depth, expression-depth, and memory caps,
/// - exact deterministic `ops_executed` accounting via `on_progress`.
pub struct ScriptHost {
    engine: Engine,
    limits: ScriptLimits,
    ops_counter: Rc<Cell<u64>>,
}

impl fmt::Debug for ScriptHost {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ScriptHost")
            .field("limits", &self.limits)
            .field("last_ops_executed", &self.ops_counter.get())
            .finish()
    }
}

impl ScriptHost {
    /// Creates a new sandboxed host enforcing `limits`.
    ///
    /// Fails closed with [`ScriptErrorCode::InvalidConfig`] if any limit is `0`.
    pub fn new(limits: ScriptLimits) -> Result<Self, ScriptError> {
        limits.validate()?;

        let mut engine = Engine::new_raw();
        engine.register_global_module(StandardPackage::new().as_shared_module());

        // Eliminate host stdout/stderr divergence between native and wasm32.
        engine.on_print(|_| {});
        engine.on_debug(|_, _, _| {});

        // Block dynamic runtime source evaluation inside the sandbox.
        engine.disable_symbol("eval");

        // Enforce strictly positive execution and memory caps.
        engine.set_max_operations(limits.max_operations);
        engine.set_max_call_levels(limits.max_call_levels);
        engine.set_max_expr_depths(limits.max_expr_depth, limits.max_function_expr_depth);
        engine.set_max_variables(limits.max_variables);
        engine.set_max_functions(limits.max_functions);
        engine.set_max_string_size(limits.max_string_size);
        engine.set_max_array_size(limits.max_array_size);
        engine.set_max_map_size(limits.max_map_size);
        engine.set_max_strings_interned(limits.max_strings_interned);

        let ops_counter = Rc::new(Cell::new(0_u64));
        let counter_hook = Rc::clone(&ops_counter);
        engine.on_progress(move |ops| {
            counter_hook.set(ops);
            None
        });

        Ok(Self {
            engine,
            limits,
            ops_counter,
        })
    }

    /// Returns the active immutable [`ScriptLimits`] for this host.
    #[must_use]
    pub const fn limits(&self) -> ScriptLimits {
        self.limits
    }

    /// Registers a custom Rust type into the sandbox under `name` without
    /// exposing mutable access to sandbox limits or I/O hooks.
    pub fn register_type<T: Clone + 'static>(&mut self, name: &str) -> &mut Self {
        self.engine.register_type_with_name::<T>(name);
        self
    }

    /// Registers a pure global function module into the sandbox without
    /// exposing mutable access to sandbox limits or I/O hooks.
    pub fn register_global_module(&mut self, module: Module) -> &mut Self {
        self.engine.register_global_module(module.into());
        self
    }

    /// Compiles Rhai `source` under the host's `no_float` and depth/size caps.
    pub fn compile(&self, source: &str) -> Result<CompiledScript, ScriptError> {
        if source.len() > self.limits.max_source_bytes {
            return Err(ScriptError::new(
                ScriptErrorCode::SourceTooLarge,
                None,
                None,
                format!(
                    "script source is {} bytes, exceeding cap of {} bytes",
                    source.len(),
                    self.limits.max_source_bytes
                ),
            ));
        }

        self.engine
            .compile(source)
            .map(|ast| CompiledScript { ast })
            .map_err(|err| ScriptError::from_parse_error(source, err))
    }

    /// Evaluates a compiled script in a fresh [`Scope`], returning a typed result
    /// and the exact number of Rhai operations executed.
    pub fn eval<T: Clone + 'static>(
        &self,
        script: &CompiledScript,
    ) -> Result<EvalReport<T>, ScriptError> {
        let mut scope = Scope::new();
        self.eval_with_scope(&mut scope, script)
    }

    /// Evaluates a compiled script in a fresh [`Scope`], returning a [`Dynamic`]
    /// result and the exact number of Rhai operations executed.
    pub fn eval_dynamic(
        &self,
        script: &CompiledScript,
    ) -> Result<EvalReport<Dynamic>, ScriptError> {
        let mut scope = Scope::new();
        self.eval_dynamic_with_scope(&mut scope, script)
    }

    /// Evaluates a compiled script against `scope`, returning a typed result
    /// and the exact number of Rhai operations executed.
    pub fn eval_with_scope<T: Clone + 'static>(
        &self,
        scope: &mut Scope<'_>,
        script: &CompiledScript,
    ) -> Result<EvalReport<T>, ScriptError> {
        self.ops_counter.set(0);
        let raw = self
            .engine
            .eval_ast_with_scope::<Dynamic>(scope, &script.ast)
            .map_err(|err| ScriptError::from_eval_error(&err))?;
        self.validate_post_eval(&raw, scope)?;
        let value = raw.try_cast::<T>().ok_or_else(|| {
            ScriptError::new(
                ScriptErrorCode::TypeMismatch,
                None,
                None,
                "script return type did not match requested Rust type",
            )
        })?;
        Ok(EvalReport {
            value,
            ops_executed: self.ops_counter.get(),
        })
    }

    /// Evaluates a compiled script against `scope`, returning a [`Dynamic`]
    /// result and the exact number of Rhai operations executed.
    pub fn eval_dynamic_with_scope(
        &self,
        scope: &mut Scope<'_>,
        script: &CompiledScript,
    ) -> Result<EvalReport<Dynamic>, ScriptError> {
        self.eval_with_scope::<Dynamic>(scope, script)
    }

    /// Invokes a named script function on `script` with `args`, returning a
    /// typed result and the exact number of Rhai operations executed.
    pub fn call_fn<T: Clone + 'static>(
        &self,
        scope: &mut Scope<'_>,
        script: &CompiledScript,
        fn_name: &str,
        args: impl FuncArgs,
    ) -> Result<EvalReport<T>, ScriptError> {
        self.ops_counter.set(0);
        let raw = self
            .engine
            .call_fn::<Dynamic>(scope, &script.ast, fn_name, args)
            .map_err(|err| ScriptError::from_eval_error(&err))?;
        self.validate_post_eval(&raw, scope)?;
        let value = raw.try_cast::<T>().ok_or_else(|| {
            ScriptError::new(
                ScriptErrorCode::TypeMismatch,
                None,
                None,
                "function return type did not match requested Rust type",
            )
        })?;
        Ok(EvalReport {
            value,
            ops_executed: self.ops_counter.get(),
        })
    }

    /// Enforces collection and string size caps on the return value and every
    /// binding in `scope`, closing Rhai's in-place map-index insertion bypass
    /// (`m["k"] = v` does not re-check `max_map_size` in Rhai 1.27).
    fn validate_post_eval(&self, result: &Dynamic, scope: &Scope<'_>) -> Result<(), ScriptError> {
        self.validate_dynamic(result, 0)?;
        for (_, _, value) in scope.iter_raw() {
            self.validate_dynamic(value, 0)?;
        }
        Ok(())
    }

    fn validate_dynamic(&self, value: &Dynamic, depth: usize) -> Result<(), ScriptError> {
        if depth > self.limits.max_expr_depth {
            return Err(ScriptError::new(
                ScriptErrorCode::MemoryLimitExceeded,
                None,
                None,
                "nested value depth exceeded max_expr_depth",
            ));
        }

        if let Some(s) = value.read_lock::<rhai::ImmutableString>() {
            if s.len() > self.limits.max_string_size {
                return Err(ScriptError::new(
                    ScriptErrorCode::MemoryLimitExceeded,
                    None,
                    None,
                    format!(
                        "string length {} exceeded max_string_size {}",
                        s.len(),
                        self.limits.max_string_size
                    ),
                ));
            }
            return Ok(());
        }

        if let Some(arr) = value.read_lock::<rhai::Array>() {
            if arr.len() > self.limits.max_array_size {
                return Err(ScriptError::new(
                    ScriptErrorCode::MemoryLimitExceeded,
                    None,
                    None,
                    format!(
                        "array length {} exceeded max_array_size {}",
                        arr.len(),
                        self.limits.max_array_size
                    ),
                ));
            }
            for item in arr.iter() {
                self.validate_dynamic(item, depth + 1)?;
            }
            return Ok(());
        }

        if let Some(map) = value.read_lock::<rhai::Map>() {
            if map.len() > self.limits.max_map_size {
                return Err(ScriptError::new(
                    ScriptErrorCode::MemoryLimitExceeded,
                    None,
                    None,
                    format!(
                        "map size {} exceeded max_map_size {}",
                        map.len(),
                        self.limits.max_map_size
                    ),
                ));
            }
            for item in map.values() {
                self.validate_dynamic(item, depth + 1)?;
            }
            return Ok(());
        }

        if let Some(blob) = value.read_lock::<rhai::Blob>()
            && blob.len() > self.limits.max_array_size
        {
            return Err(ScriptError::new(
                ScriptErrorCode::MemoryLimitExceeded,
                None,
                None,
                format!(
                    "blob length {} exceeded max_array_size {}",
                    blob.len(),
                    self.limits.max_array_size
                ),
            ));
        }

        Ok(())
    }
}
