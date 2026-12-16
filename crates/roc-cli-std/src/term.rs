//! Terminal output helpers using `nix::unistd::isatty` for ANSI color detection.

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use crate::posix;

pub fn sleep_ms(ms: u64) {
    std::thread::sleep(Duration::from_millis(ms));
}

pub fn println(msg: String) {
    println!("{msg}");
}

pub fn stdout(msg: String) {
    print!("{msg}");
}

pub fn eprintln(msg: String) {
    eprintln!("{msg}");
}

pub fn now_ms(_unit: ()) -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(0))
}

pub fn step(msg: String) {
    if posix::isatty_stdout(()) {
        println!("\x1b[1;36m==>\x1b[0m \x1b[1m{msg}\x1b[0m");
    } else {
        println!("==> {msg}");
    }
}

pub fn fail(msg: String) {
    if posix::isatty_stdout(()) {
        eprintln!("\x1b[1;31mFAIL:\x1b[0m {msg}");
    } else {
        eprintln!("FAIL: {msg}");
    }
}
