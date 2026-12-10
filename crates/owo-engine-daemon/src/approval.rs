//! Pillar 5 Micro-Approval Card store for Tier-3 privileged engine commands
//! (`baseline_update`, `build_publish_wasm`, `config_write`).
//!
//! Enforces:
//! - Single-use approval tokens bound to `(command, canonical_args_digest)`.
//! - Fail-closed rejection of missing, malformed, unknown, forged, unconfirmed, mismatched, or replayed tokens.
//! - Bounded card retention (`MAX_PENDING_APPROVALS`) to prevent memory exhaustion under fuzzing.

use std::collections::{BTreeMap, VecDeque};
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};

use owo_ctl::{ErrorCode, ErrorObject, is_valid_approval_id};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::limits::lock_unpoisoned;

/// Maximum retained approval cards in memory.
pub const MAX_PENDING_APPROVALS: usize = 256;

/// Staged Pillar 5 Micro-Approval Card record.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApprovalCard {
    pub approval_id: String,
    pub command: String,
    pub args_digest: String,
    pub confirmed: bool,
    pub preview: Value,
}

/// Thread-safe, bounded store for Pillar 5 Micro-Approval Cards.
#[derive(Debug)]
pub struct ApprovalStore {
    next_seq: AtomicU64,
    cards: Mutex<ApprovalState>,
}

#[derive(Debug, Default)]
struct ApprovalState {
    by_id: BTreeMap<String, ApprovalCard>,
    order: VecDeque<String>,
}

impl Default for ApprovalStore {
    fn default() -> Self {
        Self::new()
    }
}

impl ApprovalStore {
    /// Creates an empty bounded [`ApprovalStore`].
    #[must_use]
    pub fn new() -> Self {
        Self {
            next_seq: AtomicU64::new(0),
            cards: Mutex::new(ApprovalState::default()),
        }
    }

    /// Stages a new unconfirmed Micro-Approval Card bound to `(command, args)`.
    #[must_use]
    pub fn stage(&self, command: &str, args: &Map<String, Value>, preview: Value) -> ApprovalCard {
        let seq = self.next_seq.fetch_add(1, Ordering::SeqCst) + 1;
        let args_digest = canonical_args_digest(command, args);
        let prefix = &args_digest[..16];
        let approval_id = format!("apr_{seq:016x}{prefix}");

        let card = ApprovalCard {
            approval_id: approval_id.clone(),
            command: command.to_owned(),
            args_digest,
            confirmed: false,
            preview,
        };

        let mut guard = lock_unpoisoned(&self.cards);
        guard.by_id.insert(approval_id.clone(), card.clone());
        guard.order.push_back(approval_id);
        while guard.order.len() > MAX_PENDING_APPROVALS {
            if let Some(oldest) = guard.order.pop_front() {
                guard.by_id.remove(&oldest);
            }
        }
        card
    }

    /// Marks an existing staged Micro-Approval Card as human-confirmed.
    pub fn confirm(&self, approval_id: &str) -> Result<ApprovalCard, ErrorObject> {
        if !is_valid_approval_id(approval_id) {
            return Err(ErrorObject::new(
                ErrorCode::InvalidParams,
                "invalid approval_id format",
            ));
        }
        let mut guard = lock_unpoisoned(&self.cards);
        let Some(card) = guard.by_id.get_mut(approval_id) else {
            return Err(ErrorObject::new(
                ErrorCode::Unauthorized,
                "unknown or expired approval_id",
            ));
        };
        card.confirmed = true;
        Ok(card.clone())
    }

    /// Verifies and consumes a single-use approval token for `(command, args)`.
    ///
    /// Fails closed on:
    /// - Malformed syntax (not matching `^apr_[0-9a-f]{16,64}$`)
    /// - Unknown or already-consumed (replayed) token
    /// - Unconfirmed card
    /// - Command or argument digest mismatch (prevents cross-command token forgery)
    pub fn verify_and_consume(
        &self,
        token: &str,
        command: &str,
        args: &Map<String, Value>,
    ) -> Result<ApprovalCard, ErrorObject> {
        if !is_valid_approval_id(token) {
            return Err(ErrorObject::new(
                ErrorCode::Unauthorized,
                format!("forged or malformed approval token for `{command}`"),
            ));
        }

        let expected_digest = canonical_args_digest(command, args);
        let mut guard = lock_unpoisoned(&self.cards);

        let Some(card) = guard.by_id.get(token) else {
            return Err(ErrorObject::new(
                ErrorCode::Unauthorized,
                format!("unknown, forged, or already-used approval token for `{command}`"),
            ));
        };

        if !card.confirmed {
            return Err(ErrorObject::new(
                ErrorCode::ApprovalRequired,
                format!("approval card `{token}` for `{command}` has not been confirmed"),
            )
            .with_approval_id(token.to_owned()));
        }

        if card.command != command || card.args_digest != expected_digest {
            return Err(ErrorObject::new(
                ErrorCode::Unauthorized,
                format!(
                    "approval token `{token}` is not valid for `{command}` with these arguments"
                ),
            ));
        }

        let consumed = guard.by_id.remove(token).ok_or_else(|| {
            ErrorObject::new(
                ErrorCode::Unauthorized,
                format!("approval token `{token}` could not be consumed"),
            )
        })?;
        guard.order.retain(|id| id != token);
        Ok(consumed)
    }

    /// Returns a snapshot of a staged approval card by ID, if present.
    #[must_use]
    pub fn get(&self, approval_id: &str) -> Option<ApprovalCard> {
        lock_unpoisoned(&self.cards).by_id.get(approval_id).cloned()
    }
}

/// Computes a deterministic 64-hex digest binding a command name and canonicalized arguments.
#[must_use]
pub fn canonical_args_digest(command: &str, args: &Map<String, Value>) -> String {
    let canonical = canonicalize_json(&Value::Object(args.clone()));
    let payload = serde_json::to_vec(&canonical).unwrap_or_default();
    let mut h: [u64; 4] = [
        0xcbf2_9ce4_8422_2325,
        0x1000_0000_01b3_0001,
        0x9e37_79b9_7f4a_7c15,
        0xbf58_476d_1ce4_e5b9,
    ];
    for (idx, &b) in command
        .as_bytes()
        .iter()
        .chain(std::iter::once(&0u8))
        .chain(payload.iter())
        .enumerate()
    {
        let lane = idx & 3;
        h[lane] ^= u64::from(b);
        h[lane] = h[lane].wrapping_mul(0x0000_0100_0000_01b3);
    }
    format!("{:016x}{:016x}{:016x}{:016x}", h[0], h[1], h[2], h[3])
}

fn canonicalize_json(val: &Value) -> Value {
    match val {
        Value::Object(map) => {
            let mut sorted: BTreeMap<String, Value> = BTreeMap::new();
            for (k, v) in map {
                sorted.insert(k.clone(), canonicalize_json(v));
            }
            let mut out = Map::new();
            for (k, v) in sorted {
                out.insert(k, v);
            }
            Value::Object(out)
        }
        Value::Array(items) => Value::Array(items.iter().map(canonicalize_json).collect()),
        other => other.clone(),
    }
}
