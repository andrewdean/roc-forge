//! Safe POSIX / Unix operations powered by the `nix` crate under `#![forbid(unsafe_code)]`.

use std::fs::{File, OpenOptions};
use std::io::Write as _;
use std::os::fd::AsRawFd as _;
use std::path::Path;

use nix::fcntl::{Flock, FlockArg};
use nix::sys::resource::{Resource, getrlimit};
use nix::sys::signal::{Signal, kill, killpg};
use nix::sys::stat::Mode;
use nix::sys::statvfs::statvfs;
use nix::sys::utsname::uname as nix_uname;
use nix::unistd::{
    Gid, Group, Pid, Uid, User, chown as nix_chown, getegid, geteuid, getgid, gethostname, getpid,
    getuid, isatty, mkfifo as nix_mkfifo,
};

/// Structured `uname(2)` output.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnameInfo {
    pub sysname: String,
    pub nodename: String,
    pub release: String,
    pub version: String,
    pub machine: String,
}

/// Structured POSIX user entry (`getpwnam` / `getpwuid`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UserInfo {
    pub name: String,
    pub uid: u32,
    pub gid: u32,
    pub home: String,
    pub shell: String,
}

/// Structured POSIX group entry (`getgrnam` / `getgrgid`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GroupInfo {
    pub name: String,
    pub gid: u32,
    pub members: Vec<String>,
}

/// Structured `statvfs(2)` filesystem capacity report.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StatvfsInfo {
    pub block_size: u64,
    pub blocks: u64,
    pub blocks_free: u64,
    pub blocks_available: u64,
    pub files: u64,
    pub files_free: u64,
    pub bytes_total: u64,
    pub bytes_free: u64,
    pub bytes_available: u64,
}

/// Structured `getrlimit(2)` soft/hard resource limits.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RlimitInfo {
    pub resource: String,
    pub soft: u64,
    pub hard: u64,
}

/// Returns `true` when stdout is attached to an interactive terminal (`nix::unistd::isatty`).
pub fn isatty_stdout(_unit: ()) -> bool {
    isatty(std::io::stdout().as_raw_fd()).unwrap_or(false)
}

/// Returns current OS process ID (`nix::unistd::getpid`).
pub fn pid(_unit: ()) -> i32 {
    getpid().as_raw()
}

/// Returns real UID (`nix::unistd::getuid`).
pub fn uid(_unit: ()) -> u32 {
    getuid().as_raw()
}

/// Returns effective UID (`nix::unistd::geteuid`).
pub fn euid(_unit: ()) -> u32 {
    geteuid().as_raw()
}

/// Returns real GID (`nix::unistd::getgid`).
pub fn gid(_unit: ()) -> u32 {
    getgid().as_raw()
}

/// Returns effective GID (`nix::unistd::getegid`).
pub fn egid(_unit: ()) -> u32 {
    getegid().as_raw()
}

/// Returns system hostname via `nix::unistd::gethostname`.
pub fn hostname(_unit: ()) -> Result<String, String> {
    gethostname()
        .map(|os| os.to_string_lossy().into_owned())
        .map_err(|e| format!("gethostname: {e}"))
}

/// Returns `uname(2)` kernel/machine info via `nix::sys::utsname::uname`.
pub fn uname(_unit: ()) -> Result<UnameInfo, String> {
    let info = nix_uname().map_err(|e| format!("uname: {e}"))?;
    Ok(UnameInfo {
        sysname: info.sysname().to_string_lossy().into_owned(),
        nodename: info.nodename().to_string_lossy().into_owned(),
        release: info.release().to_string_lossy().into_owned(),
        version: info.version().to_string_lossy().into_owned(),
        machine: info.machine().to_string_lossy().into_owned(),
    })
}

/// Looks up a POSIX user by username (`nix::unistd::User::from_name`).
pub fn user_by_name(name: String) -> Result<UserInfo, String> {
    match User::from_name(&name).map_err(|e| format!("user_by_name `{name}`: {e}"))? {
        Some(u) => Ok(user_to_info(u)),
        None => Err(format!("user `{name}` not found")),
    }
}

/// Looks up a POSIX user by numeric UID (`nix::unistd::User::from_uid`).
pub fn user_by_uid(raw_uid: u32) -> Result<UserInfo, String> {
    match User::from_uid(Uid::from_raw(raw_uid))
        .map_err(|e| format!("user_by_uid `{raw_uid}`: {e}"))?
    {
        Some(u) => Ok(user_to_info(u)),
        None => Err(format!("uid `{raw_uid}` not found")),
    }
}

fn user_to_info(u: User) -> UserInfo {
    UserInfo {
        name: u.name,
        uid: u.uid.as_raw(),
        gid: u.gid.as_raw(),
        home: u.dir.to_string_lossy().into_owned(),
        shell: u.shell.to_string_lossy().into_owned(),
    }
}

/// Looks up a POSIX group by name (`nix::unistd::Group::from_name`).
pub fn group_by_name(name: String) -> Result<GroupInfo, String> {
    match Group::from_name(&name).map_err(|e| format!("group_by_name `{name}`: {e}"))? {
        Some(g) => Ok(GroupInfo {
            name: g.name,
            gid: g.gid.as_raw(),
            members: g.mem,
        }),
        None => Err(format!("group `{name}` not found")),
    }
}

/// Looks up a POSIX group by numeric GID (`nix::unistd::Group::from_gid`).
pub fn group_by_gid(raw_gid: u32) -> Result<GroupInfo, String> {
    match Group::from_gid(Gid::from_raw(raw_gid))
        .map_err(|e| format!("group_by_gid `{raw_gid}`: {e}"))?
    {
        Some(g) => Ok(GroupInfo {
            name: g.name,
            gid: g.gid.as_raw(),
            members: g.mem,
        }),
        None => Err(format!("gid `{raw_gid}` not found")),
    }
}

/// Parses a signal name (`"TERM"`, `"SIGTERM"`, `"HUP"`, `"INT"`, `"KILL"`, `"USR1"`, `"USR2"`,
/// `"STOP"`, `"CONT"`, `"QUIT"`, `"ALRM"`, `"PIPE"`) or positive signal number into a `nix::sys::signal::Signal`.
pub fn parse_signal(raw: &str) -> Result<Signal, String> {
    let trimmed = raw.trim();
    if let Ok(num) = trimmed.parse::<i32>() {
        return Signal::try_from(num).map_err(|e| format!("invalid signal number `{num}`: {e}"));
    }
    let upper = trimmed.to_ascii_uppercase();
    let canonical = if upper.starts_with("SIG") {
        upper
    } else {
        format!("SIG{upper}")
    };
    canonical
        .parse::<Signal>()
        .map_err(|e| format!("unknown POSIX signal `{raw}`: {e}"))
}

/// Sends a POSIX signal to a specific PID via `nix::sys::signal::kill`.
///
/// Refuses PIDs `<= 1` as a safety guard against accidentally signaling `init` or the entire
/// process group.
pub fn kill_pid(pid: i32, sig_name: String) -> Result<(), String> {
    if pid <= 1 {
        return Err(format!("refusing to signal unsafe pid {pid}"));
    }
    let sig = parse_signal(&sig_name)?;
    kill(Pid::from_raw(pid), sig).map_err(|e| format!("kill({pid}, {sig:?}): {e}"))
}

/// Probes whether a process with `pid` exists (`kill(pid, 0)`).
pub fn process_exists(pid: i32) -> bool {
    if pid <= 0 {
        return false;
    }
    match kill(Pid::from_raw(pid), None) {
        Ok(()) | Err(nix::errno::Errno::EPERM) => true,
        Err(_) => false,
    }
}

/// Changes file owner/group via `nix::unistd::chown`. Pass `< 0` for `uid` or `gid` to leave unchanged.
pub fn chown_path(path: String, uid: i64, gid: i64) -> Result<(), String> {
    let u = if uid < 0 {
        None
    } else {
        Some(Uid::from_raw(
            u32::try_from(uid).map_err(|_| format!("invalid uid `{uid}`"))?,
        ))
    };
    let g = if gid < 0 {
        None
    } else {
        Some(Gid::from_raw(
            u32::try_from(gid).map_err(|_| format!("invalid gid `{gid}`"))?,
        ))
    };
    nix_chown(Path::new(&path), u, g).map_err(|e| format!("chown `{path}`: {e}"))
}

/// Creates a named FIFO pipe at `path` with POSIX permission `mode` (e.g. `0o644`).
pub fn mkfifo_path(path: String, mode_bits: u32) -> Result<(), String> {
    #[allow(clippy::cast_possible_truncation)]
    let mode = Mode::from_bits_truncate(mode_bits as _);
    nix_mkfifo(Path::new(&path), mode).map_err(|e| format!("mkfifo `{path}`: {e}"))
}

/// Parses an octal (`"0755"`, `"755"`, `"0o644"`) or 9-char symbolic (`"rwxr-xr-x"`) POSIX mode.
pub fn parse_mode(raw: &str) -> Result<u32, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("mode must not be empty".to_owned());
    }
    if trimmed.len() == 9
        && trimmed
            .bytes()
            .all(|b| matches!(b, b'r' | b'w' | b'x' | b'-'))
    {
        let mut bits = 0u32;
        let expected = *b"rwx";
        for (i, b) in trimmed.bytes().enumerate() {
            if b == expected[i % 3] {
                bits |= 1 << (8 - i);
            } else if b != b'-' {
                return Err(format!("invalid symbolic mode `{raw}`"));
            }
        }
        return Ok(bits);
    }
    let octal = trimmed
        .strip_prefix("0o")
        .or_else(|| trimmed.strip_prefix("0O"))
        .unwrap_or(trimmed);
    u32::from_str_radix(octal, 8).map_err(|_| format!("invalid POSIX mode `{raw}`"))
}

/// Returns detailed `statvfs(2)` filesystem capacity metrics for `path`.
pub fn statvfs_info(path: String) -> Result<StatvfsInfo, String> {
    let stat = statvfs(path.as_str()).map_err(|e| format!("statvfs `{path}`: {e}"))?;
    let block_size = stat.fragment_size();
    let blocks = u64::from(stat.blocks());
    let blocks_free = u64::from(stat.blocks_free());
    let blocks_available = u64::from(stat.blocks_available());
    let files = u64::from(stat.files());
    let files_free = u64::from(stat.files_free());
    Ok(StatvfsInfo {
        block_size,
        blocks,
        blocks_free,
        blocks_available,
        files,
        files_free,
        bytes_total: blocks.saturating_mul(block_size),
        bytes_free: blocks_free.saturating_mul(block_size),
        bytes_available: blocks_available.saturating_mul(block_size),
    })
}

/// Queries POSIX `getrlimit(2)` for a named resource (`"nofile"`, `"stack"`, `"core"`, `"fsize"`,
/// `"cpu"`, `"data"`, `"as"`).
pub fn rlimit_info(resource_name: String) -> Result<RlimitInfo, String> {
    let clean = resource_name.trim().to_ascii_lowercase();
    let res = match clean.as_str() {
        "nofile" | "rlimit_nofile" => Resource::RLIMIT_NOFILE,
        "stack" | "rlimit_stack" => Resource::RLIMIT_STACK,
        "core" | "rlimit_core" => Resource::RLIMIT_CORE,
        "fsize" | "rlimit_fsize" => Resource::RLIMIT_FSIZE,
        "cpu" | "rlimit_cpu" => Resource::RLIMIT_CPU,
        "data" | "rlimit_data" => Resource::RLIMIT_DATA,
        "as" | "rlimit_as" => Resource::RLIMIT_AS,
        other => {
            return Err(format!(
                "unknown rlimit resource `{other}` (expected: nofile, stack, core, fsize, cpu, data, as)"
            ));
        }
    };
    let (soft, hard) = getrlimit(res).map_err(|e| format!("getrlimit({clean}): {e}"))?;
    Ok(RlimitInfo {
        resource: clean,
        soft,
        hard,
    })
}

/// Acquires an OS `flock(2)` advisory lock on `path` and returns the RAII `Flock<File>` handle.
pub fn acquire_flock(
    lock_path: &str,
    exclusive: bool,
    non_blocking: bool,
) -> Result<Flock<File>, String> {
    let file = OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(lock_path)
        .map_err(|e| format!("open lockfile `{lock_path}`: {e}"))?;
    let arg = match (exclusive, non_blocking) {
        (true, true) => FlockArg::LockExclusiveNonblock,
        (true, false) => FlockArg::LockExclusive,
        (false, true) => FlockArg::LockSharedNonblock,
        (false, false) => FlockArg::LockShared,
    };
    Flock::lock(file, arg).map_err(|(_, errno)| format!("flock `{lock_path}` failed: {errno}"))
}

/// Returns available disk space in MiB on the filesystem containing `path` (`nix::sys::statvfs`).
pub fn statvfs_avail_mb(path: String) -> Result<u64, String> {
    let info = statvfs_info(path)?;
    Ok(info.bytes_available / (1024 * 1024))
}

/// Send `SIGTERM` or `SIGKILL` to an entire POSIX process group safely via `nix::sys::signal::killpg`.
pub fn kill_process_group(pgid: i32, force_kill: bool) -> Result<(), String> {
    if pgid <= 1 {
        return Err(format!("refusing to signal unsafe pgid {pgid}"));
    }
    let sig = if force_kill {
        Signal::SIGKILL
    } else {
        Signal::SIGTERM
    };
    match killpg(Pid::from_raw(pgid), sig) {
        Ok(()) | Err(nix::errno::Errno::ESRCH) => Ok(()),
        Err(err) => Err(format!("killpg({pgid}, {sig:?}): {err}")),
    }
}

/// Acquire a non-blocking exclusive advisory file lock (`nix::fcntl::Flock`) and run a
/// compiled Roc closure while holding the lock. The lock is automatically released via
/// Rust RAII `Drop` when the closure returns or errors.
pub fn with_exclusive_lock<T, F>(lock_path: String, body: F) -> Result<T, String>
where
    F: FnOnce(()) -> Result<T, String>,
{
    let file = OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(&lock_path)
        .map_err(|e| format!("open lockfile `{lock_path}`: {e}"))?;

    let mut locked = Flock::lock(file, FlockArg::LockExclusiveNonblock).map_err(|(_, errno)| {
        let holder = std::fs::read_to_string(&lock_path)
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        match holder {
            Some(pid_str) => format!(
                "lockfile `{lock_path}` is already held by another running instance ({pid_str}; errno={errno})"
            ),
            None => format!("lockfile `{lock_path}` is already held ({errno})"),
        }
    })?;

    let _ = locked.set_len(0);
    let _ = writeln!(&*locked, "pid={}", getpid());
    let _ = locked.flush();

    let result = body(());
    // Dropping `locked` releases the kernel flock cleanly even on early Err return.
    drop(locked);
    result
}
