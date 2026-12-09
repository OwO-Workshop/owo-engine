//! 1,000x headless deterministic AI bot `on_input` seam wired into [`SimDriver`].
//!
//! Wraps [`ScriptRuntime`] to execute a sandboxed Rhai
//! `fn on_input(query, input, cmds)` bot script against an immutable
//! [`ScriptQueryView`] with isolated per-tick [`SubstreamRng`] and atomic
//! rollback on any script or simulation fault.

use core::fmt;

use owo_engine_sim::{SimDriver, World};

use crate::OrderedMap;
use crate::command::{CommandBufferLimits, ScriptId};
use crate::config::ScriptLimits;
use crate::error::{ScriptError, ScriptErrorCode};
use crate::host::ScriptHost;
use crate::query::ScriptQueryViewBuilder;
use crate::rng::SubstreamRng;
use crate::runtime::{HookInvocation, ScriptRuntime, ScriptedInput, ScriptedTickReceipt};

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
    pub total_commands: u64,
    /// Cumulative Rhai VM operations executed across all ticks.
    pub total_ops: u64,
}

/// Headless deterministic AI bot runner executing a Rhai `on_input(query, input, cmds)`
/// script directly against [`SimDriver`].
pub struct BotRunner {
    runtime: ScriptRuntime,
    bot_id: ScriptId,
}

impl fmt::Debug for BotRunner {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("BotRunner")
            .field("bot_id", &self.bot_id)
            .field("command_limits", &self.runtime.command_limits())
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
        let mut runtime = ScriptRuntime::new(script_limits, cmd_limits)?;
        runtime.register_script(bot_id.clone(), source)?;
        if !runtime.script_has_fn(&bot_id, BOT_HOOK_FN) {
            return Err(ScriptError::new(
                ScriptErrorCode::NotFound,
                None,
                None,
                format!("AI bot '{bot_id}' must define fn {BOT_HOOK_FN}(query, input, cmds)"),
            ));
        }
        Ok(Self { runtime, bot_id })
    }

    /// Identifier of this AI bot script.
    #[must_use]
    pub const fn bot_id(&self) -> &ScriptId {
        &self.bot_id
    }

    /// Read-only access to the underlying [`ScriptHost`].
    #[must_use]
    pub const fn host(&self) -> &ScriptHost {
        self.runtime.host()
    }

    /// Advances `driver` by one tick using the bot's `on_input(query, bot_input, cmds)` hook.
    ///
    /// Guarantees end-to-end atomicity via [`ScriptRuntime::step_driver`]:
    /// - If the bot script faults or overflows the command buffer, `driver`
    ///   (`World`, `tick_count`, `state_hash`, `chain_hash`) and the bot's
    ///   persistent `Scope` remain untouched.
    /// - If `driver.try_tick()` rejects the tick (`SimError`), `SimDriver`
    ///   rolls back `World` and the bot's staged scope is discarded. (Note:
    ///   `driver`'s `pending_input` was set for the attempted tick; callers
    ///   retrying a raw `driver.try_tick()` should call `driver.set_input` first.)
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
        let invocation = [HookInvocation::Input(bot_input)];
        self.runtime
            .step_driver(driver, native_input, &invocation, build_query)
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
        let mut total_commands: u64 = 0;
        let mut total_ops: u64 = 0;

        for _ in 0..ticks {
            let header = *driver.world().header();
            let mut rng = SubstreamRng::from_header(&header, stream_id);
            let (native_input, bot_input) = build_input(header.tick_count, &mut rng);
            let receipt = self.step(driver, native_input, bot_input, &mut build_query)?;
            let emitted = u64::try_from(receipt.commands_emitted).unwrap_or(u64::MAX);
            total_commands = total_commands.saturating_add(emitted);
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
