//! Process environment and working directory helpers.

pub fn cwd(_unit: ()) -> Result<String, String> {
    std::env::current_dir()
        .map(|p| p.to_string_lossy().into_owned())
        .map_err(|e| format!("failed to get cwd: {e}"))
}

pub fn var(name: String) -> Result<String, String> {
    std::env::var(&name).map_err(|e| format!("env var `{name}`: {e}"))
}

pub fn var_or(name: String, default: String) -> String {
    std::env::var(&name)
        .ok()
        .filter(|v| !v.is_empty())
        .unwrap_or(default)
}
