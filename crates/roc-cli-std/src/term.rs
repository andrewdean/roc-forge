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

/// Renders headers and rows as a crisp NuShell-style Unicode box table.
pub fn format_box_table(headers: &[String], rows: &[Vec<String>]) -> String {
    if headers.is_empty() {
        return "(empty table)".to_owned();
    }
    let mut widths: Vec<usize> = headers.iter().map(|h| h.chars().count()).collect();
    for row in rows {
        for (idx, cell) in row.iter().enumerate() {
            if let Some(w) = widths.get_mut(idx) {
                let cell_len = cell.chars().count().min(60);
                if cell_len > *w {
                    *w = cell_len;
                }
            }
        }
    }

    let make_border = |left: char, mid: char, right: char| -> String {
        let mut line = String::new();
        line.push(left);
        for (idx, w) in widths.iter().enumerate() {
            if idx > 0 {
                line.push(mid);
            }
            for _ in 0..(*w + 2) {
                line.push('─');
            }
        }
        line.push(right);
        line
    };

    let format_row = |cells: &[String]| -> String {
        let mut line = String::from("│");
        for (idx, w) in widths.iter().enumerate() {
            let raw = cells.get(idx).map_or("", String::as_str);
            let clean = raw.replace(['\n', '\r'], " ");
            let truncated = if clean.chars().count() > 60 {
                let mut s: String = clean.chars().take(59).collect();
                s.push('…');
                s
            } else {
                clean
            };
            let pad = w.saturating_sub(truncated.chars().count());
            line.push(' ');
            line.push_str(&truncated);
            for _ in 0..pad {
                line.push(' ');
            }
            line.push_str(" │");
        }
        line
    };

    let mut out = Vec::with_capacity(rows.len() + 4);
    out.push(make_border('╭', '┬', '╮'));
    out.push(format_row(headers));
    out.push(make_border('├', '┼', '┤'));
    for row in rows {
        out.push(format_row(row));
    }
    out.push(make_border('╰', '┴', '╯'));
    out.join("\n")
}
