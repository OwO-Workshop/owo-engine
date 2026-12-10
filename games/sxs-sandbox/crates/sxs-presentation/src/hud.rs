//! One-way `SIM -> Web HUD` (`Int32Array`) bridge wrapping [`owo_engine_web::HudBridge`].
//!
//! Projects committed [`sxs_sandbox::SxsHudTelemetry`] snapshots into `owo_engine_web::HudBridge`
//! so browser chrome reads a detached, read-only `Int32Array` with zero write path back to SIM.

use owo_engine_web::{HudBridge, HudSlot, WasmBackendKind};
use sxs_sandbox::{
    SLOT_CHECKPOINT, SLOT_FLAGS, SLOT_HEALTH_MILLIS, SLOT_LAP, SLOT_SCORE, SLOT_SPEED_MM_PER_SEC,
    SXS_HUD_FLAG_AIRBORNE, SXS_HUD_FLAG_SCRIPT_FAULT, SXS_HUD_USER_SLOT_COUNT,
    SXS_HUD_USER_SLOT_OFFSET, SxsHudTelemetry,
};

/// One-way SxS HUD bridge backed by [`owo_engine_web::HudBridge`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SxsHudBridge {
    inner: HudBridge,
}

impl SxsHudBridge {
    /// Construct a new SxS HUD bridge initialized for `backend`.
    pub fn new(backend: WasmBackendKind) -> Self {
        Self {
            inner: HudBridge::new(backend),
        }
    }

    /// Synchronize all fixed slots, `chain_hash`, flags, and 16 SxS user slots from a committed
    /// [`SxsHudTelemetry`] snapshot.
    pub fn sync(&mut self, telemetry: &SxsHudTelemetry) {
        let raw = telemetry.as_slice();
        self.inner.set_tick(telemetry.tick());
        self.inner.set(HudSlot::Score, raw[SLOT_SCORE]);
        self.inner
            .set(HudSlot::HealthMillis, raw[SLOT_HEALTH_MILLIS]);
        self.inner
            .set(HudSlot::SpeedMmPerSec, raw[SLOT_SPEED_MM_PER_SEC]);
        self.inner.set(HudSlot::Lap, raw[SLOT_LAP]);
        self.inner.set(HudSlot::Checkpoint, raw[SLOT_CHECKPOINT]);
        self.inner.set_chain_hash(telemetry.chain_hash());

        let flags = raw[SLOT_FLAGS];
        self.inner
            .set_flag(SXS_HUD_FLAG_AIRBORNE, (flags & SXS_HUD_FLAG_AIRBORNE) != 0);
        self.inner.set_flag(
            SXS_HUD_FLAG_SCRIPT_FAULT,
            (flags & SXS_HUD_FLAG_SCRIPT_FAULT) != 0,
        );

        for i in 0..SXS_HUD_USER_SLOT_COUNT {
            let _ = self
                .inner
                .set_user_slot(i, raw[SXS_HUD_USER_SLOT_OFFSET + i]);
        }
    }

    /// Read-only access to the underlying [`HudBridge`].
    #[inline]
    pub const fn hud(&self) -> &HudBridge {
        &self.inner
    }

    /// Read-only `i32` slice backing the `Int32Array` HUD view.
    #[inline]
    pub fn as_slice(&self) -> &[i32] {
        self.inner.as_slice()
    }

    /// Export a detached, read-only `js_sys::Int32Array` copy for browser HUD chrome on `wasm32`.
    #[cfg(target_arch = "wasm32")]
    pub fn to_readonly_int32_array(&self) -> js_sys::Int32Array {
        self.inner.to_readonly_int32_array()
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use owo_engine_sim::SurfaceTag;
    use owo_engine_web::{HUD_FLAG_WEBGPU_ACTIVE, HudSlot, WasmBackendKind};
    use sxs_sandbox::{
        SandboxMode, SxsHudUserSlot, SxsInput, SxsPreset, SxsSandboxSession, build_flat_ground_bvh,
    };

    use super::SxsHudBridge;

    #[test]
    fn hud_bridge_syncs_committed_sxs_telemetry_one_way() {
        let bvh = Arc::new(build_flat_ground_bvh(SurfaceTag::Rock));
        let mut session = SxsSandboxSession::new(
            0x40_1234,
            [0xAB; 32],
            SxsPreset::RockCrawler,
            Arc::clone(&bvh),
        )
        .expect("session");
        session.set_mode(SandboxMode::RockCrawl);
        session
            .step_tick(SxsInput::default(), Arc::clone(&bvh))
            .expect("step");

        let mut bridge = SxsHudBridge::new(WasmBackendKind::WebGpu);
        bridge.sync(session.hud());

        assert!(bridge.hud().has_flag(HUD_FLAG_WEBGPU_ACTIVE));
        assert_eq!(bridge.hud().tick(), session.hud().tick());
        assert_eq!(bridge.hud().chain_hash(), session.hud().chain_hash());
        assert_eq!(bridge.hud().get(HudSlot::Score), session.hud().score());
        assert_eq!(
            bridge
                .hud()
                .user_slot(SxsHudUserSlot::PresetId.user_index())
                .unwrap(),
            i32::from(SxsPreset::RockCrawler.to_u8())
        );
        assert_eq!(
            bridge
                .hud()
                .user_slot(SxsHudUserSlot::ScriptCustom0.user_index())
                .unwrap(),
            101
        );
    }
}
