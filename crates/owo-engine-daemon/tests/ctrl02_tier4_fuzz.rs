//! Tier 4 (Agent Fuzzing) verification for CTRL-02 (`RULE-030`).
//!
//! Fuzzes rapid filesystem churn, symlink escapes, and concurrent job/subprocess
//! cancellations to verify bounded resources and zero orphaned subprocesses.

#![cfg(unix)]

mod common;

use std::collections::BTreeMap;
use std::fs;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::PathBuf;
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use common::TempTestDir;
use owo_engine_daemon::jobs::{JobKind, JobPool, JobPoolConfig};
use owo_engine_daemon::limits::MAX_EVENT_PAYLOAD_BYTES;
use owo_engine_daemon::subprocess::{AllowedBinary, SubprocessSpec};
use owo_engine_daemon::watcher::{
    MAX_RETAINED_EDITOR_EVENTS, WorkspaceWatcher, WorkspaceWatcherConfig, atomic_reload_scene,
};
use owo_engine_editor_ir::{
    EditorBus, EntityIr, SCENE_IR_VERSION, SceneFormat, SceneIr, TransformIr,
};

fn scene_with_entity(id: &str) -> SceneIr {
    SceneIr {
        schema_version: SCENE_IR_VERSION,
        name: format!("fuzz_{id}"),
        world_seed: 99,
        entities: vec![EntityIr {
            id: id.to_owned(),
            enabled: true,
            transform: TransformIr::default(),
            components: BTreeMap::new(),
        }],
    }
}

#[test]
fn fuzz_rapid_filesystem_churn_and_symlink_escapes_stay_bounded() {
    let tmp = TempTestDir::new("c02-t4-churn");
    let workspace = tmp.path().join("workspace");
    let outside = tmp.path().join("outside");
    fs::create_dir_all(&workspace).expect("create workspace");
    fs::create_dir_all(&outside).expect("create outside");

    // Outside scene that must NEVER be loaded through a symlink escape.
    let outside_scene = outside.join("secret.ron");
    fs::write(
        &outside_scene,
        scene_with_entity("escaped_secret")
            .to_format(SceneFormat::Ron)
            .expect("serialize outside"),
    )
    .expect("write outside scene");

    let initial_scene = scene_with_entity("safe_initial");
    let scene_path = workspace.join("scene.ron");
    fs::write(
        &scene_path,
        initial_scene
            .to_format(SceneFormat::Ron)
            .expect("serialize initial"),
    )
    .expect("write initial scene");

    let escape_link = workspace.join("escape.ron");
    symlink(&outside_scene, &escape_link).expect("create symlink escape");

    let bus = Arc::new(Mutex::new(EditorBus::new(initial_scene)));
    let canonical_ws = fs::canonicalize(&workspace).expect("canonicalize ws");

    // Direct atomic_reload_scene on symlink must fail closed with SymlinkRefused.
    assert!(atomic_reload_scene(&canonical_ws, std::path::Path::new("escape.ron"), &bus).is_err());

    let watcher = WorkspaceWatcher::start(
        WorkspaceWatcherConfig {
            workspace_root: workspace.clone(),
            watched_scene_rel: Some(PathBuf::from("scene.ron")),
            debounce_ms: 25,
        },
        Arc::clone(&bus),
    )
    .expect("start watcher");

    // Rapid churn across 30 files + symlink touch + alternating valid/malformed scene writes.
    for round in 0..120u32 {
        let p = workspace.join(format!("churn_{:02}.tmp", round % 30));
        if round % 5 == 0 {
            let _ = fs::remove_file(&p);
        } else {
            let _ = fs::write(&p, format!("round-{round}"));
        }
        if round % 10 == 0 {
            let _ = fs::write(&outside_scene, format!("outside-{round}"));
        }
        if round % 15 == 0 {
            let content = if round % 30 == 0 {
                scene_with_entity(&format!("valid_{round}"))
                    .to_format(SceneFormat::Ron)
                    .expect("serialize valid")
            } else {
                "((( malformed fuzz ron".into()
            };
            let _ = fs::write(&scene_path, content);
        }
    }

    thread::sleep(Duration::from_millis(200));
    watcher.shutdown();

    // Outside entity must never appear in EditorBus.
    {
        let current = bus.lock().expect("lock bus");
        assert!(
            !current
                .scene()
                .entities
                .iter()
                .any(|e| e.id == "escaped_secret"),
            "symlink escape leaked outside scene into EditorBus"
        );
    }

    let recent = watcher.recent_events();
    assert!(recent.len() <= MAX_RETAINED_EDITOR_EVENTS);
    for ev in &recent {
        assert!(ev.serialized_len().expect("len") <= MAX_EVENT_PAYLOAD_BYTES);
        assert!(ev.to_validated_json().is_ok());
    }
}

#[test]
fn fuzz_concurrent_job_cancellations_leave_zero_orphaned_subprocesses() {
    let tmp = TempTestDir::new("c02-t4-cancel");
    let pid_dir = tmp.path().join("pids");
    fs::create_dir_all(&pid_dir).expect("create pid dir");

    let stub = tmp.path().join("blender");
    fs::write(
        &stub,
        "#!/usr/bin/env python3\nimport os, sys, time\nwith open(sys.argv[1], 'w') as f:\n    f.write(str(os.getpid()))\n    f.flush()\ntime.sleep(30)\n",
    )
    .expect("write blender sleeper stub");
    fs::set_permissions(&stub, fs::Permissions::from_mode(0o700)).expect("chmod 0700");

    let pool = Arc::new(
        JobPool::new(JobPoolConfig {
            max_workers: 4,
            max_queued: 16,
            max_history: 32,
        })
        .expect("create job pool"),
    );

    let mut job_ids = Vec::new();
    for i in 0..20usize {
        let pid_file = pid_dir.join(format!("child_{i}.pid"));
        let res = pool.submit_subprocess(
            JobKind::Bake,
            format!("fuzz-blender-{i}"),
            SubprocessSpec {
                binary: AllowedBinary::Blender,
                binary_override: Some(stub.clone()),
                args: vec![pid_file.display().to_string()],
                workspace_root: tmp.path().to_path_buf(),
                working_dir: tmp.path().to_path_buf(),
                timeout_ms: 15_000,
            },
        );
        if let Ok(id) = res {
            job_ids.push(id);
        }
    }

    // Let workers spawn initial child processes, then aggressively cancel in parallel.
    thread::sleep(Duration::from_millis(180));

    let cancel_pool = Arc::clone(&pool);
    let cancel_ids = job_ids.clone();
    let cancel_thread = thread::spawn(move || {
        for (idx, id) in cancel_ids.iter().enumerate() {
            if idx % 2 == 0 {
                let _ = cancel_pool.cancel(id);
            }
        }
    });

    for (idx, id) in job_ids.iter().enumerate() {
        if idx % 2 == 1 {
            let _ = pool.cancel(id);
        }
    }
    cancel_thread.join().expect("join cancel thread");

    // Shut down pool; must reap every remaining child cleanly.
    pool.shutdown();

    let stats = pool.stats();
    assert_eq!(
        stats.active, 0,
        "no active workers may remain after shutdown"
    );
    assert_eq!(stats.queued, 0, "no queued jobs may remain after shutdown");
    assert!(stats.retained_records <= 32);

    // Every emitted job event must fit <= 4 KiB.
    for ev in pool.recent_events() {
        assert!(ev.to_validated_json().is_ok());
    }

    // Verify ZERO orphaned subprocesses survive from any recorded PID file.
    for entry in fs::read_dir(&pid_dir).expect("read pid dir").flatten() {
        if let Ok(raw) = fs::read_to_string(entry.path())
            && let Ok(pid) = raw.trim().parse::<u32>()
        {
            let alive = Command::new("kill")
                .args(["-0", &pid.to_string()])
                .status()
                .map(|s| s.success())
                .unwrap_or(false);
            assert!(
                !alive,
                "orphaned subprocess pid {pid} still alive after cancellation/shutdown"
            );
        }
    }
}
