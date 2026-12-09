//! Tier 4 (Agent Fuzzing) verification for CTRL-01 (`RULE-030`).
//!
//! Fuzzes malformed `owo-ctl/v1` frames, truncated sockets, and hostile `engine.toml` values
//! against a live `DaemonServer` to prove Zone B1 fail-closed hardening with zero crashes.

#![cfg(unix)]

use std::fs;
use std::io::Write;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::thread;
use std::time::Duration;

use owo_ctl::{
    ClientIdentity, CtlClient, HelloParams, MAX_FRAME_BYTES, MAX_JSON_DEPTH, PROTOCOL_NAME,
    PROTOCOL_VERSION, PeerAuthPolicy, PeerRole,
};
use owo_engine_daemon::config::EngineConfig;
use owo_engine_daemon::control::{DaemonOptions, DaemonServer};
use serde_json::{Map, Value};

static COUNTER: AtomicU64 = AtomicU64::new(0);

struct TempTestDir(PathBuf);

impl TempTestDir {
    fn new(tag: &str) -> Self {
        let base = owo_ctl::darwin_user_temp_dir().unwrap_or_else(std::env::temp_dir);
        let id = COUNTER.fetch_add(1, Ordering::SeqCst);
        let dir = base.join(format!("oe-t4-{tag}-{}-{id}", std::process::id()));
        fs::create_dir_all(&dir).expect("create temp test dir");
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o700)).expect("chmod 0700");
        Self(dir)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempTestDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// Deterministic xorshift64* PRNG for reproducible fuzz corpora.
struct SeededRng(u64);

impl SeededRng {
    fn next_u64(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.0 = x;
        x.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }

    fn fill_bytes(&mut self, buf: &mut [u8]) {
        for chunk in buf.chunks_mut(8) {
            let v = self.next_u64().to_le_bytes();
            let n = chunk.len();
            chunk.copy_from_slice(&v[..n]);
        }
    }
}

fn send_raw_and_drop(sock_path: &Path, bytes: &[u8]) {
    if let Ok(mut stream) = UnixStream::connect(sock_path) {
        let _ = stream.set_write_timeout(Some(Duration::from_millis(500)));
        let _ = stream.write_all(bytes);
        let _ = stream.flush();
    }
}

fn framed(payload: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(4 + payload.len());
    out.extend_from_slice(&(payload.len() as u32).to_be_bytes());
    out.extend_from_slice(payload);
    out
}

#[test]
fn fuzz_malformed_frames_and_truncated_sockets_fail_closed_without_crash() {
    let tmp = TempTestDir::new("fuzz-ctl");
    let runtime_dir = tmp.path().join("rt");
    let sock_path = runtime_dir.join("control.sock");

    let server = Arc::new(
        DaemonServer::bind(DaemonOptions {
            config: EngineConfig::default(),
            runtime_dir,
            control_socket_path: sock_path.clone(),
            owod_socket_path: None,
            peer_policy: PeerAuthPolicy::default(),
        })
        .expect("bind DaemonServer"),
    );
    let shutdown = server.shutdown_handle();
    let srv_thread = {
        let srv = Arc::clone(&server);
        thread::spawn(move || srv.run().expect("server run"))
    };

    // 1. Structured adversarial wire frames
    let mut deep = String::new();
    for _ in 0..(MAX_JSON_DEPTH + 10) {
        deep.push_str("{\"a\":");
    }
    deep.push('1');
    for _ in 0..(MAX_JSON_DEPTH + 10) {
        deep.push('}');
    }

    let mut oversized_hdr = Vec::new();
    oversized_hdr.extend_from_slice(&((MAX_FRAME_BYTES as u32) + 1).to_be_bytes());
    oversized_hdr.extend_from_slice(b"{}");

    let mut truncated_payload = Vec::new();
    truncated_payload.extend_from_slice(&128u32.to_be_bytes());
    truncated_payload.extend_from_slice(b"{\"type\":\"req\"");

    let cases: Vec<Vec<u8>> = vec![
        vec![],                                                   // immediate EOF
        vec![0x00, 0x00],                                         // truncated 4-byte header
        vec![0x00, 0x00, 0x00, 0x00],                             // zero-length frame
        oversized_hdr,                                            // > 256 KiB before allocation
        b"{\"type\":\"req\",\"id\":1}\n".to_vec(),                // NDJSON cross-talk
        vec![0xff, 0xff, 0xff, 0xff, 0x01],                       // u32::MAX frame header
        truncated_payload,                                        // truncated payload EOF
        framed(&[0xff, 0xfe, 0xfd, 0x80]),                        // invalid UTF-8
        framed(deep.as_bytes()),                                  // JSON depth > 64
        framed(b"{\"type\":\"req\",\"id\":1,\"method\":\"health.get\",\"params\":{}}"), // pre-hello
        framed(b"{\"type\":\"ping\",\"ts_ms\":1}\n"),             // trailing newline
        framed(b"{not valid json"),                               // malformed JSON
        framed(b"[]"),                                            // non-object root
    ];

    for payload in &cases {
        send_raw_and_drop(&sock_path, payload);
    }

    // 2. Seeded random byte corpus (64 hostile connections)
    let mut rng = SeededRng(0x2026_1209_CAFE_BABE);
    for i in 0..64usize {
        let len = (i % 96) + 1;
        let mut buf = vec![0u8; len];
        rng.fill_bytes(&mut buf);
        send_raw_and_drop(&sock_path, &buf);
    }

    // Brief settle so worker threads finish closing hostile connections
    thread::sleep(Duration::from_millis(100));

    // 3. Verify daemon is 100% healthy and responsive after the fuzz barrage
    let mut client =
        CtlClient::connect(&sock_path, Duration::from_secs(2)).expect("post-fuzz connect");
    let hello = HelloParams {
        protocol: PROTOCOL_NAME.to_owned(),
        protocol_version: PROTOCOL_VERSION,
        min_version: PROTOCOL_VERSION,
        max_frame_bytes: 262_144,
        role: PeerRole::Client,
        client: ClientIdentity {
            service_id: None,
            version: "0.1.0".into(),
            pid: std::process::id(),
            instance_id: "post-fuzz-health".into(),
        },
        capabilities: vec![],
    };
    client.handshake(&hello).expect("post-fuzz handshake");
    let health = client.call("health.get", Map::new()).expect("post-fuzz health.get");
    assert_eq!(health.get("status").and_then(Value::as_str), Some("healthy"));

    drop(client);
    shutdown.store(true, Ordering::SeqCst);
    srv_thread.join().expect("join server thread");
}

#[test]
fn fuzz_hostile_engine_toml_configs_fail_closed() {
    let hostile_configs = [
        "",
        "schema_version = 0\n",
        "schema_version = 999\n",
        "schema_version = \"1\"\n",
        "schema_version = 1\nlocal_only = false\n",
        "schema_version = 1\n[telemetry]\nlocal_only = false\n",
        "schema_version = 1\ncontrol_socket_path = \"../evil.sock\"\n",
        "schema_version = 1\ncontrol_socket_path = \"/tmp//evil.sock\"\n",
        "schema_version = 1\ncontrol_socket_path = \"/tmp/evil\\u0000.sock\"\n",
        "schema_version = 1\ncontrol_socket_path = \"relative/control.sock\"\n",
        "schema_version = 1\n[blender]\nbinary_path = \"~/../../bin/sh\"\n",
        "schema_version = 1\n[blender]\ntimeout_secs = 0\n",
        "schema_version = 1\n[blender]\ntimeout_secs = 601\n",
        "schema_version = 1\n[sim]\ntick_rate_hz = 14\n",
        "schema_version = 1\n[sim]\ntick_rate_hz = 241\n",
        "schema_version = 1\n[sim]\nmax_entities = 63\n",
        "schema_version = 1\n[sim]\nmax_entities = 65537\n",
        "schema_version = 1\n[sim]\nrhai_max_operations = 999\n",
        "schema_version = 1\n[sim]\nrhai_max_call_depth = 65\n",
        "schema_version = 1\n[render]\ntarget_fps = 29\n",
        "schema_version = 1\n[render]\ninternal_width = 159\n",
        "schema_version = 1\n[render]\ninternal_height = 1081\n",
        "schema_version = 1\n[render]\nmax_visible_tris = 60001\n",
        "schema_version = 1\n[render]\nframe_decode_budget_ms = 9\n",
        "schema_version = 1\n[telemetry]\njsonl_path = \"/var/../etc/passwd\"\n",
        "schema_version = 1\n[telemetry]\nmax_file_mb = 257\n",
        "schema_version = 1\n[telemetry]\nflush_interval_ms = 50\n",
        "schema_version = 1\nunknown_field = \"exploit\"\n",
        "schema_version = 1\n# ghp_0123456789abcdef0123456789abcdef0123\n",
        "schema_version = 1\n# -----BEGIN OPENSSH PRIVATE KEY-----\n",
        "[[broken toml syntax",
    ];

    for (idx, raw) in hostile_configs.iter().enumerate() {
        let res = EngineConfig::parse_toml(raw);
        assert!(
            res.is_err(),
            "hostile config case #{idx} unexpectedly passed:\n{raw}"
        );
    }
}
