//! Shared RAII temporary directory helper for CTRL-01 4-tier test suites.

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

static COUNTER: AtomicU64 = AtomicU64::new(0);

pub struct TempTestDir(PathBuf);

impl TempTestDir {
    pub fn new(tag: &str) -> Self {
        let base = owo_ctl::darwin_user_temp_dir().unwrap_or_else(std::env::temp_dir);
        let id = COUNTER.fetch_add(1, Ordering::SeqCst);
        let dir = base.join(format!("oe-{tag}-{}-{id}", std::process::id()));
        fs::create_dir_all(&dir).expect("create temp test dir");
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o700)).expect("chmod 0700");
        Self(dir)
    }

    pub fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempTestDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}
