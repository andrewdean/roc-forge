//! True Rust RAII temporary directory guard (`Drop` auto-removes on return, error, or panic).

use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

static TMP_SEQ: AtomicU64 = AtomicU64::new(0);

struct TempDirGuard(PathBuf);

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Create an isolated temporary directory, invoke `body(dir_path)`, and always remove
/// the directory tree on scope exit via Rust `Drop`.
pub fn with_dir<T, F>(prefix: String, body: F) -> Result<T, String>
where
    F: FnOnce(String) -> Result<T, String>,
{
    let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let pid = std::process::id();
    let dir = std::env::temp_dir().join(format!("{prefix}{pid}-{seq}"));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir)
        .map_err(|e| format!("create temp dir `{}`: {e}", dir.display()))?;
    let guard = TempDirGuard(dir.clone());
    let path_str = dir.to_string_lossy().into_owned();
    let res = body(path_str);
    drop(guard);
    res
}
