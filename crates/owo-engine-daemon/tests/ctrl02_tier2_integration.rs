//! Tier 2 (Integration, 1–5 s) verification for CTRL-02 (`RULE-030`).
//!
//! Verifies:
//! - Live `notify` workspace file watcher triggers debounced atomic `EditorBus` reload,
//!   preserves prior state on malformed edits, and emits `<= 4 KiB` `EditorEvent` broadcasts.
//! - Bounded `JobPool` runs async `job_id` bake (`bake_scene`) and argv-only `cargo` jobs.
//! - Subprocess bridge enforces timeout and reaps timed-out children cleanly.

#![cfg(unix)]

mod common;

use std::collections::BTreeMap;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use common::TempTestDir;
use owo_engine_daemon::error::DaemonError;
use owo_engine_daemon::jobs::{JobKind, JobOutcome, JobPool, JobPoolConfig, JobStatus};
use owo_engine_daemon::limits::MAX_EVENT_PAYLOAD_BYTES;
use owo_engine_daemon::subprocess::{AllowedBinary, SubprocessSpec, run_subprocess};
use owo_engine_daemon::watcher::{WorkspaceWatcher, WorkspaceWatcherConfig};
use owo_engine_editor_ir::{
    EditorBus, EditorEvent, EntityIr, SCENE_IR_VERSION, SceneFormat, SceneIr, TransformIr,
    ValidationContext, bake_scene,
};

fn sample_scene(name: &str, entity_id: &str) -> SceneIr {
    SceneIr {
        schema_version: SCENE_IR_VERSION,
        name: name.to_owned(),
        world_seed: 42,
        entities: vec![EntityIr {
            id: entity_id.to_owned(),
            enabled: true,
            transform: TransformIr::default(),
            components: BTreeMap::new(),
        }],
    }
}

#[test]
fn notify_watcher_triggers_debounced_atomic_reload_and_bounded_editor_events() {
    let tmp = TempTestDir::new("c02-t2-watch");
    let scene_path = tmp.path().join("scene.ron");

    let initial = sample_scene("arena_v1", "hero_v1");
    let initial_ron = initial
        .to_format(SceneFormat::Ron)
        .expect("serialize initial scene");
    fs::write(&scene_path, &initial_ron).expect("write initial scene.ron");

    let bus = Arc::new(Mutex::new(EditorBus::new(initial)));
    let watcher = WorkspaceWatcher::start(
        WorkspaceWatcherConfig {
            workspace_root: tmp.path().to_path_buf(),
            // Use `./scene.ron` to verify watched_scene_rel normalization against OS event paths.
            watched_scene_rel: Some(PathBuf::from("./scene.ron")),
            debounce_ms: 80,
        },
        Arc::clone(&bus),
    )
    .expect("start workspace watcher");

    let rx = watcher.subscribe(32);

    // Give the OS watcher backend a brief moment to register its stream.
    thread::sleep(Duration::from_millis(80));

    // Rapid burst of writes ending with hero_v2 (coalesced into debounced reload).
    for i in 0..4 {
        let burst = sample_scene(&format!("arena_burst_{i}"), &format!("hero_burst_{i}"));
        let ron = burst.to_format(SceneFormat::Ron).expect("serialize burst");
        fs::write(&scene_path, ron).expect("write burst");
    }
    let v2 = sample_scene("arena_v2", "hero_v2");
    let v2_ron = v2.to_format(SceneFormat::Ron).expect("serialize v2");
    fs::write(&scene_path, &v2_ron).expect("write v2");

    // Wait for debounced reload broadcast with hero_v2 loaded.
    let deadline = Instant::now() + Duration::from_secs(4);
    let mut saw_v2 = false;
    while Instant::now() < deadline {
        if let Ok(ev) = rx.recv_timeout(Duration::from_millis(100)) {
            assert!(ev.serialized_len().expect("len") <= MAX_EVENT_PAYLOAD_BYTES);
            assert!(ev.to_validated_json().is_ok());
            let current = bus.lock().expect("lock bus");
            if current.scene().entities.iter().any(|e| e.id == "hero_v2")
                && ev
                    .editor_events
                    .iter()
                    .any(|e| matches!(e, EditorEvent::TransactionApplied { .. }))
            {
                saw_v2 = true;
                break;
            }
        }
    }
    assert!(saw_v2, "watcher must atomically reload hero_v2 via notify");
    let rev_after_v2 = bus.lock().expect("lock bus").revision();
    assert!(rev_after_v2 >= 1);

    // Write malformed .ron: EditorBus must remain completely untouched (atomic rollback).
    fs::write(&scene_path, "((( broken ron !!!").expect("write malformed ron");
    let deadline_err = Instant::now() + Duration::from_secs(4);
    let mut saw_reload_error = false;
    while Instant::now() < deadline_err {
        if let Ok(ev) = rx.recv_timeout(Duration::from_millis(100)) {
            assert!(ev.serialized_len().expect("len") <= MAX_EVENT_PAYLOAD_BYTES);
            assert!(ev.to_validated_json().is_ok());
            if ev.reload_error.is_some() {
                saw_reload_error = true;
                break;
            }
        }
    }
    assert!(
        saw_reload_error,
        "watcher must emit bounded reload_error on malformed scene"
    );
    {
        let current = bus.lock().expect("lock bus");
        assert_eq!(current.revision(), rev_after_v2);
        assert!(current.scene().entities.iter().any(|e| e.id == "hero_v2"));
    }

    watcher.shutdown();
    let stats = watcher.stats();
    assert!(stats.reloads_succeeded >= 1);
    assert!(stats.reloads_failed >= 1);
    assert!(stats.batches_emitted >= 2);
}

#[test]
fn job_pool_completes_async_bake_and_argv_cargo_subprocess_jobs() {
    let tmp = TempTestDir::new("c02-t2-jobs");
    let pool = JobPool::new(JobPoolConfig {
        max_workers: 2,
        max_queued: 8,
        max_history: 16,
    })
    .expect("create job pool");
    let events_rx = pool.subscribe(64);

    // 1. Async Scene IR bake job
    let scene = sample_scene("bake_level", "player_spawn");
    let bake_id = pool
        .submit(JobKind::Bake, "bake:bake_level", move |_ctx| {
            let baked = bake_scene(&scene, &ValidationContext::default())
                .map_err(|err| DaemonError::WatcherError(format!("bake failed: {err}")))?;
            Ok(JobOutcome {
                exit_code: Some(0),
                summary: format!("baked {} entities", baked.world.entities.len()),
            })
        })
        .expect("submit bake job");

    // 2. Async argv-only `cargo --version` subprocess job
    let cargo_id = pool
        .submit_subprocess(
            JobKind::Build,
            "cargo:version",
            SubprocessSpec {
                binary: AllowedBinary::Cargo,
                binary_override: None,
                args: vec!["--version".into()],
                workspace_root: tmp.path().to_path_buf(),
                working_dir: tmp.path().to_path_buf(),
                timeout_ms: 5_000,
            },
        )
        .expect("submit cargo subprocess job");

    let bake_rec = pool
        .wait_for_job(&bake_id, Duration::from_secs(4))
        .expect("wait bake");
    assert_eq!(bake_rec.status, JobStatus::Succeeded);
    assert_eq!(bake_rec.exit_code, Some(0));
    assert!(
        bake_rec
            .summary
            .as_deref()
            .is_some_and(|s| s.contains("baked 1 entities"))
    );

    let cargo_rec = pool
        .wait_for_job(&cargo_id, Duration::from_secs(4))
        .expect("wait cargo");
    assert_eq!(cargo_rec.status, JobStatus::Succeeded);
    assert_eq!(cargo_rec.exit_code, Some(0));

    // Verify emitted engine.job.state broadcasts stay <= 4 KiB
    let mut seen_events = Vec::new();
    while let Ok(ev) = events_rx.try_recv() {
        assert!(ev.to_validated_json().is_ok());
        seen_events.push(ev);
    }
    assert!(
        seen_events.len() >= 4,
        "expected Queued/Running/Succeeded transitions"
    );

    pool.shutdown();
}

#[test]
fn subprocess_bridge_enforces_timeout_and_reaps_child() {
    let tmp = TempTestDir::new("c02-t2-timeout");
    let stub = tmp.path().join("blender");
    fs::write(
        &stub,
        "#!/usr/bin/env python3\nimport sys, time\ntime.sleep(float(sys.argv[1]))\n",
    )
    .expect("write blender stub");
    fs::set_permissions(&stub, fs::Permissions::from_mode(0o700)).expect("chmod 0700");

    let started = Instant::now();
    let res = run_subprocess(
        &SubprocessSpec {
            binary: AllowedBinary::Blender,
            binary_override: Some(stub),
            args: vec!["10".into()],
            workspace_root: tmp.path().to_path_buf(),
            working_dir: tmp.path().to_path_buf(),
            timeout_ms: 150,
        },
        None,
    );
    assert!(matches!(
        res,
        Err(DaemonError::SubprocessTimeout {
            timeout_ms: 150,
            ..
        })
    ));
    assert!(
        started.elapsed() < Duration::from_secs(3),
        "timed-out subprocess must be killed and reaped promptly"
    );

    // Subprocess emitting > 64 KiB must succeed cleanly (draining pipe, zero SIGPIPE).
    let noisy_stub = tmp.path().join("wasm-opt");
    fs::write(
        &noisy_stub,
        "#!/usr/bin/env python3\nimport sys\nsys.stdout.write('A' * 98304)\nsys.stdout.flush()\n",
    )
    .expect("write noisy wasm-opt stub");
    fs::set_permissions(&noisy_stub, fs::Permissions::from_mode(0o700)).expect("chmod 0700");

    let noisy_out = run_subprocess(
        &SubprocessSpec {
            binary: AllowedBinary::WasmOpt,
            binary_override: Some(noisy_stub),
            args: vec!["-O3".into()],
            workspace_root: tmp.path().to_path_buf(),
            working_dir: tmp.path().to_path_buf(),
            timeout_ms: 5_000,
        },
        None,
    )
    .expect("noisy subprocess must not fail with SIGPIPE");
    assert_eq!(noisy_out.exit_code, 0);
    assert!(noisy_out.stdout_truncated);
    assert_eq!(
        noisy_out.stdout.len(),
        owo_engine_daemon::subprocess::MAX_SUBPROCESS_OUTPUT_BYTES
    );
}
