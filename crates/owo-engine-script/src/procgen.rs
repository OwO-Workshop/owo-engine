//! Pure tick-0 procedural generation recipe runner.
//!
//! Executes registered Rhai `fn on_procgen(query, cmds)` recipes strictly at
//! `tick_count == 0` with fresh per-run scopes, immutable [`ScriptQueryView`],
//! and canonical `(script_id, emit_seq)` [`CommandBatch`] output. Never mutates
//! [`World`] directly.

use core::fmt;
use std::cell::Cell;
use std::collections::BTreeMap;
use std::rc::Rc;

use owo_engine_sim::{SimDriver, World};
use rhai::{Dynamic, Scope};

use crate::command::{CommandBatch, CommandBufferLimits, CommandSink, ScriptId, StampedCommand};
use crate::config::ScriptLimits;
use crate::error::{ScriptError, ScriptErrorCode};
use crate::host::{CompiledScript, ScriptHost};
use crate::query::{ScriptQueryView, ScriptQueryViewBuilder};

const PROCGEN_HOOK_FN: &str = "on_procgen";

/// Deterministic output produced by a pure tick-0 [`ProcgenRunner`] execution.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProcgenOutput {
    /// World seed read from the tick-0 [`owo_engine_sim::SimHeader`].
    pub world_seed: u64,
    /// Map content hash read from the tick-0 [`owo_engine_sim::SimHeader`].
    pub map_hash: [u8; 32],
    /// Canonically ordered `(script_id, emit_seq)` procgen commands.
    pub commands: CommandBatch,
    /// Total Rhai VM operations executed across all recipes.
    pub total_ops: u64,
    /// Number of registered procgen recipes executed.
    pub recipes_executed: usize,
}

/// Pure tick-0 procedural generation recipe runner.
///
/// Recipes are executed in canonical lexicographical [`ScriptId`] order with a
/// fresh [`Scope`] on every run so no hidden state can leak across invocations
/// or into post-tick-0 gameplay.
pub struct ProcgenRunner {
    host: ScriptHost,
    cmd_limits: CommandBufferLimits,
    recipes: BTreeMap<ScriptId, CompiledScript>,
}

impl fmt::Debug for ProcgenRunner {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ProcgenRunner")
            .field("recipe_count", &self.recipes.len())
            .field("cmd_limits", &self.cmd_limits)
            .finish()
    }
}

impl ProcgenRunner {
    /// Constructs a new [`ProcgenRunner`] enforcing `script_limits` and `cmd_limits`.
    pub fn new(
        script_limits: ScriptLimits,
        cmd_limits: CommandBufferLimits,
    ) -> Result<Self, ScriptError> {
        cmd_limits.validate()?;
        let host = ScriptHost::new(script_limits)?;
        Ok(Self {
            host,
            cmd_limits,
            recipes: BTreeMap::new(),
        })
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

    /// Compiles and registers a tick-0 procgen recipe under `id`.
    ///
    /// Fails closed with [`ScriptErrorCode::InvalidConfig`] on duplicate `id`,
    /// or [`ScriptErrorCode::NotFound`] if `source` does not define `on_procgen`.
    pub fn register_recipe(&mut self, id: ScriptId, source: &str) -> Result<(), ScriptError> {
        if self.recipes.contains_key(&id) {
            return Err(ScriptError::new(
                ScriptErrorCode::InvalidConfig,
                None,
                None,
                format!("duplicate procgen recipe id '{id}'"),
            ));
        }
        let compiled = self.host.compile(source)?;
        if !compiled.has_fn(PROCGEN_HOOK_FN) {
            return Err(ScriptError::new(
                ScriptErrorCode::NotFound,
                None,
                None,
                format!("procgen recipe '{id}' must define fn {PROCGEN_HOOK_FN}(query, cmds)"),
            ));
        }
        self.recipes.insert(id, compiled);
        Ok(())
    }

    /// Number of registered procgen recipes.
    #[must_use]
    pub fn recipe_count(&self) -> usize {
        self.recipes.len()
    }

    /// Executes all registered recipes purely against an immutable tick-0 [`World`].
    ///
    /// Fails closed with [`ScriptErrorCode::InvalidConfig`] if `world.header().tick_count != 0`.
    pub fn run_on_world<W: World>(
        &self,
        world: &W,
        build_query: impl FnOnce(&W, &mut ScriptQueryViewBuilder),
    ) -> Result<ProcgenOutput, ScriptError> {
        let tick = world.header().tick_count;
        if tick != 0 {
            return Err(ScriptError::new(
                ScriptErrorCode::InvalidConfig,
                None,
                None,
                format!("tick-0 procgen runner requires tick_count == 0, got {tick}"),
            ));
        }
        let query = ScriptQueryView::from_world(world, build_query);
        self.run_with_query(&query)
    }

    /// Executes all registered recipes purely against an immutable tick-0 [`SimDriver`].
    ///
    /// Fails closed with [`ScriptErrorCode::InvalidConfig`] if `driver.tick_count() != 0`.
    pub fn run_on_driver<W: World>(
        &self,
        driver: &SimDriver<W>,
        build_query: impl FnOnce(&W, &mut ScriptQueryViewBuilder),
    ) -> Result<ProcgenOutput, ScriptError> {
        let tick = driver.tick_count();
        if tick != 0 {
            return Err(ScriptError::new(
                ScriptErrorCode::InvalidConfig,
                None,
                None,
                format!("tick-0 procgen runner requires tick_count == 0, got {tick}"),
            ));
        }
        let query = ScriptQueryView::from_driver(driver, build_query);
        self.run_with_query(&query)
    }

    /// Runs pure tick-0 procgen recipes against `world`, lets Layer 2 apply the
    /// finalized [`CommandBatch`] to `world` at tick 0, and constructs a validated
    /// [`SimDriver<W>`] whose initial `state_hash` and `chain_hash` reflect the
    /// generated world.
    ///
    /// If any recipe fails, `world` is never mutated and `Err(ScriptError)` is returned.
    pub fn bootstrap_driver<W: World>(
        &self,
        mut world: W,
        initial_input: W::Input,
        build_query: impl FnOnce(&W, &mut ScriptQueryViewBuilder),
        apply_commands: impl FnOnce(&mut W, &CommandBatch),
    ) -> Result<(SimDriver<W>, ProcgenOutput), ScriptError> {
        let output = self.run_on_world(&world, build_query)?;
        let before_seed = world.header().world_seed;
        let before_map_hash = world.header().map_hash;

        apply_commands(&mut world, &output.commands);

        let after = world.header();
        if after.tick_count != 0 {
            return Err(ScriptError::new(
                ScriptErrorCode::SimError,
                None,
                None,
                format!(
                    "tick-0 procgen apply mutated tick_count from 0 to {}",
                    after.tick_count
                ),
            ));
        }
        if after.world_seed != before_seed || after.map_hash != before_map_hash {
            return Err(ScriptError::new(
                ScriptErrorCode::SimError,
                None,
                None,
                "tick-0 procgen apply mutated immutable SimHeader world_seed or map_hash",
            ));
        }

        let driver = SimDriver::new(world, initial_input).map_err(|err| {
            ScriptError::new(ScriptErrorCode::SimError, None, None, err.to_string())
        })?;
        Ok((driver, output))
    }

    fn run_with_query(&self, query: &ScriptQueryView) -> Result<ProcgenOutput, ScriptError> {
        let tick_emitted = Rc::new(Cell::new(0_usize));
        let mut staged_commands: Vec<StampedCommand> = Vec::new();
        let mut total_ops: u64 = 0;

        for (script_id, compiled) in &self.recipes {
            let mut scope = Scope::new();
            let init_rep = self.host.eval_with_scope::<Dynamic>(&mut scope, compiled)?;
            total_ops = total_ops.saturating_add(init_rep.ops_executed);

            let sink = CommandSink::new(
                script_id.clone(),
                0,
                self.cmd_limits,
                Rc::clone(&tick_emitted),
            );

            match self.host.call_fn::<Dynamic>(
                &mut scope,
                compiled,
                PROCGEN_HOOK_FN,
                (query.clone(), sink.clone()),
            ) {
                Ok(report) => {
                    let (mut cmds, _) = sink.close_and_take();
                    staged_commands.append(&mut cmds);
                    total_ops = total_ops.saturating_add(report.ops_executed);
                }
                Err(err) => {
                    sink.close_and_discard();
                    return Err(err);
                }
            }
        }

        Ok(ProcgenOutput {
            world_seed: query.world_seed(),
            map_hash: query.map_hash(),
            commands: CommandBatch::from_unsorted(staged_commands),
            total_ops,
            recipes_executed: self.recipes.len(),
        })
    }
}
