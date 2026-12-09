//! 3-Layer Cake lifecycle runtime, atomic rollback, and [`SimDriver`] bridge.
//!
//! Dispatches lifecycle hooks (`on_init`, `on_tick`, `on_trigger`,
//! `on_checkpoint`, `on_input`) across registered scripts in canonical
//! [`ScriptId`] order, staging scopes and commands inside an atomic
//! transaction. Under [`FaultPolicy::FailTick`], any mid-tick script fault or
//! command buffer overflow rolls back all pending commands and working scopes,
//! leaving [`World`] untouched. Under [`FaultPolicy::Quarantine`], only the
//! faulting script's commands and working scope are discarded and it is
//! deterministically quarantined while healthy scripts continue.

use std::cell::Cell;
use std::collections::{BTreeMap, BTreeSet};
use std::rc::Rc;

use owo_engine_sim::{SimDriver, TickReceipt, World};
use rhai::{Dynamic, Scope};

use crate::OrderedMap;
use crate::command::{CommandBatch, CommandBufferLimits, CommandSink, ScriptId, StampedCommand};
use crate::config::ScriptLimits;
use crate::error::{ScriptError, ScriptErrorCode};
use crate::host::{CompiledScript, ScriptHost};
use crate::hot_reload::{
    AstCache, AstCacheStats, FaultPolicy, ReloadApplied, ReloadDiagnostic, ReloadStageOutcome,
    ScriptFault, ScriptHealth,
};
use crate::query::{ScriptQueryView, ScriptQueryViewBuilder};

/// Lifecycle hooks supported by Layer 3 Rhai scripts.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum LifecycleHook {
    /// `fn on_init(query, cmds)` — called once on world/session initialization.
    OnInit,
    /// `fn on_tick(query, cmds)` — called once per simulation tick.
    OnTick,
    /// `fn on_trigger(query, event, cmds)` — called when a trigger fires.
    OnTrigger,
    /// `fn on_checkpoint(query, checkpoint, cmds)` — called on checkpoint events.
    OnCheckpoint,
    /// `fn on_input(query, input, cmds)` — called with deterministic tick input.
    OnInput,
}

impl LifecycleHook {
    /// Exact Rhai function name for this lifecycle hook.
    #[must_use]
    pub const fn fn_name(self) -> &'static str {
        match self {
            Self::OnInit => "on_init",
            Self::OnTick => "on_tick",
            Self::OnTrigger => "on_trigger",
            Self::OnCheckpoint => "on_checkpoint",
            Self::OnInput => "on_input",
        }
    }
}

/// Typed invocation of a [`LifecycleHook`] with any event payload.
#[derive(Clone, Debug)]
pub enum HookInvocation {
    /// Dispatches `on_init(query, cmds)`.
    Init,
    /// Dispatches `on_tick(query, cmds)`.
    Tick,
    /// Dispatches `on_trigger(query, event, cmds)`.
    Trigger(OrderedMap),
    /// Dispatches `on_checkpoint(query, checkpoint, cmds)`.
    Checkpoint(OrderedMap),
    /// Dispatches `on_input(query, input, cmds)`.
    Input(OrderedMap),
}

impl HookInvocation {
    /// Returns the [`LifecycleHook`] variant targeted by this invocation.
    #[must_use]
    pub const fn hook(&self) -> LifecycleHook {
        match self {
            Self::Init => LifecycleHook::OnInit,
            Self::Tick => LifecycleHook::OnTick,
            Self::Trigger(_) => LifecycleHook::OnTrigger,
            Self::Checkpoint(_) => LifecycleHook::OnCheckpoint,
            Self::Input(_) => LifecycleHook::OnInput,
        }
    }
}

/// Deterministic summary returned after an atomic hook dispatch succeeds.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HookReport {
    /// Hook that was dispatched.
    pub hook: LifecycleHook,
    /// Canonically ordered `(script_id, emit_seq)` commands emitted by all scripts.
    pub commands: CommandBatch,
    /// Total Rhai VM operations executed across all participating scripts.
    pub total_ops: u64,
    /// Number of registered scripts that defined and executed this hook.
    pub scripts_executed: usize,
}

/// Generic `World::Input` wrapper pairing Layer 2's native input with a
/// finalized, canonically ordered [`CommandBatch`] from Layer 3 scripts.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ScriptedInput<I> {
    /// Native deterministic input for the tick.
    pub input: I,
    /// Finalized script commands in canonical `(script_id, emit_seq)` order.
    pub commands: CommandBatch,
}

/// Receipt emitted after [`ScriptRuntime::step_driver`] commits a full tick.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ScriptedTickReceipt {
    /// Underlying [`SimDriver`] tick receipt (`tick`, `state_hash`, `chain_hash`).
    pub tick_receipt: TickReceipt,
    /// Number of script commands committed into the tick.
    pub commands_emitted: usize,
    /// Cumulative Rhai VM operations executed across all hooks in the tick.
    pub total_ops: u64,
}

struct ScriptSlot {
    compiled: CompiledScript,
    scope: Scope<'static>,
    health: ScriptHealth,
}

struct PendingSwap {
    compiled: CompiledScript,
    scope: Scope<'static>,
    cache_hit: bool,
}

struct StagedDispatch {
    working_scopes: BTreeMap<ScriptId, Scope<'static>>,
    commands: CommandBatch,
    total_ops: u64,
    scripts_executed: usize,
    faults: Vec<ScriptFault>,
}

/// Multi-script deterministic lifecycle runtime with atomic command-buffer
/// rollback, `blake3`-keyed AST cache, between-tick hot-reload, deterministic
/// fault quarantine, and [`SimDriver`] integration.
pub struct ScriptRuntime {
    host: ScriptHost,
    cmd_limits: CommandBufferLimits,
    ast_cache: AstCache,
    fault_policy: FaultPolicy,
    scripts: BTreeMap<ScriptId, ScriptSlot>,
    pending_swaps: BTreeMap<ScriptId, PendingSwap>,
    last_tick_faults: Vec<ScriptFault>,
}

impl ScriptRuntime {
    /// Constructs a new [`ScriptRuntime`] enforcing `script_limits` and `cmd_limits`.
    ///
    /// Defaults to [`FaultPolicy::FailTick`] and [`crate::DEFAULT_AST_CACHE_CAPACITY`].
    /// Fails closed with [`ScriptErrorCode::InvalidConfig`] if any limit is invalid.
    pub fn new(
        script_limits: ScriptLimits,
        cmd_limits: CommandBufferLimits,
    ) -> Result<Self, ScriptError> {
        cmd_limits.validate()?;
        let host = ScriptHost::new(script_limits)?;
        Ok(Self {
            host,
            cmd_limits,
            ast_cache: AstCache::with_default_capacity(),
            fault_policy: FaultPolicy::FailTick,
            scripts: BTreeMap::new(),
            pending_swaps: BTreeMap::new(),
            last_tick_faults: Vec::new(),
        })
    }

    /// Configures the runtime's [`FaultPolicy`] in builder style.
    #[must_use]
    pub const fn with_fault_policy(mut self, policy: FaultPolicy) -> Self {
        self.fault_policy = policy;
        self
    }

    /// Configures the capacity of the internal `blake3`-keyed [`AstCache`].
    ///
    /// Fails closed with [`ScriptErrorCode::InvalidConfig`] if `max_entries == 0`.
    pub fn with_ast_cache_capacity(mut self, max_entries: usize) -> Result<Self, ScriptError> {
        self.ast_cache = AstCache::new(max_entries)?;
        Ok(self)
    }

    /// Returns deterministic telemetry for the internal `blake3`-keyed [`AstCache`].
    #[must_use]
    pub fn ast_cache_stats(&self) -> AstCacheStats {
        self.ast_cache.stats()
    }

    /// Read-only access to the underlying [`ScriptHost`].
    #[must_use]
    pub const fn host(&self) -> &ScriptHost {
        &self.host
    }

    /// Mutable access to the underlying [`ScriptHost`] for safe Layer 2
    /// type/module registration.
    pub fn host_mut(&mut self) -> &mut ScriptHost {
        &mut self.host
    }

    /// Active immutable [`CommandBufferLimits`].
    #[must_use]
    pub const fn command_limits(&self) -> CommandBufferLimits {
        self.cmd_limits
    }

    /// Compiles `source` (via the internal `blake3` [`AstCache`]), initializes
    /// its top-level scope under sandbox caps, and registers it under `id`.
    ///
    /// Rejects duplicate `id` with [`ScriptErrorCode::InvalidConfig`].
    pub fn register_script(&mut self, id: ScriptId, source: &str) -> Result<(), ScriptError> {
        if self.scripts.contains_key(&id) {
            return Err(ScriptError::new(
                ScriptErrorCode::InvalidConfig,
                None,
                None,
                format!("duplicate script_id '{id}'"),
            ));
        }
        let lookup = self.ast_cache.compile_or_get(&self.host, source)?;
        let mut scope = Scope::new();
        let _ = self
            .host
            .eval_with_scope::<Dynamic>(&mut scope, &lookup.compiled)?;
        self.scripts.insert(
            id,
            ScriptSlot {
                compiled: lookup.compiled,
                scope,
                health: ScriptHealth::Active,
            },
        );
        Ok(())
    }

    /// Removes the script registered under `id` (and any pending swap for it),
    /// returning `true` if present.
    pub fn unregister_script(&mut self, id: &ScriptId) -> bool {
        self.pending_swaps.remove(id);
        self.scripts.remove(id).is_some()
    }

    /// Returns the active `blake3` source hash for `id`, if registered.
    #[must_use]
    pub fn script_hash(&self, id: &ScriptId) -> Option<[u8; 32]> {
        self.scripts.get(id).map(|slot| slot.compiled.source_hash())
    }

    /// Returns the current [`ScriptHealth`] for `id`, if registered.
    #[must_use]
    pub fn script_health(&self, id: &ScriptId) -> Option<&ScriptHealth> {
        self.scripts.get(id).map(|slot| &slot.health)
    }

    /// Returns all currently quarantined [`ScriptId`]s in canonical order.
    #[must_use]
    pub fn quarantined_scripts(&self) -> Vec<&ScriptId> {
        self.scripts
            .iter()
            .filter_map(|(id, slot)| slot.health.is_quarantined().then_some(id))
            .collect()
    }

    /// Returns the structured [`ScriptFault`]s recorded during the most recent
    /// committed hook dispatch or simulation tick.
    #[must_use]
    pub fn last_tick_faults(&self) -> &[ScriptFault] {
        &self.last_tick_faults
    }

    /// Clears quarantine on `id`, transitioning it back to [`ScriptHealth::Active`].
    ///
    /// Returns `true` if `id` was previously quarantined.
    pub fn unquarantine(&mut self, id: &ScriptId) -> bool {
        if let Some(slot) = self.scripts.get_mut(id)
            && slot.health.is_quarantined()
        {
            slot.health = ScriptHealth::Active;
            return true;
        }
        false
    }

    /// Compiles (via the internal `blake3` [`AstCache`]) and validates a
    /// hot-reload candidate for an already-registered `id` without mutating the
    /// active script slot.
    ///
    /// - Returns `Err(NotFound)` if `id` is not registered.
    /// - On syntax, float, size, or top-level eval error, preserves the
    ///   last-known-good AST and scope, clears any unapplied pending swap for
    ///   `id`, and returns [`ReloadStageOutcome::RejectedPreservedLkg`].
    /// - On success, queues the new AST and initialized scope for atomic
    ///   between-tick activation via [`ScriptRuntime::apply_pending_swaps`].
    pub fn stage_reload(
        &mut self,
        id: ScriptId,
        source: &str,
    ) -> Result<ReloadStageOutcome, ScriptError> {
        let Some(slot) = self.scripts.get(&id) else {
            return Err(ScriptError::new(
                ScriptErrorCode::NotFound,
                None,
                None,
                format!("cannot hot-reload unregistered script_id '{id}'"),
            ));
        };

        let max_bytes = self.host.limits().max_source_bytes;
        if source.len() > max_bytes {
            self.pending_swaps.remove(&id);
            return Ok(ReloadStageOutcome::RejectedPreservedLkg(ReloadDiagnostic {
                script_id: id,
                source_hash: [0; 32],
                error: ScriptError::new(
                    ScriptErrorCode::SourceTooLarge,
                    None,
                    None,
                    format!(
                        "script source is {} bytes, exceeding cap of {max_bytes} bytes",
                        source.len()
                    ),
                ),
            }));
        }

        let source_hash = *blake3::hash(source.as_bytes()).as_bytes();
        if source_hash == slot.compiled.source_hash() {
            self.pending_swaps.remove(&id);
            return Ok(ReloadStageOutcome::Unchanged {
                script_id: id,
                source_hash,
                still_quarantined: slot.health.is_quarantined(),
            });
        }

        let lookup = match self.ast_cache.compile_or_get(&self.host, source) {
            Ok(l) => l,
            Err(error) => {
                self.pending_swaps.remove(&id);
                return Ok(ReloadStageOutcome::RejectedPreservedLkg(ReloadDiagnostic {
                    script_id: id,
                    source_hash,
                    error,
                }));
            }
        };

        let mut scope = Scope::new();
        if let Err(error) = self
            .host
            .eval_with_scope::<Dynamic>(&mut scope, &lookup.compiled)
        {
            self.pending_swaps.remove(&id);
            return Ok(ReloadStageOutcome::RejectedPreservedLkg(ReloadDiagnostic {
                script_id: id,
                source_hash,
                error,
            }));
        }

        self.pending_swaps.insert(
            id.clone(),
            PendingSwap {
                compiled: lookup.compiled,
                scope,
                cache_hit: lookup.cache_hit,
            },
        );

        Ok(ReloadStageOutcome::Staged {
            script_id: id,
            source_hash,
            cache_hit: lookup.cache_hit,
        })
    }

    /// Number of staged hot-reload swaps waiting for the next tick boundary.
    #[must_use]
    pub fn pending_swap_count(&self) -> usize {
        self.pending_swaps.len()
    }

    pub(crate) fn clear_pending_swap(&mut self, id: &ScriptId) {
        self.pending_swaps.remove(id);
    }

    /// Atomically swaps all staged hot-reloads into active script slots in
    /// canonical [`ScriptId`] order.
    ///
    /// Must be called strictly between simulation ticks. Swapping in a new
    /// valid AST automatically clears any prior quarantine state on that script.
    pub fn apply_pending_swaps(&mut self) -> Vec<ReloadApplied> {
        let swaps = std::mem::take(&mut self.pending_swaps);
        let mut applied = Vec::with_capacity(swaps.len());
        for (script_id, swap) in swaps {
            if let Some(slot) = self.scripts.get_mut(&script_id) {
                let previous_hash = slot.compiled.source_hash();
                let new_hash = swap.compiled.source_hash();
                let unquarantined = slot.health.is_quarantined();
                slot.compiled = swap.compiled;
                slot.scope = swap.scope;
                slot.health = ScriptHealth::Active;
                applied.push(ReloadApplied {
                    script_id,
                    previous_hash,
                    new_hash,
                    cache_hit: swap.cache_hit,
                    unquarantined,
                });
            }
        }
        applied
    }

    /// Number of currently registered scripts.
    #[must_use]
    pub fn script_count(&self) -> usize {
        self.scripts.len()
    }

    /// Iterates registered [`ScriptId`]s in canonical lexicographical order.
    pub fn script_ids(&self) -> impl Iterator<Item = &ScriptId> {
        self.scripts.keys()
    }

    pub(crate) fn script_has_fn(&self, id: &ScriptId, fn_name: &str) -> bool {
        self.scripts
            .get(id)
            .is_some_and(|slot| slot.compiled.has_fn(fn_name))
    }

    /// Dispatches a single [`HookInvocation`] atomically across all registered
    /// scripts in canonical `ScriptId` order.
    ///
    /// Scripts that do not define the hook function are skipped (wrong-arity
    /// functions with the hook's name fail closed with [`ScriptErrorCode::NotFound`]).
    /// Under [`FaultPolicy::FailTick`], if any script faults or overflows the
    /// command buffer, all staged commands and scope changes are rolled back
    /// atomically and `Err(ScriptError)` is returned. Under
    /// [`FaultPolicy::Quarantine`], only the faulting script's commands and
    /// scope are discarded and it is deterministically quarantined.
    pub fn dispatch_hook(
        &mut self,
        invocation: &HookInvocation,
        query: &ScriptQueryView,
    ) -> Result<HookReport, ScriptError> {
        let staged = self.stage_hooks(core::slice::from_ref(invocation), query)?;
        self.commit_staged(staged.working_scopes, staged.faults);
        Ok(HookReport {
            hook: invocation.hook(),
            commands: staged.commands,
            total_ops: staged.total_ops,
            scripts_executed: staged.scripts_executed,
        })
    }

    /// Dispatches a sequence of [`HookInvocation`]s inside a single atomic
    /// transaction sharing `max_commands_per_tick` and monotonic per-script
    /// `emit_seq` numbering.
    ///
    /// If any hook or script faults under [`FaultPolicy::FailTick`], all
    /// pending commands and working scopes across the entire transaction are
    /// discarded atomically. Under [`FaultPolicy::Quarantine`], only the
    /// faulting script's commands and scope are discarded and it is quarantined.
    pub fn dispatch_hooks(
        &mut self,
        invocations: &[HookInvocation],
        query: &ScriptQueryView,
    ) -> Result<(CommandBatch, u64), ScriptError> {
        let staged = self.stage_hooks(invocations, query)?;
        self.commit_staged(staged.working_scopes, staged.faults);
        Ok((staged.commands, staged.total_ops))
    }

    /// Executes `invocations` against an immutable [`ScriptQueryView`] built
    /// from `driver`, then commits the resulting canonical [`CommandBatch`]
    /// into `driver.try_tick()`.
    ///
    /// Guarantees end-to-end atomicity:
    /// - Under [`FaultPolicy::FailTick`], if any script faults or overflows
    ///   the command buffer, `driver` (`World`, `tick_count`, `state_hash`,
    ///   `chain_hash`) and all script scopes remain completely untouched.
    /// - Under [`FaultPolicy::Quarantine`], a faulting script's commands and
    ///   scope are discarded and it is quarantined while healthy scripts commit.
    /// - If `driver.try_tick()` rejects the tick (`SimError`), `SimDriver`
    ///   rolls back `World` and staged script scopes are discarded without
    ///   committing. (Note: `driver`'s pending input was set for the attempted
    ///   tick; callers retrying a raw `driver.try_tick()` should call
    ///   `driver.set_input` first.)
    pub fn step_driver<W, I>(
        &mut self,
        driver: &mut SimDriver<W>,
        input: I,
        invocations: &[HookInvocation],
        build_query: impl FnOnce(&W, &mut ScriptQueryViewBuilder),
    ) -> Result<ScriptedTickReceipt, ScriptError>
    where
        W: World<Input = ScriptedInput<I>>,
    {
        let query = ScriptQueryView::from_driver(driver, build_query);
        let staged = self.stage_hooks(invocations, &query)?;
        let commands_emitted = staged.commands.len();
        driver.set_input(ScriptedInput {
            input,
            commands: staged.commands,
        });

        match driver.try_tick() {
            Ok(tick_receipt) => {
                self.commit_staged(staged.working_scopes, staged.faults);
                Ok(ScriptedTickReceipt {
                    tick_receipt,
                    commands_emitted,
                    total_ops: staged.total_ops,
                })
            }
            Err(sim_err) => Err(ScriptError::new(
                ScriptErrorCode::SimError,
                None,
                None,
                sim_err.to_string(),
            )),
        }
    }

    fn commit_staged(
        &mut self,
        working_scopes: BTreeMap<ScriptId, Scope<'static>>,
        faults: Vec<ScriptFault>,
    ) {
        for (id, scope) in working_scopes {
            if let Some(slot) = self.scripts.get_mut(&id) {
                slot.scope = scope;
            }
        }
        for fault in &faults {
            if let Some(slot) = self.scripts.get_mut(&fault.script_id) {
                slot.health = ScriptHealth::Quarantined(fault.clone());
            }
        }
        self.last_tick_faults = faults;
    }

    fn stage_hooks(
        &self,
        invocations: &[HookInvocation],
        query: &ScriptQueryView,
    ) -> Result<StagedDispatch, ScriptError> {
        let mut working_scopes: BTreeMap<ScriptId, Scope<'static>> = self
            .scripts
            .iter()
            .map(|(id, slot)| (id.clone(), slot.scope.clone()))
            .collect();
        let mut next_seq_by_script: BTreeMap<ScriptId, u32> = BTreeMap::new();
        let tick_emitted = Rc::new(Cell::new(0_usize));
        let mut staged_commands: Vec<StampedCommand> = Vec::new();
        let mut staged_faults: Vec<ScriptFault> = Vec::new();
        let mut quarantined_this_tick: BTreeSet<ScriptId> = BTreeSet::new();
        let mut total_ops: u64 = 0;
        let mut scripts_executed: usize = 0;

        for invocation in invocations {
            let fn_name = invocation.hook().fn_name();
            for (script_id, slot) in &self.scripts {
                if slot.health.is_quarantined()
                    || quarantined_this_tick.contains(script_id)
                    || !slot.compiled.has_fn(fn_name)
                {
                    continue;
                }

                let start_seq = next_seq_by_script.get(script_id).copied().unwrap_or(0);
                let sink = CommandSink::new(
                    script_id.clone(),
                    start_seq,
                    self.cmd_limits,
                    Rc::clone(&tick_emitted),
                );

                let scope = working_scopes
                    .get_mut(script_id)
                    .expect("working_scopes mirrors self.scripts");

                let call_result = match invocation {
                    HookInvocation::Init | HookInvocation::Tick => self.host.call_fn::<Dynamic>(
                        scope,
                        &slot.compiled,
                        fn_name,
                        (query.clone(), sink.clone()),
                    ),
                    HookInvocation::Trigger(payload)
                    | HookInvocation::Checkpoint(payload)
                    | HookInvocation::Input(payload) => self.host.call_fn::<Dynamic>(
                        scope,
                        &slot.compiled,
                        fn_name,
                        (query.clone(), payload.clone(), sink.clone()),
                    ),
                };

                match call_result {
                    Ok(report) => {
                        let (mut cmds, next_seq) = sink.close_and_take();
                        next_seq_by_script.insert(script_id.clone(), next_seq);
                        staged_commands.append(&mut cmds);
                        total_ops = total_ops.saturating_add(report.ops_executed);
                        scripts_executed = scripts_executed.saturating_add(1);
                    }
                    Err(err) => {
                        sink.close_and_discard();
                        match self.fault_policy {
                            FaultPolicy::FailTick => {
                                // Atomic rollback: drop all staged commands and
                                // working scopes without touching self.scripts.
                                return Err(err);
                            }
                            FaultPolicy::Quarantine => {
                                // Discard any commands this script emitted in earlier
                                // hooks of the same tick and refund tick_emitted.
                                let before = staged_commands.len();
                                staged_commands.retain(|c| c.script_id != *script_id);
                                let prior_dropped = before.saturating_sub(staged_commands.len());
                                tick_emitted.set(tick_emitted.get().saturating_sub(prior_dropped));

                                // Revert this script's working scope to pre-tick state.
                                working_scopes.insert(script_id.clone(), slot.scope.clone());
                                quarantined_this_tick.insert(script_id.clone());
                                staged_faults.push(ScriptFault {
                                    script_id: script_id.clone(),
                                    hook: invocation.hook(),
                                    source_hash: slot.compiled.source_hash(),
                                    error: err,
                                });
                            }
                        }
                    }
                }
            }
        }

        Ok(StagedDispatch {
            working_scopes,
            commands: CommandBatch::from_unsorted(staged_commands),
            total_ops,
            scripts_executed,
            faults: staged_faults,
        })
    }
}
