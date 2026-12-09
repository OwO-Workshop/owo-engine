//! 1,000x headless deterministic AI bot `on_input` seam wired into [`SimDriver`].
//!
//! Executes a sandboxed Rhai `fn on_input(query, input, cmds)` bot script
//! against an immutable [`ScriptQueryView`] with isolated per-tick
//! [`SubstreamRng`] and atomic rollback on any script or simulation fault.

use core::fmt;
use std::cell::Cell;
use std::rc::Rc;

use owo_engine_sim::{SimDriver, World};
use rhai::{Dynamic, Scope};

use crate::OrderedMap;
use crate::command::{CommandBatch, CommandBufferLimits, CommandSink, ScriptId};
use crate::config::ScriptLimits;
use crate::error::{ScriptError, ScriptErrorCode};
use crate::host::{CompiledScript, ScriptHost};
use crate::query::{ScriptQueryView, ScriptQueryViewBuilder};
use crate::rng::SubstreamRng;
use crate::runtime::{ScriptedInput, ScriptedTickReceipt};

const BOT_HOOK_FN: &str = "on_input";

/// Deterministic summary emitted after [`BotRunner::run_ticks`] completes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BotRunReport {
    /// Number of ticks executed in this run.
    pub ticks_executed: u64,
    /// Final committed `tick_count` on the [`SimDriver`].
    pub final_tick: u64,
    /// Final committed `state_hash` of the POD [`World`].
    pub final_state_hash: [u8; 32],
    /// Final running `chain_hash` on the [`SimDriver`].
    pub final_chain_hash: [u8; 32],
    /// Cumulative number of bot commands emitted and committed.
    pub total_commands: usize,
    /// Cumulative Rhai VM operations executed across all ticks.
    pub total_ops: u64,
}

/// Headless deterministic AI bot runner executing a Rhai `on_input(query, input, cmds)`
/// script directly against [`SimDriver`].
pub struct BotRunner {
    host: ScriptHost,
    cmd_limits: CommandBufferLimits,
    bot_id: ScriptId,
    compiled: CompiledScript,
    scope: Scope<'static>,
}

impl fmt::Debug for BotRunner {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("BotRunner")
            .field("bot_id", &self.bot_id)
            .field("cmd_limits", &self.cmd_limits)
            .finish()
    }
}

impl BotRunner {
    /// Compiles and initializes a headless deterministic AI bot script.
    ///
    /// Fails closed with [`ScriptErrorCode::InvalidConfig`] on invalid limits
    /// or [`ScriptErrorCode::NotFound`] if `source` does not define `on_input`.
    pub fn new(
        bot_id: ScriptId,
        source: &str,
        script_limits: ScriptLimits,
        cmd_limits: CommandBufferLimits,
    ) -> Result<Self, ScriptError> {
        cmd_limits.validate()?;
        let host = ScriptHost::new(script_limits)?;
        let compiled = host.compile(source)?;
        if !compiled.has_fn(BOT_HOOK_FN) {
            return Err(ScriptError::new(
                ScriptErrorCode::NotFound,
                None,
                None,
                format!("AI bot '{bot_id}' must define fn {BOT_HOOK_FN}(query, input, cmds)"),
            ));
        }
        let mut scope = Scope::new();
        let _ = host.eval_with_scope::<Dynamic>(&mut scope, &compiled)?;
        Ok(Self {
            host,
            cmd_limits,
            bot_id,
            compiled,
            scope,
        })
    }

    /// Identifier of this AI bot script.
    #[must_use]
    pub const fn bot_id(&self) -> &ScriptId {
        &self.bot_id
    }

    /// Read-only access to the underlying [`ScriptHost`].
    #[must_use]
    pub const fn host(&self) -> &ScriptHost {
        &self.host
    }

    /// Advances `driver` by one tick using the bot's `on_input(query, bot_input, cmds)` hook.
    ///
    /// Guarantees atomic rollback: if the bot script faults, overflows the command
    /// buffer, or `driver.try_tick()` returns `Err`, both `driver` and the bot's
    /// persistent [`Scope`] remain unchanged.
    pub fn step<W, I>(
        &mut self,
        driver: &mut SimDriver<W>,
        native_input: I,
        bot_input: OrderedMap,
        build_query: impl FnOnce(&W, &mut ScriptQueryViewBuilder),
    ) -> Result<ScriptedTickReceipt, ScriptError>
    where
        W: World<Input = ScriptedInput<I>>,
    {
        let query = ScriptQueryView::from_driver(driver, build_query);
        let tick_emitted = Rc::new(Cell::new(0_usize));
        let sink = CommandSink::new(self.bot_id.clone(), 0, self.cmd_limits, tick_emitted);

        let mut working_scope = self.scope.clone();
        let report = match self.host.call_fn::<Dynamic>(
            &mut working_scope,
            &self.compiled,
            BOT_HOOK_FN,
            (query, bot_input, sink.clone()),
        ) {
            Ok(rep) => rep,
            Err(err) => {
                sink.close_and_discard();
                return Err(err);
            }
        };

        let (cmds, _) = sink.close_and_take();
        let commands = CommandBatch::from_unsorted(cmds);
        let commands_emitted = commands.len();

        driver.set_input(ScriptedInput {
            input: native_input,
            commands,
        });

        match driver.try_tick() {
            Ok(tick_receipt) => {
                self.scope = working_scope;
                Ok(ScriptedTickReceipt {
                    tick_receipt,
                    commands_emitted,
                    total_ops: report.ops_executed,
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

    /// Executes `ticks` consecutive headless bot ticks against `driver`.
    ///
    /// Each tick derives an isolated [`SubstreamRng`] for `(world_seed, tick_count, stream_id)`
    /// without mutating `World::header().rng_state`, passes it to `build_input`, and
    /// commits the tick atomically via [`Self::step`].
    pub fn run_ticks<W, I>(
        &mut self,
        driver: &mut SimDriver<W>,
        ticks: u64,
        stream_id: &str,
        mut build_query: impl FnMut(&W, &mut ScriptQueryViewBuilder),
        mut build_input: impl FnMut(u64, &mut SubstreamRng) -> (I, OrderedMap),
    ) -> Result<BotRunReport, ScriptError>
    where
        W: World<Input = ScriptedInput<I>>,
    {
        let mut total_commands: usize = 0;
        let mut total_ops: u64 = 0;

        for _ in 0..ticks {
            let header = *driver.world().header();
            let mut rng = SubstreamRng::from_header(&header, stream_id);
            let (native_input, bot_input) = build_input(header.tick_count, &mut rng);
            let receipt = self.step(driver, native_input, bot_input, &mut build_query)?;
            total_commands = total_commands.saturating_add(receipt.commands_emitted);
            total_ops = total_ops.saturating_add(receipt.total_ops);
        }

        Ok(BotRunReport {
            ticks_executed: ticks,
            final_tick: driver.tick_count(),
            final_state_hash: driver.state_hash(),
            final_chain_hash: driver.chain_hash(),
            total_commands,
            total_ops,
        })
    }
}
