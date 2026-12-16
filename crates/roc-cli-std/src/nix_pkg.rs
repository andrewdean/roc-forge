//! Safe Nix package manager / Flakes / Store operations under `#![forbid(unsafe_code)]`.
//!
//! Drives the `nix` / `nix-store` CLIs with `--json` structured output and provides pure
//! Nix store-path parsing. Usable from compiled Roc CLIs or via the opt-in `roc-forge-ext-nix`
//! extension (never loaded by default).

use std::process::Command;

/// Parsed `/nix/store/<32-char-hash>-<name>` store path.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NixStorePath {
    pub store_dir: String,
    pub hash: String,
    pub name: String,
    pub full_path: String,
}

/// Garbage-collector root entry reported by `nix-store --gc --print-roots`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NixGcRoot {
    pub link: String,
    pub target: String,
}

/// Captured output from `nix run`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NixRunOutput {
    pub stdout: String,
    pub stderr: String,
    pub exit_code: i64,
    pub success: bool,
}

/// Nix's custom base32 alphabet (omits `e`, `o`, `u`, `t`).
fn is_nix_base32_char(b: u8) -> bool {
    matches!(
        b,
        b'0'..=b'9'
            | b'a'..=b'd'
            | b'f'..=b'n'
            | b'p'..=b's'
            | b'v'..=b'z'
    )
}

/// Pure parser for Nix store paths (`/nix/store/<32-char-nix-base32-hash>-<name>[/subpath]`).
pub fn parse_store_path(raw: String) -> Result<NixStorePath, String> {
    let trimmed = raw.trim();
    let Some(rest) = trimmed.strip_prefix("/nix/store/") else {
        return Err(format!(
            "invalid Nix store path `{raw}` (must start with `/nix/store/`)"
        ));
    };
    let entry = rest.split('/').next().unwrap_or("");
    let Some((hash, name)) = entry.split_once('-') else {
        return Err(format!(
            "invalid Nix store path `{raw}` (expected `<32-char-hash>-<name>`)"
        ));
    };
    if hash.len() != 32 || !hash.bytes().all(is_nix_base32_char) {
        return Err(format!(
            "invalid Nix store hash `{hash}` (expected 32 Nix base32 characters)"
        ));
    }
    if name.is_empty() {
        return Err(format!("invalid Nix store path `{raw}` (empty derivation name)"));
    }
    Ok(NixStorePath {
        store_dir: "/nix/store".to_owned(),
        hash: hash.to_owned(),
        name: name.to_owned(),
        full_path: trimmed.to_owned(),
    })
}

/// Returns `nix --version` output.
pub fn version(_unit: ()) -> Result<String, String> {
    let out = run_nix_raw(&["--version"])?;
    Ok(out.trim().to_owned())
}

/// Runs `nix flake metadata --json <flake_ref>`.
pub fn flake_metadata(flake_ref: String) -> Result<serde_json::Value, String> {
    let target = default_flake_ref(&flake_ref);
    run_nix_json(&["flake", "metadata", "--json", &target])
}

/// Runs `nix flake show --json <flake_ref>`.
pub fn flake_show(flake_ref: String) -> Result<serde_json::Value, String> {
    let target = default_flake_ref(&flake_ref);
    run_nix_json(&["flake", "show", "--json", &target])
}

/// Evaluates a Nix installable (`nix eval --json <installable>`).
pub fn eval_installable(installable: String) -> Result<serde_json::Value, String> {
    if installable.trim().is_empty() {
        return Err("Nix.eval! requires a non-empty installable".to_owned());
    }
    run_nix_json(&["eval", "--json", installable.trim()])
}

/// Evaluates an inline Nix expression (`nix eval --json --impure --expr <expr>`).
pub fn eval_expr(expr: String) -> Result<serde_json::Value, String> {
    if expr.trim().is_empty() {
        return Err("Nix.eval_expr! requires a non-empty Nix expression".to_owned());
    }
    run_nix_json(&["eval", "--json", "--impure", "--expr", &expr])
}

/// Builds a Nix installable without creating a `./result` symlink (`nix build --no-link --json <installable>`).
pub fn build(installable: String) -> Result<serde_json::Value, String> {
    let target = default_flake_ref(&installable);
    run_nix_json(&["build", "--no-link", "--json", &target])
}

/// Inspects a derivation (`nix derivation show <installable>`).
pub fn derivation_show(installable: String) -> Result<serde_json::Value, String> {
    let target = default_flake_ref(&installable);
    run_nix_json(&["derivation", "show", &target])
}

/// Queries store path metadata (`nix path-info --json <path>`).
pub fn path_info(path: String) -> Result<serde_json::Value, String> {
    if path.trim().is_empty() {
        return Err("Nix.path_info! requires a store path or installable".to_owned());
    }
    run_nix_json(&["path-info", "--json", path.trim()])
}

/// Searches packages in a flake (`nix search --json <flake_ref> <query>`).
pub fn search(flake_ref: String, query: String) -> Result<serde_json::Value, String> {
    let target = if flake_ref.trim().is_empty() {
        "nixpkgs".to_owned()
    } else {
        flake_ref.trim().to_owned()
    };
    run_nix_json(&["search", "--json", &target, query.trim()])
}

/// Lists Nix garbage-collector roots (`nix-store --gc --print-roots`).
pub fn store_gc_roots(_unit: ()) -> Result<Vec<NixGcRoot>, String> {
    let out = Command::new("nix-store")
        .args(["--gc", "--print-roots"])
        .output()
        .map_err(|e| format!("failed to run `nix-store`: {e}"))?;
    if !out.status.success() {
        return Err(format!(
            "nix-store --gc --print-roots failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    let stdout = String::from_utf8_lossy(&out.stdout);
    let roots = stdout
        .lines()
        .filter_map(|line| {
            let (lhs, rhs) = line.split_once("->")?;
            let link = lhs.trim();
            let target = rhs.trim();
            if link.is_empty() || target.is_empty() {
                None
            } else {
                Some(NixGcRoot {
                    link: link.to_owned(),
                    target: target.to_owned(),
                })
            }
        })
        .collect();
    Ok(roots)
}

/// Runs an installable via `nix run <installable> -- <args...>` and captures output.
pub fn run_installable(installable: String, args: Vec<String>) -> Result<NixRunOutput, String> {
    if installable.trim().is_empty() {
        return Err("Nix.run! requires a non-empty installable".to_owned());
    }
    let mut cmd = Command::new("nix");
    cmd.args([
        "--extra-experimental-features",
        "nix-command flakes",
        "run",
        installable.trim(),
    ]);
    if !args.is_empty() {
        cmd.arg("--");
        cmd.args(&args);
    }
    let out = cmd
        .output()
        .map_err(|e| format!("failed to run `nix run`: {e}"))?;
    Ok(NixRunOutput {
        stdout: String::from_utf8_lossy(&out.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
        exit_code: i64::from(out.status.code().unwrap_or(1)),
        success: out.status.success(),
    })
}

fn default_flake_ref(raw: &str) -> String {
    let t = raw.trim();
    if t.is_empty() {
        ".".to_owned()
    } else {
        t.to_owned()
    }
}

fn run_nix_raw(args: &[&str]) -> Result<String, String> {
    let out = Command::new("nix")
        .args(["--extra-experimental-features", "nix-command flakes"])
        .args(args)
        .output()
        .map_err(|e| format!("failed to execute `nix`: {e}"))?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr).trim().to_owned();
        return Err(format!("nix {} failed: {stderr}", args.join(" ")));
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

fn run_nix_json(args: &[&str]) -> Result<serde_json::Value, String> {
    let raw = run_nix_raw(args)?;
    serde_json::from_str::<serde_json::Value>(&raw)
        .map_err(|e| format!("failed to parse JSON from `nix {}`: {e}", args.join(" ")))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_store_path_validates_nix_base32_hash_and_derivation_name() {
        let parsed = parse_store_path(
            "/nix/store/0123456789abcdfghijklmnpqrsvwxyz-rustc-1.85.0/bin/rustc".to_owned(),
        )
        .expect("valid nix store path");
        assert_eq!(parsed.store_dir, "/nix/store");
        assert_eq!(parsed.hash, "0123456789abcdfghijklmnpqrsvwxyz");
        assert_eq!(parsed.name, "rustc-1.85.0");

        // Invalid characters (`e`, `o`, `u`, `t` are excluded from Nix base32)
        assert!(parse_store_path("/nix/store/eeeeeeeeeeeeeeeeeeeeeeeeeeeeeeee-bad".to_owned()).is_err());
        assert!(parse_store_path("/usr/bin/env".to_owned()).is_err());
    }
}
