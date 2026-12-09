//! Tier 1 (Unit, < 1 s) verification for CTRL-02 (`RULE-030`).
//!
//! Verifies:
//! - Argv-only subprocess bridge rejects shell metacharacters, unlisted binaries (zero `sh -c`),
//!   `..` traversal, control bytes, secrets, and symlink escapes.
//! - Bounded `JobPool` enforces worker concurrency, queue caps, and bounded history.
//! - `DebounceCoalescer` and `EditorBroadcastEvent` enforce `<= 4 KiB` payload caps.

#![cfg(unix)]

mod common;

use std::collections::BTreeMap;
use std::fs;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

use common::TempTestDir;
use owo_engine_daemon::error::DaemonError;
use owo_engine_daemon::jobs::{JobKind, JobOutcome, JobPool, JobPoolConfig, JobStatus};
use owo_engine_daemon::limits::MAX_EVENT_PAYLOAD_BYTES;
use owo_engine_daemon::subprocess::{
    AllowedBinary, MAX_SUBPROCESS_ARGS, SubprocessSpec, validate_argv, validate_binary_override,
};
use owo_engine_daemon::watcher::{DebounceCoalescer, WatchEventKind, build_bounded_broadcast};

#[test]
fn subprocess_allowlist_rejects_shells_and_unlisted_binaries() {
    assert_eq!(
        AllowedBinary::parse("blender").ok(),
        Some(AllowedBinary::Blender)
    );
    assert_eq!(
        AllowedBinary::parse("cargo").ok(),
        Some(AllowedBinary::Cargo)
    );
    assert_eq!(
        AllowedBinary::parse("wasm-opt").ok(),
        Some(AllowedBinary::WasmOpt)
    );

    for forbidden in [
        "sh",
        "/bin/sh",
        "bash",
        "/bin/bash",
        "zsh",
        "dash",
        "eval",
        "python3",
        "env",
        "curl",
        "rm",
        "",
        "blender ",
        "cargo;id",
    ] {
        assert!(
            matches!(
                AllowedBinary::parse(forbidden),
                Err(DaemonError::UnlistedBinary(_))
            ),
            "binary `{forbidden}` must be rejected"
        );
    }
}

#[test]
fn subprocess_argv_rejects_shell_metacharacters_traversal_control_and_secrets() {
    let safe_args: Vec<String> = [
        "--release",
        "--target=wasm32-unknown-unknown",
        "-O3",
        "--background",
        "scenes/level_01.ron",
    ]
    .into_iter()
    .map(str::to_owned)
    .collect();
    assert!(validate_argv(&safe_args).is_ok());

    let bad_meta = [
        "foo;rm -rf /",
        "foo|cat",
        "foo&&id",
        "$(whoami)",
        "`id`",
        "a>b",
        "a<b",
        "(sub)",
        "{a,b}",
        "back\\slash",
        "glob*",
        "glob?",
        "bang!",
        "'quoted'",
        "\"quoted\"",
    ];
    for arg in bad_meta {
        assert!(
            matches!(
                validate_argv(&[arg.to_owned()]),
                Err(DaemonError::UnsafeArgument { .. })
            ),
            "metacharacter arg `{arg}` must be rejected"
        );
    }

    for bad in [
        "",
        "../etc/passwd",
        "scenes/../../secret.ron",
        "--manifest-path=../Cargo.toml",
        "-o../out.wasm",
        "-P../evil.py",
        "bad\0nul",
        "bad\nnewline",
        "bad\rcr",
    ] {
        assert!(
            matches!(
                validate_argv(&[bad.to_owned()]),
                Err(DaemonError::UnsafeArgument { .. })
            ),
            "unsafe arg `{bad:?}` must be rejected"
        );
    }

    // Secrets containing newlines or metacharacters must hit SecretRejected first and never echo.
    let synthetic_secret = format!("{}0123456789abcdef;id", concat!("gh", "p_"));
    let secret_err =
        validate_argv(std::slice::from_ref(&synthetic_secret)).expect_err("must reject secret");
    assert!(matches!(secret_err, DaemonError::SecretRejected(_)));
    assert!(!secret_err.to_string().contains(&synthetic_secret));

    let synthetic_pem = format!("{}\nBODY", concat!("-----BEGIN ", "PRIVATE KEY-----"));
    let pem_err = validate_argv(std::slice::from_ref(&synthetic_pem)).expect_err("must reject PEM");
    assert!(matches!(pem_err, DaemonError::SecretRejected(_)));
    assert!(!pem_err.to_string().contains("BODY"));

    let too_many: Vec<String> = (0..=MAX_SUBPROCESS_ARGS)
        .map(|i| format!("arg{i}"))
        .collect();
    assert!(matches!(
        validate_argv(&too_many),
        Err(DaemonError::LimitExceeded { .. })
    ));
}

#[test]
fn subprocess_spec_rejects_symlink_escapes_and_bad_overrides() {
    let tmp = TempTestDir::new("c02-t1-sub");
    let workspace = tmp.path().join("ws");
    let outside = tmp.path().join("outside");
    fs::create_dir_all(&workspace).expect("create ws");
    fs::create_dir_all(&outside).expect("create outside");

    let link_wd = workspace.join("escape_dir");
    symlink(&outside, &link_wd).expect("create symlink");

    // Symlink working_dir inside workspace must be refused
    let spec = SubprocessSpec {
        binary: AllowedBinary::Cargo,
        binary_override: None,
        args: vec!["--version".into()],
        workspace_root: workspace.clone(),
        working_dir: link_wd,
        timeout_ms: 5_000,
    };
    assert!(matches!(
        spec.validate(),
        Err(DaemonError::SymlinkRefused(_))
    ));

    // Out-of-workspace working_dir must be refused
    let out_spec = SubprocessSpec {
        binary: AllowedBinary::Cargo,
        binary_override: None,
        args: vec!["--version".into()],
        workspace_root: workspace.clone(),
        working_dir: outside.clone(),
        timeout_ms: 5_000,
    };
    assert!(matches!(
        out_spec.validate(),
        Err(DaemonError::InvalidPath { .. })
    ));

    // Binary override pointing to a wrong name (/bin/sh) must be refused
    assert!(matches!(
        validate_binary_override(AllowedBinary::Blender, std::path::Path::new("/bin/sh")),
        Err(DaemonError::UnlistedBinary(_))
    ));

    // Non-executable binary override must be refused
    let non_exec = workspace.join("blender");
    fs::write(&non_exec, "#!/bin/sh\n").expect("write non-exec");
    fs::set_permissions(&non_exec, fs::Permissions::from_mode(0o600)).expect("chmod 0600");
    assert!(matches!(
        validate_binary_override(AllowedBinary::Blender, &non_exec),
        Err(DaemonError::InsecurePermissions { .. })
    ));

    // Symlink binary override must be refused
    let link_bin = outside.join("blender");
    symlink(&non_exec, &link_bin).expect("symlink blender");
    assert!(matches!(
        validate_binary_override(AllowedBinary::Blender, &link_bin),
        Err(DaemonError::SymlinkRefused(_))
    ));

    // Timeout out of bounds must be refused
    let bad_timeout = SubprocessSpec {
        binary: AllowedBinary::Cargo,
        binary_override: None,
        args: vec!["--version".into()],
        workspace_root: workspace.clone(),
        working_dir: workspace,
        timeout_ms: 10,
    };
    assert!(matches!(
        bad_timeout.validate(),
        Err(DaemonError::TimeoutBounds { .. })
    ));
}

#[test]
fn job_pool_enforces_concurrency_queue_caps_and_bounded_history() {
    assert!(
        JobPool::new(JobPoolConfig {
            max_workers: 0,
            max_queued: 4,
            max_history: 4,
        })
        .is_err()
    );
    assert!(
        JobPool::new(JobPoolConfig {
            max_workers: 2,
            max_queued: 0,
            max_history: 4,
        })
        .is_err()
    );

    let pool = JobPool::new(JobPoolConfig {
        max_workers: 2,
        max_queued: 2,
        max_history: 4,
    })
    .expect("create bounded job pool");

    let gate = Arc::new((Mutex::new(false), Condvar::new()));
    let started = Arc::new((Mutex::new(0usize), Condvar::new()));

    // Occupy both worker slots
    let mut ids = Vec::new();
    for i in 0..2 {
        let g = Arc::clone(&gate);
        let s = Arc::clone(&started);
        let id = pool
            .submit(JobKind::Bake, format!("worker-{i}"), move |_ctx| {
                {
                    let (lock, cv) = &*s;
                    let mut n = lock.lock().expect("lock started");
                    *n += 1;
                    cv.notify_all();
                }
                let (lock, cv) = &*g;
                let mut open = lock.lock().expect("lock gate");
                while !*open {
                    open = cv.wait(open).expect("wait gate");
                }
                Ok(JobOutcome {
                    exit_code: Some(0),
                    summary: "done".into(),
                })
            })
            .expect("submit active job");
        ids.push(id);
    }

    // Wait until both workers are actively running
    {
        let (lock, cv) = &*started;
        let mut n = lock.lock().expect("lock started");
        while *n < 2 {
            n = cv.wait(n).expect("wait started");
        }
    }

    // Fill the 2-slot queue
    for i in 0..2 {
        let id = pool
            .submit(JobKind::Build, format!("queued-{i}"), |_ctx| {
                Ok(JobOutcome {
                    exit_code: Some(0),
                    summary: "queued done".into(),
                })
            })
            .expect("submit queued job");
        ids.push(id);
    }

    // 5th job must fail closed with JobQueueFull
    let overflow = pool.submit(JobKind::Soak, "overflow", |_ctx| {
        Ok(JobOutcome {
            exit_code: Some(0),
            summary: "never".into(),
        })
    });
    assert!(matches!(
        overflow,
        Err(DaemonError::JobQueueFull { queued: 2, max: 2 })
    ));

    // Release workers and wait for completion
    {
        let (lock, cv) = &*gate;
        let mut open = lock.lock().expect("lock gate");
        *open = true;
        cv.notify_all();
    }

    for id in &ids {
        let rec = pool
            .wait_for_job(id, Duration::from_secs(3))
            .expect("wait job");
        assert_eq!(rec.status, JobStatus::Succeeded);
    }

    let stats = pool.stats();
    assert!(stats.peak_active <= 2);
    assert!(stats.peak_queued <= 2);
    assert_eq!(stats.rejected_total, 1);
    assert_eq!(stats.completed_total, 4);
    assert!(stats.retained_records <= 4);

    // Every emitted event must fit <= 4 KiB
    for ev in pool.recent_events() {
        assert!(ev.to_validated_json().is_ok());
    }

    // A panicking closure must mark the job Failed without losing a worker slot.
    let panic_id = pool
        .submit(JobKind::Soak, "panic-isolation", |_ctx| {
            panic!("simulated worker panic");
        })
        .expect("submit panicking job");
    let panic_rec = pool
        .wait_for_job(&panic_id, Duration::from_secs(2))
        .expect("wait panicking job");
    assert_eq!(panic_rec.status, JobStatus::Failed);
    assert_eq!(pool.stats().active, 0);

    let after_id = pool
        .submit(JobKind::Soak, "after-panic", |_ctx| {
            Ok(JobOutcome {
                exit_code: Some(0),
                summary: "recovered".into(),
            })
        })
        .expect("submit follow-up job");
    let after_rec = pool
        .wait_for_job(&after_id, Duration::from_secs(2))
        .expect("wait follow-up job");
    assert_eq!(after_rec.status, JobStatus::Succeeded);
}

#[test]
fn debounce_coalescer_and_broadcast_enforce_4kib_cap() {
    assert!(DebounceCoalescer::new(5).is_err());
    assert!(DebounceCoalescer::new(10_000).is_err());

    let mut changed = BTreeMap::new();
    for i in 0..500 {
        changed.insert(
            format!("assets/scenes/very_long_nested_directory_name_{i:04}/level_{i:04}.ron"),
            WatchEventKind::Modified,
        );
    }

    let broadcast = build_bounded_broadcast(7, 500, &changed, Vec::new(), None)
        .expect("build bounded broadcast");
    let bytes = broadcast.serialized_len().expect("serialized len");
    assert!(
        bytes <= MAX_EVENT_PAYLOAD_BYTES,
        "broadcast payload {bytes} exceeded 4 KiB cap"
    );
    assert!(broadcast.omitted_paths > 0);
    assert_eq!(
        broadcast.changed_paths.len() as u64 + broadcast.omitted_paths,
        500
    );
    assert!(broadcast.to_validated_json().is_ok());
}
