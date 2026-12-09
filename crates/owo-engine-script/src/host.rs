//! Sandboxed deterministic Rhai (`no_float`) host runtime.

use core::fmt;
use std::cell::Cell;
use std::rc::Rc;

use rhai::packages::{Package, StandardPackage};
use rhai::{AST, Dynamic, Engine, FnPtr, FuncArgs, Module, Scope};

use crate::config::ScriptLimits;
use crate::error::{ScriptError, ScriptErrorCode};

/// Compiled Rhai script AST produced by [`ScriptHost::compile`].
#[derive(Clone, Debug)]
pub struct CompiledScript {
    ast: AST,
    source_hash: [u8; 32],
}

impl CompiledScript {
    /// Returns the `blake3` digest of the exact source bytes compiled into this AST.
    #[must_use]
    pub const fn source_hash(&self) -> [u8; 32] {
        self.source_hash
    }

    /// Returns `true` if the compiled script defines a function named `name`
    /// (intentionally ignoring arity so wrong-arity lifecycle hooks fail closed
    /// with [`ScriptErrorCode::NotFound`] rather than being silently skipped).
    #[must_use]
    pub fn has_fn(&self, name: &str) -> bool {
        self.ast.iter_functions().any(|f| f.name == name)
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

/// Cumulative container/string totals tracked across a recursive post-eval walk.
#[derive(Default)]
struct SizeTotals {
    arrays: usize,
    maps: usize,
    strings: usize,
}

/// Internal sentinel token returned from `on_progress` when cumulative VM ops
/// (including nested `FnPtr::call_within_context` callbacks) exceed `max_operations`.
#[derive(Clone, Debug)]
struct OpLimitAbort;

pub(crate) fn is_op_limit_abort(token: &Dynamic) -> bool {
    token.is::<OpLimitAbort>()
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
    prev_ops: Rc<Cell<u64>>,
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
        crate::math_bindings::register_math_types(&mut engine);
        crate::map_helpers::register_ordered_map_helpers(&mut engine);
        crate::rng::register_substream_rng(&mut engine);
        crate::query::register_query_view(&mut engine);
        crate::command::register_command_buffer(&mut engine);

        // Eliminate host stdout/stderr divergence between native and wasm32.
        engine.on_print(|_| {});
        engine.on_debug(|_, _, _| {});

        // Block dynamic runtime source evaluation inside the sandbox.
        engine.disable_symbol("eval");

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
        let prev_ops = Rc::new(Cell::new(0_u64));
        let counter_hook = Rc::clone(&ops_counter);
        let prev_hook = Rc::clone(&prev_ops);
        let max_ops = limits.max_operations;
        // Count cumulatively across `FnPtr::call_within_context` frames because
        // Rhai clones `GlobalRuntimeState` per callback and resets `num_operations`
        // on return.
        engine.on_progress(move |ops| {
            let prev = prev_hook.get();
            let delta = if ops > prev {
                ops - prev
            } else if ops < prev {
                // Returned from a callback frame to a parent/sibling with a lower
                // `num_operations`; count the op that just triggered `on_progress`.
                1
            } else {
                0
            };
            prev_hook.set(ops);
            let total = counter_hook.get().saturating_add(delta);
            counter_hook.set(total);
            if total > max_ops {
                Some(Dynamic::from(OpLimitAbort))
            } else {
                None
            }
        });

        Ok(Self {
            engine,
            limits,
            ops_counter,
            prev_ops,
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

        let source_hash = *blake3::hash(source.as_bytes()).as_bytes();
        self.engine
            .compile(source)
            .map(|ast| CompiledScript { ast, source_hash })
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
        self.eval::<Dynamic>(script)
    }

    /// Evaluates a compiled script against `scope`, returning a typed result
    /// and the exact number of Rhai operations executed.
    ///
    /// Mutations to `scope` are committed only if evaluation and post-eval
    /// memory cap validation succeed.
    pub fn eval_with_scope<T: Clone + 'static>(
        &self,
        scope: &mut Scope<'_>,
        script: &CompiledScript,
    ) -> Result<EvalReport<T>, ScriptError> {
        self.ops_counter.set(0);
        self.prev_ops.set(0);
        let mut working = scope.clone();
        let raw = self
            .engine
            .eval_ast_with_scope::<Dynamic>(&mut working, &script.ast)
            .map_err(|err| ScriptError::from_eval_error(&err))?;
        self.finish_eval(
            scope,
            working,
            raw,
            "script return type did not match requested Rust type",
        )
    }

    /// Invokes a named script function on `script` with `args`, returning a
    /// typed result and the exact number of Rhai operations executed.
    ///
    /// Mutations to `scope` are committed only if the call and post-eval
    /// memory cap validation succeed.
    pub fn call_fn<T: Clone + 'static>(
        &self,
        scope: &mut Scope<'_>,
        script: &CompiledScript,
        fn_name: &str,
        args: impl FuncArgs,
    ) -> Result<EvalReport<T>, ScriptError> {
        self.ops_counter.set(0);
        self.prev_ops.set(0);
        let mut working = scope.clone();
        let raw = self
            .engine
            .call_fn::<Dynamic>(&mut working, &script.ast, fn_name, args)
            .map_err(|err| ScriptError::from_eval_error(&err))?;
        self.finish_eval(
            scope,
            working,
            raw,
            "function return type did not match requested Rust type",
        )
    }

    fn finish_eval<'a, T: Clone + 'static>(
        &self,
        scope: &mut Scope<'a>,
        working: Scope<'a>,
        raw: Dynamic,
        mismatch_msg: &'static str,
    ) -> Result<EvalReport<T>, ScriptError> {
        self.validate_post_eval(&raw, &working)?;
        let value = raw.try_cast::<T>().ok_or_else(|| {
            ScriptError::new(ScriptErrorCode::TypeMismatch, None, None, mismatch_msg)
        })?;
        *scope = working;
        Ok(EvalReport {
            value,
            ops_executed: self.ops_counter.get(),
        })
    }

    // shortcut: Rhai 1.27 `m[k] = v` skips mid-eval `check_data_size` on the
    // parent map (bounded during execution by `max_operations`); this post-eval
    // walk enforces cumulative caps on `result`, `scope`, and closure captures.
    // Upgrade when upstream Rhai checks parent map size on index-set.
    fn validate_post_eval(&self, result: &Dynamic, scope: &Scope<'_>) -> Result<(), ScriptError> {
        let mut totals = SizeTotals::default();
        self.validate_dynamic(result, 0, &mut totals)?;
        for (_, _, value) in scope.iter_raw() {
            let mut binding_totals = SizeTotals::default();
            self.validate_dynamic(value, 0, &mut binding_totals)?;
        }
        Ok(())
    }

    fn validate_dynamic(
        &self,
        value: &Dynamic,
        depth: usize,
        totals: &mut SizeTotals,
    ) -> Result<(), ScriptError> {
        if depth > self.limits.max_expr_depth {
            return Err(memory_limit("nested value depth exceeded max_expr_depth"));
        }

        // Prevent scripts from persisting transient hook handles (`ScriptQueryView`
        // or `CommandBuffer`) in scope or return values across ticks.
        if value.is::<crate::query::ScriptQueryView>() || value.is::<crate::command::CommandSink>()
        {
            return Err(ScriptError::new(
                ScriptErrorCode::RuntimeError,
                None,
                None,
                "transient ScriptQueryView and CommandBuffer handles cannot be retained across hooks",
            ));
        }

        if let Some(s) = value.read_lock::<rhai::ImmutableString>() {
            totals.strings = totals.strings.saturating_add(s.len());
            if totals.strings > self.limits.max_string_size {
                return Err(memory_limit(format!(
                    "cumulative string length {} exceeded max_string_size {}",
                    totals.strings, self.limits.max_string_size
                )));
            }
            return Ok(());
        }

        if let Some(arr) = value.read_lock::<rhai::Array>() {
            totals.arrays = totals.arrays.saturating_add(arr.len());
            if totals.arrays > self.limits.max_array_size {
                return Err(memory_limit(format!(
                    "cumulative array size {} exceeded max_array_size {}",
                    totals.arrays, self.limits.max_array_size
                )));
            }
            for item in arr.iter() {
                self.validate_dynamic(item, depth + 1, totals)?;
            }
            return Ok(());
        }

        if let Some(map) = value.read_lock::<rhai::Map>() {
            totals.maps = totals.maps.saturating_add(map.len());
            if totals.maps > self.limits.max_map_size {
                return Err(memory_limit(format!(
                    "cumulative map size {} exceeded max_map_size {}",
                    totals.maps, self.limits.max_map_size
                )));
            }
            for item in map.values() {
                self.validate_dynamic(item, depth + 1, totals)?;
            }
            return Ok(());
        }

        if let Some(blob) = value.read_lock::<rhai::Blob>() {
            totals.arrays = totals.arrays.saturating_add(blob.len());
            if totals.arrays > self.limits.max_array_size {
                return Err(memory_limit(format!(
                    "cumulative blob/array size {} exceeded max_array_size {}",
                    totals.arrays, self.limits.max_array_size
                )));
            }
            return Ok(());
        }

        if let Some(fn_ptr) = value.read_lock::<FnPtr>() {
            for captured in fn_ptr.curry() {
                self.validate_dynamic(captured, depth + 1, totals)?;
            }
        }

        Ok(())
    }
}

fn memory_limit(detail: impl Into<String>) -> ScriptError {
    ScriptError::new(ScriptErrorCode::MemoryLimitExceeded, None, None, detail)
}
