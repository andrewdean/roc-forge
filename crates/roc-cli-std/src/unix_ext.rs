//! Opt-in Unix / POSIX [`ScriptExtension`] exposing safe `nix`-crate primitives (`Unix.*`, 18 functions)
//! under `#![forbid(unsafe_code)]`.
//!
//! Can be installed either in-process via `HostRegistry::install_extension(&UnixExtension::new())`
//! or out-of-process via the `roc-forge-ext-unix` plugin binary (`roc-forge ext enable unix`).

use std::collections::BTreeMap;
use std::fs::File;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use nix::fcntl::Flock;
use roc_forge_script::{
    ExtensionFnMeta, ExtensionMeta, HostRegistry, ScriptError, ScriptExtension, ScriptValue,
};

use crate::posix::{self, GroupInfo, RlimitInfo, StatvfsInfo, UnameInfo, UserInfo};

/// Opt-in Unix / POSIX scripting extension (`Unix.*`, 18 functions) backed by `nix`.
#[derive(Clone, Default)]
pub struct UnixExtension {
    locks: Arc<Mutex<BTreeMap<u64, Flock<File>>>>,
    next_lock_id: Arc<AtomicU64>,
}

impl UnixExtension {
    /// Creates a new `UnixExtension` with an empty advisory lock table.
    pub fn new() -> Self {
        Self {
            locks: Arc::new(Mutex::new(BTreeMap::new())),
            next_lock_id: Arc::new(AtomicU64::new(1)),
        }
    }
}

impl ScriptExtension for UnixExtension {
    fn meta(&self) -> ExtensionMeta {
        let fn_defs: &[(&str, &str)] = &[
            ("uname", "Query kernel and machine info via POSIX uname(2)"),
            ("hostname", "Query system hostname via POSIX gethostname(2)"),
            ("uid", "Return real user ID via getuid(2)"),
            ("euid", "Return effective user ID via geteuid(2)"),
            ("gid", "Return real group ID via getgid(2)"),
            ("egid", "Return effective group ID via getegid(2)"),
            ("user_by_name", "Look up POSIX user account by login name (getpwnam)"),
            ("user_by_uid", "Look up POSIX user account by numeric UID (getpwuid)"),
            ("group_by_name", "Look up POSIX group by name (getgrnam)"),
            ("group_by_gid", "Look up POSIX group by numeric GID (getgrgid)"),
            ("kill", "Send a POSIX signal (e.g. TERM, HUP, KILL, USR1) to a PID"),
            ("kill_pgid", "Send SIGTERM or SIGKILL to an entire POSIX process group"),
            ("process_exists", "Probe whether a PID exists using kill(pid, 0)"),
            ("chown", "Change file owner/group via chown(2) (-1 leaves unchanged)"),
            ("mkfifo", "Create a POSIX named FIFO pipe with permission mode bits"),
            ("statvfs", "Inspect filesystem capacity and free space via statvfs(2)"),
            ("rlimit", "Inspect soft/hard POSIX resource limits via getrlimit(2)"),
            ("lock_file", "Acquire an advisory flock(2) handle held for the session"),
            ("unlock_file", "Release a previously acquired flock(2) handle"),
            ("parse_mode", "Parse octal (\"0755\") or symbolic (\"rwxr-xr-x\") POSIX mode"),
        ];
        ExtensionMeta {
            name: "unix".to_owned(),
            version: env!("CARGO_PKG_VERSION").to_owned(),
            description: "Safe POSIX / Unix syscalls powered by the nix crate (signals, users, groups, statvfs, rlimit, flock, mkfifo, chown)"
                .to_owned(),
            modules: vec!["Unix".to_owned()],
            functions: fn_defs
                .iter()
                .map(|(f, doc)| ExtensionFnMeta {
                    module: "Unix".to_owned(),
                    function: (*f).to_owned(),
                    doc: (*doc).to_owned(),
                })
                .collect(),
        }
    }

    fn register(&self, reg: &mut HostRegistry) -> Result<(), ScriptError> {
        reg.register("Unix", "uname", |_ctx, _args| {
            Ok(res_to_sv(posix::uname(()).map(uname_to_sv)))
        });
        reg.register("Unix", "hostname", |_ctx, _args| {
            Ok(res_to_sv(posix::hostname(()).map(ScriptValue::str)))
        });
        reg.register("Unix", "uid", |_ctx, _args| {
            Ok(ScriptValue::U64(u64::from(posix::uid(()))))
        });
        reg.register("Unix", "euid", |_ctx, _args| {
            Ok(ScriptValue::U64(u64::from(posix::euid(()))))
        });
        reg.register("Unix", "gid", |_ctx, _args| {
            Ok(ScriptValue::U64(u64::from(posix::gid(()))))
        });
        reg.register("Unix", "egid", |_ctx, _args| {
            Ok(ScriptValue::U64(u64::from(posix::egid(()))))
        });
        reg.register("Unix", "user_by_name", |_ctx, args| {
            let name = arg_str(args, 0);
            Ok(res_to_sv(posix::user_by_name(name).map(user_to_sv)))
        });
        reg.register("Unix", "user_by_uid", |_ctx, args| {
            let Some(uid) = arg_u32(args, 0) else {
                return Ok(ScriptValue::err(ScriptValue::str("expected numeric uid")));
            };
            Ok(res_to_sv(posix::user_by_uid(uid).map(user_to_sv)))
        });
        reg.register("Unix", "group_by_name", |_ctx, args| {
            let name = arg_str(args, 0);
            Ok(res_to_sv(posix::group_by_name(name).map(group_to_sv)))
        });
        reg.register("Unix", "group_by_gid", |_ctx, args| {
            let Some(gid) = arg_u32(args, 0) else {
                return Ok(ScriptValue::err(ScriptValue::str("expected numeric gid")));
            };
            Ok(res_to_sv(posix::group_by_gid(gid).map(group_to_sv)))
        });
        reg.register("Unix", "kill", |_ctx, args| {
            let Some(pid) = arg_i32(args, 0) else {
                return Ok(ScriptValue::err(ScriptValue::str("expected numeric pid")));
            };
            let sig = arg_str(args, 1);
            let sig_name = if sig.is_empty() {
                "TERM".to_owned()
            } else {
                sig
            };
            Ok(res_to_sv(posix::kill_pid(pid, sig_name).map(|()| ScriptValue::Unit)))
        });
        reg.register("Unix", "kill_pgid", |_ctx, args| {
            let Some(pgid) = arg_i32(args, 0) else {
                return Ok(ScriptValue::err(ScriptValue::str("expected numeric pgid")));
            };
            let force = arg_bool(args, 1, false);
            Ok(res_to_sv(
                posix::kill_process_group(pgid, force).map(|()| ScriptValue::Unit),
            ))
        });
        reg.register("Unix", "process_exists", |_ctx, args| {
            let exists = arg_i32(args, 0).is_some_and(posix::process_exists);
            Ok(ScriptValue::Bool(exists))
        });
        reg.register("Unix", "chown", |_ctx, args| {
            let path = arg_str(args, 0);
            let uid = arg_i64(args, 1).unwrap_or(-1);
            let gid = arg_i64(args, 2).unwrap_or(-1);
            Ok(res_to_sv(
                posix::chown_path(path, uid, gid).map(|()| ScriptValue::Unit),
            ))
        });
        reg.register("Unix", "mkfifo", |_ctx, args| {
            let path = arg_str(args, 0);
            let mode = arg_u32(args, 1).unwrap_or(0o644);
            Ok(res_to_sv(
                posix::mkfifo_path(path, mode).map(|()| ScriptValue::Unit),
            ))
        });
        reg.register("Unix", "statvfs", |_ctx, args| {
            let path = {
                let raw = arg_str(args, 0);
                if raw.is_empty() {
                    "/".to_owned()
                } else {
                    raw
                }
            };
            Ok(res_to_sv(posix::statvfs_info(path).map(statvfs_to_sv)))
        });
        reg.register("Unix", "rlimit", |_ctx, args| {
            let resource = arg_str(args, 0);
            Ok(res_to_sv(posix::rlimit_info(resource).map(rlimit_to_sv)))
        });

        // Session-held advisory flock(2) handles
        let locks_for_acquire = Arc::clone(&self.locks);
        let next_id = Arc::clone(&self.next_lock_id);
        reg.register("Unix", "lock_file", move |_ctx, args| {
            let path = arg_str(args, 0);
            let exclusive = arg_bool(args, 1, true);
            let non_blocking = arg_bool(args, 2, true);
            match posix::acquire_flock(&path, exclusive, non_blocking) {
                Ok(flock) => {
                    let id = next_id.fetch_add(1, Ordering::Relaxed);
                    match locks_for_acquire.lock() {
                        Ok(mut map) => {
                            map.insert(id, flock);
                            Ok(ScriptValue::ok(ScriptValue::U64(id)))
                        }
                        Err(_) => Ok(ScriptValue::err(ScriptValue::str(
                            "unix lock table mutex poisoned",
                        ))),
                    }
                }
                Err(msg) => Ok(ScriptValue::err(ScriptValue::str(msg))),
            }
        });

        let locks_for_release = Arc::clone(&self.locks);
        reg.register("Unix", "unlock_file", move |_ctx, args| {
            let Some(handle) = arg_u64(args, 0) else {
                return Ok(ScriptValue::err(ScriptValue::str(
                    "expected numeric lock handle",
                )));
            };
            match locks_for_release.lock() {
                Ok(mut map) => {
                    if map.remove(&handle).is_some() {
                        Ok(ScriptValue::ok(ScriptValue::Unit))
                    } else {
                        Ok(ScriptValue::err(ScriptValue::str(format!(
                            "lock handle `{handle}` not found"
                        ))))
                    }
                }
                Err(_) => Ok(ScriptValue::err(ScriptValue::str(
                    "unix lock table mutex poisoned",
                ))),
            }
        });

        reg.register("Unix", "parse_mode", |_ctx, args| {
            let raw = arg_str(args, 0);
            Ok(res_to_sv(
                posix::parse_mode(&raw).map(|m| ScriptValue::U64(u64::from(m))),
            ))
        });

        Ok(())
    }
}

fn record<const N: usize>(fields: [(&str, ScriptValue); N]) -> ScriptValue {
    let mut map: BTreeMap<Arc<str>, ScriptValue> = BTreeMap::new();
    for (k, v) in fields {
        map.insert(Arc::from(k), v);
    }
    ScriptValue::record(map)
}

fn res_to_sv(res: Result<ScriptValue, String>) -> ScriptValue {
    match res {
        Ok(v) => ScriptValue::ok(v),
        Err(e) => ScriptValue::err(ScriptValue::str(e)),
    }
}

fn arg_str(args: &[ScriptValue], idx: usize) -> String {
    match args.get(idx) {
        Some(ScriptValue::Str(s)) => s.to_string(),
        Some(other) => other.to_string(),
        None => String::new(),
    }
}

fn arg_i64(args: &[ScriptValue], idx: usize) -> Option<i64> {
    match args.get(idx) {
        Some(ScriptValue::I64(n)) => Some(*n),
        Some(ScriptValue::U64(n)) => i64::try_from(*n).ok(),
        _ => None,
    }
}

fn arg_i32(args: &[ScriptValue], idx: usize) -> Option<i32> {
    arg_i64(args, idx).and_then(|n| i32::try_from(n).ok())
}

fn arg_u64(args: &[ScriptValue], idx: usize) -> Option<u64> {
    match args.get(idx) {
        Some(ScriptValue::U64(n)) => Some(*n),
        Some(ScriptValue::I64(n)) => u64::try_from(*n).ok(),
        _ => None,
    }
}

fn arg_u32(args: &[ScriptValue], idx: usize) -> Option<u32> {
    arg_u64(args, idx).and_then(|n| u32::try_from(n).ok())
}

fn arg_bool(args: &[ScriptValue], idx: usize, default: bool) -> bool {
    match args.get(idx) {
        Some(ScriptValue::Bool(b)) => *b,
        _ => default,
    }
}

fn uname_to_sv(u: UnameInfo) -> ScriptValue {
    record([
        ("sysname", ScriptValue::str(u.sysname)),
        ("nodename", ScriptValue::str(u.nodename)),
        ("release", ScriptValue::str(u.release)),
        ("version", ScriptValue::str(u.version)),
        ("machine", ScriptValue::str(u.machine)),
    ])
}

fn user_to_sv(u: UserInfo) -> ScriptValue {
    record([
        ("name", ScriptValue::str(u.name)),
        ("uid", ScriptValue::U64(u64::from(u.uid))),
        ("gid", ScriptValue::U64(u64::from(u.gid))),
        ("home", ScriptValue::str(u.home)),
        ("shell", ScriptValue::str(u.shell)),
    ])
}

fn group_to_sv(g: GroupInfo) -> ScriptValue {
    record([
        ("name", ScriptValue::str(g.name)),
        ("gid", ScriptValue::U64(u64::from(g.gid))),
        (
            "members",
            ScriptValue::list(g.members.into_iter().map(ScriptValue::str).collect()),
        ),
    ])
}

fn statvfs_to_sv(s: StatvfsInfo) -> ScriptValue {
    record([
        ("block_size", ScriptValue::U64(s.block_size)),
        ("blocks", ScriptValue::U64(s.blocks)),
        ("blocks_free", ScriptValue::U64(s.blocks_free)),
        ("blocks_available", ScriptValue::U64(s.blocks_available)),
        ("files", ScriptValue::U64(s.files)),
        ("files_free", ScriptValue::U64(s.files_free)),
        ("bytes_total", ScriptValue::U64(s.bytes_total)),
        ("bytes_free", ScriptValue::U64(s.bytes_free)),
        ("bytes_available", ScriptValue::U64(s.bytes_available)),
    ])
}

fn rlimit_to_sv(r: RlimitInfo) -> ScriptValue {
    record([
        ("resource", ScriptValue::str(r.resource)),
        ("soft", ScriptValue::U64(r.soft)),
        ("hard", ScriptValue::U64(r.hard)),
    ])
}

#[cfg(test)]
mod tests {
    use super::*;
    use roc_forge_script::ScriptContext;

    #[test]
    fn unix_extension_exposes_uname_user_rlimit_mode_and_flock_handles() {
        let ext = UnixExtension::new();
        assert_eq!(ext.meta().name, "unix");
        assert_eq!(ext.meta().functions.len(), 20);

        let mut host = HostRegistry::empty();
        host.install_extension(&ext).expect("install unix ext");
        let ctx = ScriptContext::default();

        // uname
        let u = host.invoke(&ctx, "Unix", "uname", &[]).expect("uname");
        assert!(matches!(u, ScriptValue::Tag { ref name, .. } if name.as_ref() == "Ok"));

        // parse_mode (octal & symbolic)
        let m1 = host
            .invoke(&ctx, "Unix", "parse_mode", &[ScriptValue::str("0755")])
            .expect("parse_mode octal");
        assert_eq!(m1, ScriptValue::ok(ScriptValue::U64(0o755)));
        let m2 = host
            .invoke(&ctx, "Unix", "parse_mode", &[ScriptValue::str("rwxr-xr-x")])
            .expect("parse_mode sym");
        assert_eq!(m2, ScriptValue::ok(ScriptValue::U64(0o755)));

        // rlimit nofile
        let rl = host
            .invoke(&ctx, "Unix", "rlimit", &[ScriptValue::str("nofile")])
            .expect("rlimit");
        assert!(matches!(rl, ScriptValue::Tag { ref name, .. } if name.as_ref() == "Ok"));

        // process_exists for current pid
        let exists = host
            .invoke(
                &ctx,
                "Unix",
                "process_exists",
                &[ScriptValue::U64(u64::from(std::process::id()))],
            )
            .expect("process_exists");
        assert_eq!(exists, ScriptValue::Bool(true));

        // lock_file / non-blocking contention / unlock_file
        let lock_path = format!("/tmp/roc-unix-ext-lock-{}.lock", std::process::id());
        let acquired = host
            .invoke(
                &ctx,
                "Unix",
                "lock_file",
                &[
                    ScriptValue::str(lock_path.clone()),
                    ScriptValue::Bool(true),
                    ScriptValue::Bool(true),
                ],
            )
            .expect("lock_file");
        let ScriptValue::Tag { name, payload } = acquired else {
            panic!("expected Ok handle");
        };
        assert_eq!(name.as_ref(), "Ok");
        let handle = payload[0].clone();

        // Contention must fail non-blocking
        let contended = host
            .invoke(
                &ctx,
                "Unix",
                "lock_file",
                &[
                    ScriptValue::str(lock_path.clone()),
                    ScriptValue::Bool(true),
                    ScriptValue::Bool(true),
                ],
            )
            .expect("contended");
        assert!(matches!(contended, ScriptValue::Tag { ref name, .. } if name.as_ref() == "Err"));

        // Unlock releases cleanly
        let unlocked = host
            .invoke(&ctx, "Unix", "unlock_file", &[handle])
            .expect("unlock");
        assert!(matches!(unlocked, ScriptValue::Tag { ref name, .. } if name.as_ref() == "Ok"));
        let _ = std::fs::remove_file(lock_path);
    }
}
