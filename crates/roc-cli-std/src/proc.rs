//! Subprocess execution helpers with functional builder chaining.

use std::process::{Command, Stdio};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CmdSpec {
    pub program: String,
    pub args: Vec<String>,
    pub cwd: Option<String>,
    pub env: Vec<(String, String)>,
    pub inherit_io: bool,
    pub clear_envs: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProcOutput {
    pub exit_code: i32,
    pub stdout: String,
    pub stderr: String,
}

pub type Output = ProcOutput;

pub fn cmd(program: String, args: Vec<String>) -> CmdSpec {
    CmdSpec {
        program,
        args,
        cwd: None,
        env: Vec::new(),
        inherit_io: false,
        clear_envs: false,
    }
}

pub fn with_cwd(mut spec: CmdSpec, dir: String) -> CmdSpec {
    spec.cwd = Some(dir);
    spec
}

pub fn with_env(mut spec: CmdSpec, extra: Vec<(String, String)>) -> CmdSpec {
    spec.env.extend(extra);
    spec
}

pub fn with_inherit_io(mut spec: CmdSpec) -> CmdSpec {
    spec.inherit_io = true;
    spec
}

pub fn with_clear_envs(mut spec: CmdSpec) -> CmdSpec {
    spec.clear_envs = true;
    spec
}

pub fn which(binary: String) -> Result<Result<String, ()>, String> {
    let path_var = std::env::var_os("PATH").unwrap_or_default();
    for dir in std::env::split_paths(&path_var) {
        let candidate = dir.join(&binary);
        if candidate.is_file() {
            return Ok(Ok(candidate.to_string_lossy().into_owned()));
        }
    }
    Ok(Err(()))
}

pub fn run(spec: CmdSpec) -> Result<ProcOutput, String> {
    let mut command = Command::new(&spec.program);
    command.args(&spec.args);
    if let Some(dir) = &spec.cwd {
        command.current_dir(dir);
    }
    if spec.clear_envs {
        command.env_clear();
    }
    for (k, v) in &spec.env {
        command.env(k, v);
    }

    if spec.inherit_io {
        let status = command
            .stdin(Stdio::inherit())
            .stdout(Stdio::inherit())
            .stderr(Stdio::inherit())
            .status()
            .map_err(|e| format!("spawn `{}`: {e}", spec.program))?;
        Ok(ProcOutput {
            exit_code: status.code().unwrap_or(1),
            stdout: String::new(),
            stderr: String::new(),
        })
    } else {
        let output = command
            .output()
            .map_err(|e| format!("spawn `{}`: {e}", spec.program))?;
        Ok(ProcOutput {
            exit_code: output.status.code().unwrap_or(1),
            stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
        })
    }
}

pub fn exec(spec: CmdSpec) -> Result<ProcOutput, String> {
    let program = spec.program.clone();
    let out = run(spec)?;
    if out.exit_code == 0 {
        Ok(out)
    } else {
        let detail = if out.stderr.trim().is_empty() {
            out.stdout.trim().to_string()
        } else {
            out.stderr.trim().to_string()
        };
        Err(format!(
            "`{program}` exited with status {}: {detail}",
            out.exit_code
        ))
    }
}
