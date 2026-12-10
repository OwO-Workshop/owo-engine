//! Bounded async `job_id` worker pool for builds, bakes, soaks, and allowlisted subprocesses.
//!
//! Enforces:
//! - Hard caps on worker concurrency (`1..=16`), queued depth (`1..=256`), and completed history
//! - Fail-closed rejection (`DaemonError::JobQueueFull`) when the queue is saturated
//! - Cooperative and hard cancellation with zero orphaned subprocesses
//! - Panic isolation so a panicking job closure marks itself `Failed` without losing a worker slot
//! - `<= 4 KiB` `engine.job.state` event broadcasts validated against `RULE-036` secrets.

use std::collections::{BTreeMap, VecDeque};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, mpsc};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::error::DaemonError;
use crate::limits::{
    contains_secret_pattern, duration_to_ms, lock_unpoisoned, sanitize_text, truncate_utf8,
    validate_event_payload,
};
use crate::subprocess::{SubprocessSpec, run_subprocess};

/// Default worker concurrency for [`JobPool`].
pub const DEFAULT_MAX_WORKERS: usize = 4;

/// Hard upper bound on [`JobPool`] worker threads.
pub const MAX_JOB_WORKERS: usize = 16;

/// Default maximum queued (not-yet-running) jobs.
pub const DEFAULT_MAX_QUEUED_JOBS: usize = 32;

/// Hard upper bound on queued jobs.
pub const MAX_QUEUED_JOBS: usize = 256;

/// Default maximum retained terminal job records.
pub const DEFAULT_MAX_HISTORY_JOBS: usize = 256;

/// Hard upper bound on retained terminal job records.
pub const MAX_JOB_HISTORY: usize = 1_024;

/// Maximum retained `engine.job.state` events in the pool's ring buffer.
pub const MAX_RETAINED_JOB_EVENTS: usize = 256;

/// Maximum byte length of a job label / summary / error field inside an event payload.
const MAX_JOB_TEXT_BYTES: usize = 512;

/// Canonical `owo-ctl/v1` event topic for job lifecycle transitions.
pub const JOB_STATE_EVENT_TOPIC: &str = "engine.job.state";

/// Bounded configuration for [`JobPool`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct JobPoolConfig {
    pub max_workers: usize,
    pub max_queued: usize,
    pub max_history: usize,
}

impl Default for JobPoolConfig {
    fn default() -> Self {
        Self {
            max_workers: DEFAULT_MAX_WORKERS,
            max_queued: DEFAULT_MAX_QUEUED_JOBS,
            max_history: DEFAULT_MAX_HISTORY_JOBS,
        }
    }
}

impl JobPoolConfig {
    /// Validates pool bounds fail-closed.
    pub fn validate(&self) -> Result<(), DaemonError> {
        if self.max_workers == 0 || self.max_workers > MAX_JOB_WORKERS {
            return Err(DaemonError::ConfigValidation {
                field: "job_pool.max_workers".into(),
                reason: format!(
                    "value {} out of allowed range 1..={MAX_JOB_WORKERS}",
                    self.max_workers
                ),
            });
        }
        if self.max_queued == 0 || self.max_queued > MAX_QUEUED_JOBS {
            return Err(DaemonError::ConfigValidation {
                field: "job_pool.max_queued".into(),
                reason: format!(
                    "value {} out of allowed range 1..={MAX_QUEUED_JOBS}",
                    self.max_queued
                ),
            });
        }
        if self.max_history == 0 || self.max_history > MAX_JOB_HISTORY {
            return Err(DaemonError::ConfigValidation {
                field: "job_pool.max_history".into(),
                reason: format!(
                    "value {} out of allowed range 1..={MAX_JOB_HISTORY}",
                    self.max_history
                ),
            });
        }
        Ok(())
    }
}

/// Logical class of background daemon job.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum JobKind {
    Build,
    Bake,
    Soak,
    Subprocess,
}

/// Lifecycle state of a tracked job.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum JobStatus {
    Queued,
    Running,
    Succeeded,
    Failed,
    Cancelled,
}

impl JobStatus {
    /// Returns `true` when the job has reached a final state.
    #[must_use]
    pub const fn is_terminal(self) -> bool {
        matches!(self, Self::Succeeded | Self::Failed | Self::Cancelled)
    }
}

/// Point-in-time record of a submitted job.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct JobRecord {
    pub job_id: String,
    pub kind: JobKind,
    pub label: String,
    pub status: JobStatus,
    pub exit_code: Option<i32>,
    pub summary: Option<String>,
    pub error: Option<String>,
}

/// `<= 4 KiB` `engine.job.state` notification emitted on every job state transition.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct JobStateEvent {
    pub topic: String,
    pub job_id: String,
    pub kind: JobKind,
    pub status: JobStatus,
    pub summary: Option<String>,
    pub error: Option<String>,
}

impl JobStateEvent {
    /// Serializes this event to JSON and verifies it meets the `<= 4 KiB` and `RULE-036` caps.
    pub fn to_validated_json(&self) -> Result<Value, DaemonError> {
        let value = serde_json::to_value(self)
            .map_err(|err| DaemonError::ConfigParse(format!("serialize JobStateEvent: {err}")))?;
        let _ = validate_event_payload(&value)?;
        Ok(value)
    }
}

/// Successful completion payload returned by a job closure.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JobOutcome {
    pub exit_code: Option<i32>,
    pub summary: String,
}

/// Execution context passed to each running job.
#[derive(Debug, Clone)]
pub struct JobContext {
    pub job_id: String,
    cancel: Arc<AtomicBool>,
}

impl JobContext {
    /// Returns `true` if cancellation (or pool shutdown) has been requested for this job.
    #[must_use]
    pub fn is_cancelled(&self) -> bool {
        self.cancel.load(Ordering::SeqCst)
    }

    /// Borrow the underlying cancellation flag (e.g. to pass into [`run_subprocess`]).
    #[must_use]
    pub fn cancel_flag(&self) -> &AtomicBool {
        &self.cancel
    }
}

/// Live telemetry counters for [`JobPool`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct JobPoolStats {
    pub max_workers: usize,
    pub max_queued: usize,
    pub active: usize,
    pub queued: usize,
    pub retained_records: usize,
    pub submitted_total: u64,
    pub rejected_total: u64,
    pub completed_total: u64,
    pub cancelled_total: u64,
    pub peak_active: usize,
    pub peak_queued: usize,
}

type BoxedJobFn = Box<dyn FnOnce(&JobContext) -> Result<JobOutcome, DaemonError> + Send + 'static>;

struct QueuedJob {
    job_id: String,
    kind: JobKind,
    cancel: Arc<AtomicBool>,
    task: BoxedJobFn,
}

struct PoolState {
    queue: VecDeque<QueuedJob>,
    active_workers: usize,
    records: BTreeMap<String, JobRecord>,
    completed_order: VecDeque<String>,
    cancel_flags: BTreeMap<String, Arc<AtomicBool>>,
    events: VecDeque<JobStateEvent>,
    subscribers: Vec<mpsc::SyncSender<JobStateEvent>>,
    shutdown: bool,
    submitted_total: u64,
    rejected_total: u64,
    completed_total: u64,
    cancelled_total: u64,
    peak_active: usize,
    peak_queued: usize,
}

struct JobPoolInner {
    config: JobPoolConfig,
    next_id: AtomicU64,
    state: Mutex<PoolState>,
    work_cv: Condvar,
    done_cv: Condvar,
}

/// Bounded worker pool executing async `job_id` builds, bakes, soaks, and argv subprocesses.
pub struct JobPool {
    inner: Arc<JobPoolInner>,
    workers: Mutex<Vec<JoinHandle<()>>>,
}

impl JobPool {
    /// Spawns a bounded worker pool with `config.max_workers` threads.
    pub fn new(config: JobPoolConfig) -> Result<Self, DaemonError> {
        config.validate()?;

        let inner = Arc::new(JobPoolInner {
            config,
            next_id: AtomicU64::new(0),
            state: Mutex::new(PoolState {
                queue: VecDeque::new(),
                active_workers: 0,
                records: BTreeMap::new(),
                completed_order: VecDeque::new(),
                cancel_flags: BTreeMap::new(),
                events: VecDeque::new(),
                subscribers: Vec::new(),
                shutdown: false,
                submitted_total: 0,
                rejected_total: 0,
                completed_total: 0,
                cancelled_total: 0,
                peak_active: 0,
                peak_queued: 0,
            }),
            work_cv: Condvar::new(),
            done_cv: Condvar::new(),
        });

        let mut workers = Vec::with_capacity(config.max_workers);
        for idx in 0..config.max_workers {
            let worker_inner = Arc::clone(&inner);
            match thread::Builder::new()
                .name(format!("owo-engined-job-{idx}"))
                .spawn(move || worker_loop(&worker_inner))
            {
                Ok(handle) => workers.push(handle),
                Err(err) => {
                    // Cleanly shut down and join any workers already spawned.
                    {
                        let mut guard = lock_unpoisoned(&inner.state);
                        guard.shutdown = true;
                        inner.work_cv.notify_all();
                    }
                    for h in workers {
                        let _ = h.join();
                    }
                    return Err(DaemonError::io("spawn job pool worker", err));
                }
            }
        }

        Ok(Self {
            inner,
            workers: Mutex::new(workers),
        })
    }

    /// Submits a bounded background job, returning its unique `job_id` immediately.
    ///
    /// Fails closed with [`DaemonError::JobQueueFull`] if `queued >= max_queued`.
    pub fn submit<F>(
        &self,
        kind: JobKind,
        label: impl Into<String>,
        task: F,
    ) -> Result<String, DaemonError>
    where
        F: FnOnce(&JobContext) -> Result<JobOutcome, DaemonError> + Send + 'static,
    {
        let raw_label = label.into();
        if contains_secret_pattern(&raw_label) {
            return Err(DaemonError::SecretRejected("job.label".into()));
        }
        let safe_label = truncate_utf8(&raw_label, MAX_JOB_TEXT_BYTES);

        let mut guard = lock_unpoisoned(&self.inner.state);
        if guard.shutdown {
            return Err(DaemonError::JobCancelled("job_pool_shutdown".into()));
        }
        if guard.queue.len() >= self.inner.config.max_queued {
            guard.rejected_total = guard.rejected_total.saturating_add(1);
            return Err(DaemonError::JobQueueFull {
                queued: guard.queue.len(),
                max: self.inner.config.max_queued,
            });
        }

        let seq = self.inner.next_id.fetch_add(1, Ordering::Relaxed) + 1;
        let job_id = format!("job_{seq:016x}");
        let cancel = Arc::new(AtomicBool::new(false));

        let record = JobRecord {
            job_id: job_id.clone(),
            kind,
            label: safe_label,
            status: JobStatus::Queued,
            exit_code: None,
            summary: None,
            error: None,
        };

        guard.records.insert(job_id.clone(), record);
        guard
            .cancel_flags
            .insert(job_id.clone(), Arc::clone(&cancel));
        guard.queue.push_back(QueuedJob {
            job_id: job_id.clone(),
            kind,
            cancel,
            task: Box::new(task),
        });
        guard.submitted_total = guard.submitted_total.saturating_add(1);
        if guard.queue.len() > guard.peak_queued {
            guard.peak_queued = guard.queue.len();
        }

        emit_job_event(
            &mut guard,
            JobStateEvent {
                topic: JOB_STATE_EVENT_TOPIC.into(),
                job_id: job_id.clone(),
                kind,
                status: JobStatus::Queued,
                summary: None,
                error: None,
            },
        );
        self.inner.work_cv.notify_one();

        Ok(job_id)
    }

    /// Validates `spec` eagerly and submits it as an argv-only subprocess job.
    pub fn submit_subprocess(
        &self,
        kind: JobKind,
        label: impl Into<String>,
        spec: SubprocessSpec,
    ) -> Result<String, DaemonError> {
        let _ = spec.validate()?;
        self.submit(kind, label, move |ctx| {
            let output = run_subprocess(&spec, Some(ctx.cancel_flag()))?;
            if output.exit_code == 0 {
                Ok(JobOutcome {
                    exit_code: Some(0),
                    summary: format!(
                        "{} exited 0 in {} ms",
                        spec.binary.as_str(),
                        output.elapsed_ms
                    ),
                })
            } else {
                Err(DaemonError::SubprocessFailed {
                    binary: spec.binary.as_str().to_owned(),
                    exit_code: output.exit_code,
                    stderr: truncate_utf8(&output.stderr, MAX_JOB_TEXT_BYTES),
                })
            }
        })
    }

    /// Requests cancellation of a queued or running job.
    ///
    /// Queued jobs transition to [`JobStatus::Cancelled`] immediately and never execute;
    /// running jobs observe `ctx.is_cancelled() == true` and kill/reap any active subprocess.
    pub fn cancel(&self, job_id: &str) -> Result<JobStatus, DaemonError> {
        let mut guard = lock_unpoisoned(&self.inner.state);
        let status = guard
            .records
            .get(job_id)
            .map(|r| r.status)
            .ok_or_else(|| DaemonError::JobNotFound(job_id.to_owned()))?;

        if status.is_terminal() {
            return Ok(status);
        }

        if let Some(flag) = guard.cancel_flags.get(job_id) {
            flag.store(true, Ordering::SeqCst);
        }

        if status == JobStatus::Queued {
            if let Some(pos) = guard.queue.iter().position(|j| j.job_id == job_id) {
                let _ = guard.queue.remove(pos);
            }
            record_terminal(
                &mut guard,
                self.inner.config.max_history,
                job_id,
                JobStatus::Cancelled,
                None,
                None,
                Some("cancelled before start".into()),
            );
            self.inner.done_cv.notify_all();
            return Ok(JobStatus::Cancelled);
        }

        Ok(JobStatus::Running)
    }

    /// Returns a snapshot of `job_id`'s current record, if still retained in bounded history.
    #[must_use]
    pub fn get(&self, job_id: &str) -> Option<JobRecord> {
        lock_unpoisoned(&self.inner.state)
            .records
            .get(job_id)
            .cloned()
    }

    /// Returns all retained job records in deterministic `job_id` order, optionally filtered by status.
    #[must_use]
    pub fn list(&self, status_filter: Option<JobStatus>) -> Vec<JobRecord> {
        let guard = lock_unpoisoned(&self.inner.state);
        guard
            .records
            .values()
            .filter(|rec| status_filter.is_none_or(|want| rec.status == want))
            .cloned()
            .collect()
    }

    /// Returns current bounded resource and throughput statistics.
    #[must_use]
    pub fn stats(&self) -> JobPoolStats {
        let guard = lock_unpoisoned(&self.inner.state);
        JobPoolStats {
            max_workers: self.inner.config.max_workers,
            max_queued: self.inner.config.max_queued,
            active: guard.active_workers,
            queued: guard.queue.len(),
            retained_records: guard.records.len(),
            submitted_total: guard.submitted_total,
            rejected_total: guard.rejected_total,
            completed_total: guard.completed_total,
            cancelled_total: guard.cancelled_total,
            peak_active: guard.peak_active,
            peak_queued: guard.peak_queued,
        }
    }

    /// Subscribes to `<= 4 KiB` `engine.job.state` transition broadcasts on a bounded channel.
    #[must_use]
    pub fn subscribe(&self, capacity: usize) -> mpsc::Receiver<JobStateEvent> {
        let cap = capacity.clamp(1, MAX_RETAINED_JOB_EVENTS);
        let (tx, rx) = mpsc::sync_channel(cap);
        lock_unpoisoned(&self.inner.state).subscribers.push(tx);
        rx
    }

    /// Returns a copy of recent retained `engine.job.state` events.
    #[must_use]
    pub fn recent_events(&self) -> Vec<JobStateEvent> {
        lock_unpoisoned(&self.inner.state)
            .events
            .iter()
            .cloned()
            .collect()
    }

    /// Blocks until `job_id` reaches a terminal state or `timeout` elapses.
    ///
    /// Note: if `max_history` is smaller than concurrent completions, an already-completed
    /// record may be evicted and return [`DaemonError::JobNotFound`].
    pub fn wait_for_job(&self, job_id: &str, timeout: Duration) -> Result<JobRecord, DaemonError> {
        let deadline = Instant::now() + timeout;
        let mut guard = lock_unpoisoned(&self.inner.state);
        loop {
            match guard.records.get(job_id) {
                Some(rec) if rec.status.is_terminal() => return Ok(rec.clone()),
                None => return Err(DaemonError::JobNotFound(job_id.to_owned())),
                Some(_) => {}
            }
            let now = Instant::now();
            if now >= deadline {
                return Err(DaemonError::SubprocessTimeout {
                    binary: job_id.to_owned(),
                    timeout_ms: duration_to_ms(timeout),
                });
            }
            let remaining = deadline.saturating_duration_since(now);
            let (new_guard, _) = match self.inner.done_cv.wait_timeout(guard, remaining) {
                Ok(pair) => pair,
                Err(poisoned) => poisoned.into_inner(),
            };
            guard = new_guard;
        }
    }

    /// Cancels all pending/active jobs, signals worker shutdown, and joins every worker thread.
    pub fn shutdown(&self) {
        {
            let mut guard = lock_unpoisoned(&self.inner.state);
            guard.shutdown = true;
            for flag in guard.cancel_flags.values() {
                flag.store(true, Ordering::SeqCst);
            }
            let drained: Vec<QueuedJob> = guard.queue.drain(..).collect();
            for job in drained {
                record_terminal(
                    &mut guard,
                    self.inner.config.max_history,
                    &job.job_id,
                    JobStatus::Cancelled,
                    None,
                    None,
                    Some("cancelled during daemon shutdown".into()),
                );
            }
            self.inner.work_cv.notify_all();
            self.inner.done_cv.notify_all();
        }

        let handles: Vec<JoinHandle<()>> = {
            let mut w = lock_unpoisoned(&self.workers);
            w.drain(..).collect()
        };
        for handle in handles {
            let _ = handle.join();
        }
    }
}

impl Drop for JobPool {
    fn drop(&mut self) {
        self.shutdown();
    }
}

impl std::fmt::Debug for JobPool {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("JobPool")
            .field("stats", &self.stats())
            .finish()
    }
}

fn worker_loop(inner: &JobPoolInner) {
    loop {
        let job = {
            let mut guard = lock_unpoisoned(&inner.state);
            while guard.queue.is_empty() && !guard.shutdown {
                guard = match inner.work_cv.wait(guard) {
                    Ok(g) => g,
                    Err(poisoned) => poisoned.into_inner(),
                };
            }
            if guard.shutdown && guard.queue.is_empty() {
                return;
            }
            let Some(next) = guard.queue.pop_front() else {
                continue;
            };
            guard.active_workers = guard.active_workers.saturating_add(1);
            if guard.active_workers > guard.peak_active {
                guard.peak_active = guard.active_workers;
            }
            if let Some(rec) = guard.records.get_mut(&next.job_id) {
                rec.status = JobStatus::Running;
            }
            emit_job_event(
                &mut guard,
                JobStateEvent {
                    topic: JOB_STATE_EVENT_TOPIC.into(),
                    job_id: next.job_id.clone(),
                    kind: next.kind,
                    status: JobStatus::Running,
                    summary: None,
                    error: None,
                },
            );
            next
        };

        let ctx = JobContext {
            job_id: job.job_id.clone(),
            cancel: Arc::clone(&job.cancel),
        };

        let outcome = if ctx.is_cancelled() {
            Err(DaemonError::JobCancelled(job.job_id.clone()))
        } else {
            match catch_unwind(AssertUnwindSafe(|| (job.task)(&ctx))) {
                Ok(res) => res,
                Err(_) => Err(DaemonError::WatcherError(
                    "job closure panicked unexpectedly".into(),
                )),
            }
        };

        let mut guard = lock_unpoisoned(&inner.state);
        guard.active_workers = guard.active_workers.saturating_sub(1);

        match outcome {
            Ok(ok) if !ctx.is_cancelled() => {
                let summary = sanitize_text(&ok.summary, MAX_JOB_TEXT_BYTES);
                record_terminal(
                    &mut guard,
                    inner.config.max_history,
                    &job.job_id,
                    JobStatus::Succeeded,
                    ok.exit_code,
                    Some(summary),
                    None,
                );
            }
            Ok(_) | Err(DaemonError::JobCancelled(_)) => {
                record_terminal(
                    &mut guard,
                    inner.config.max_history,
                    &job.job_id,
                    JobStatus::Cancelled,
                    None,
                    None,
                    Some("job cancelled".into()),
                );
            }
            Err(err) => {
                let exit_code = match &err {
                    DaemonError::SubprocessFailed { exit_code, .. } => Some(*exit_code),
                    _ => None,
                };
                let err_msg = sanitize_text(&err.to_string(), MAX_JOB_TEXT_BYTES);
                record_terminal(
                    &mut guard,
                    inner.config.max_history,
                    &job.job_id,
                    JobStatus::Failed,
                    exit_code,
                    None,
                    Some(err_msg),
                );
            }
        }
        inner.done_cv.notify_all();
    }
}

fn record_terminal(
    state: &mut PoolState,
    max_history: usize,
    job_id: &str,
    status: JobStatus,
    exit_code: Option<i32>,
    summary: Option<String>,
    error: Option<String>,
) {
    state.cancel_flags.remove(job_id);
    let kind = if let Some(rec) = state.records.get_mut(job_id) {
        rec.status = status;
        rec.exit_code = exit_code;
        rec.summary = summary.clone();
        rec.error = error.clone();
        rec.kind
    } else {
        JobKind::Build
    };
    state.completed_total = state.completed_total.saturating_add(1);
    if status == JobStatus::Cancelled {
        state.cancelled_total = state.cancelled_total.saturating_add(1);
    }
    state.completed_order.push_back(job_id.to_owned());
    while state.completed_order.len() > max_history {
        if let Some(oldest) = state.completed_order.pop_front() {
            state.records.remove(&oldest);
        }
    }

    emit_job_event(
        state,
        JobStateEvent {
            topic: JOB_STATE_EVENT_TOPIC.into(),
            job_id: job_id.to_owned(),
            kind,
            status,
            summary,
            error,
        },
    );
}

fn emit_job_event(state: &mut PoolState, event: JobStateEvent) {
    // Guarantee every emitted event fits <= 4 KiB and has zero RULE-036 secrets.
    let validated = if event.to_validated_json().is_ok() {
        event
    } else {
        JobStateEvent {
            topic: JOB_STATE_EVENT_TOPIC.into(),
            job_id: event.job_id,
            kind: event.kind,
            status: event.status,
            summary: None,
            error: Some("event payload redacted or truncated to fit 4 KiB cap".into()),
        }
    };

    if state.events.len() >= MAX_RETAINED_JOB_EVENTS {
        let _ = state.events.pop_front();
    }
    state.events.push_back(validated.clone());

    state
        .subscribers
        .retain(|tx| match tx.try_send(validated.clone()) {
            Ok(()) | Err(mpsc::TrySendError::Full(_)) => true,
            Err(mpsc::TrySendError::Disconnected(_)) => false,
        });
}
