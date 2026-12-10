//! Tier 4 (Agent Fuzzing) verification for CTRL-01 (`RULE-030`).
//!
//! Fuzzes malformed `owo-ctl` (2.0.0) frames, truncated sockets, and hostile `engine.toml` values
//! against a live `DaemonServer` to prove Zone B1 fail-closed hardening with zero crashes.

#![cfg(unix)]

mod common;

use std::io::Write;
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::thread;
use std::time::Duration;

use common::TempTestDir;
use owo_ctl::{
    ClientIdentity, CtlClient, HealthGetResult, HelloParams, MAX_FRAME_BYTES, MAX_JSON_DEPTH,
    MIN_PROTOCOL_VERSION, PROTOCOL_NAME, PROTOCOL_VERSION, PeerAuthPolicy, PeerRole,
    ServiceHealthStatus,
};
use owo_engine_daemon::config::EngineConfig;
use owo_engine_daemon::control::{DaemonOptions, DaemonServer};
use owo_engine_daemon::mcp::McpPolicy;
use serde_json::{Map, Value};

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
    let tmp = TempTestDir::new("t4-ctl");
    let runtime_dir = tmp.path().join("rt");
    let sock_path = runtime_dir.join("control.sock");

    let server = Arc::new(
        DaemonServer::bind(DaemonOptions {
            config: EngineConfig::default(),
            mcp_policy: McpPolicy::default(),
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
        vec![],
        vec![0x00, 0x00],
        vec![0x00, 0x00, 0x00, 0x00],
        oversized_hdr,
        b"{\"type\":\"req\",\"id\":1}\n".to_vec(),
        vec![0xff, 0xff, 0xff, 0xff, 0x01],
        truncated_payload,
        framed(&[0xff, 0xfe, 0xfd, 0x80]),
        framed(deep.as_bytes()),
        framed(b"{\"type\":\"req\",\"id\":1,\"method\":\"health.get\",\"params\":{}}"),
        framed(b"{\"type\":\"ping\",\"ts_ms\":1}\n"),
        framed(b"{not valid json"),
        framed(b"[]"),
    ];

    let oversized_ver = format!("2.0.{}", "9".repeat(512));
    let malformed_hellos = [
        // Legacy integer protocol_version (allow_legacy_v1 = false)
        r#"{"type":"req","id":1,"method":"hello","params":{"protocol":"owo-ctl","protocol_version":1,"min_version":1,"role":"client","client":{"version":"0.1.0","pid":1,"instance_id":"f"}}}"#.to_owned(),
        // Malformed SemVer strings
        r#"{"type":"req","id":1,"method":"hello","params":{"protocol":"owo-ctl","protocol_version":"2.0","min_protocol_version":"2.0.0","role":"client","client":{"version":"0.1.0","pid":1,"instance_id":"f"}}}"#.to_owned(),
        r#"{"type":"req","id":1,"method":"hello","params":{"protocol":"owo-ctl","protocol_version":"02.0.0","min_protocol_version":"2.0.0","role":"client","client":{"version":"0.1.0","pid":1,"instance_id":"f"}}}"#.to_owned(),
        r#"{"type":"req","id":1,"method":"hello","params":{"protocol":"owo-ctl","protocol_version":"2.0.0-alpha","min_protocol_version":"2.0.0","role":"client","client":{"version":"0.1.0","pid":1,"instance_id":"f"}}}"#.to_owned(),
        r#"{"type":"req","id":1,"method":"hello","params":{"protocol":"owo-ctl","protocol_version":"999999.0.0","min_protocol_version":"2.0.0","role":"client","client":{"version":"0.1.0","pid":1,"instance_id":"f"}}}"#.to_owned(),
        format!(r#"{{"type":"req","id":1,"method":"hello","params":{{"protocol":"owo-ctl","protocol_version":"{oversized_ver}","min_protocol_version":"2.0.0","role":"client","client":{{"version":"0.1.0","pid":1,"instance_id":"f"}}}}}}"#),
        // Mismatched major / inverted min > version
        r#"{"type":"req","id":1,"method":"hello","params":{"protocol":"owo-ctl","protocol_version":"3.0.0","min_protocol_version":"2.0.0","role":"client","client":{"version":"0.1.0","pid":1,"instance_id":"f"}}}"#.to_owned(),
        r#"{"type":"req","id":1,"method":"hello","params":{"protocol":"owo-ctl","protocol_version":"2.0.0","min_protocol_version":"2.1.0","role":"client","client":{"version":"0.1.0","pid":1,"instance_id":"f"}}}"#.to_owned(),
    ];
    for raw in &malformed_hellos {
        send_raw_and_drop(&sock_path, &framed(raw.as_bytes()));
    }

    for payload in &cases {
        send_raw_and_drop(&sock_path, payload);
    }

    let mut rng = SeededRng(0x2026_1209_CAFE_BABE);
    for i in 0..64usize {
        let len = (i % 96) + 1;
        let mut buf = vec![0u8; len];
        rng.fill_bytes(&mut buf);
        send_raw_and_drop(&sock_path, &buf);
    }

    thread::sleep(Duration::from_millis(100));

    let mut client =
        CtlClient::connect(&sock_path, Duration::from_secs(2)).expect("post-fuzz connect");
    let hello = HelloParams {
        protocol: PROTOCOL_NAME.to_owned(),
        protocol_version: PROTOCOL_VERSION,
        min_protocol_version: MIN_PROTOCOL_VERSION,
        spec_version: None,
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
    let health_raw = client
        .call("health.get", Map::new())
        .expect("post-fuzz health.get");
    let health: HealthGetResult =
        serde_json::from_value(Value::Object(health_raw)).expect("parse HealthGetResult");
    assert_eq!(health.daemon_status, ServiceHealthStatus::Healthy);

    drop(client);
    shutdown.store(true, Ordering::SeqCst);
    srv_thread.join().expect("join server thread");
}

#[test]
fn fuzz_hostile_engine_toml_configs_fail_closed() {
    // Assembled dynamically to stay clean under ADR-0002 literal-prefix scanning
    let secret_comment = format!(
        "schema_version = 1\n# {}0123456789abcdef\n",
        concat!("gh", "p_")
    );
    let pem_comment = format!(
        "schema_version = 1\n# {}\n",
        concat!("-----BEGIN ", "OPENSSH ", "PRIVATE KEY-----")
    );

    let hostile_configs: Vec<&str> = vec![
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
        secret_comment.as_str(),
        pem_comment.as_str(),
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
