//! Safe filesystem operations returning typed `Result<T, String>`.

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileStat {
    pub exists: bool,
    pub is_file: bool,
    pub is_dir: bool,
    pub size: u64,
}

pub fn read_utf8(path: String) -> Result<String, String> {
    std::fs::read_to_string(&path).map_err(|e| format!("read `{path}`: {e}"))
}

pub fn read_bytes(path: String) -> Result<Vec<u8>, String> {
    std::fs::read(&path).map_err(|e| format!("read `{path}`: {e}"))
}

pub fn write_utf8(path: String, content: String) -> Result<(), String> {
    std::fs::write(&path, content).map_err(|e| format!("write `{path}`: {e}"))
}

pub fn write_bytes(path: String, bytes: Vec<u8>) -> Result<(), String> {
    std::fs::write(&path, bytes).map_err(|e| format!("write `{path}`: {e}"))
}

pub fn write_atomic(path: String, content: String) -> Result<(), String> {
    let target = std::path::Path::new(&path);
    if let Some(parent) = target.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent)
            .map_err(|e| format!("mkdir `{}`: {e}", parent.display()))?;
    }
    let tmp = format!("{path}.tmp.{}", std::process::id());
    std::fs::write(&tmp, content).map_err(|e| format!("write `{tmp}`: {e}"))?;
    std::fs::rename(&tmp, &path).map_err(|e| format!("rename `{tmp}` -> `{path}`: {e}"))
}

pub fn stat(path: String) -> Result<FileStat, String> {
    match std::fs::metadata(&path) {
        Ok(meta) => Ok(FileStat {
            exists: true,
            is_file: meta.is_file(),
            is_dir: meta.is_dir(),
            size: meta.len(),
        }),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(FileStat {
            exists: false,
            is_file: false,
            is_dir: false,
            size: 0,
        }),
        Err(e) => Err(format!("stat `{path}`: {e}")),
    }
}

pub fn exists(path: String) -> Result<bool, String> {
    std::path::Path::new(&path)
        .try_exists()
        .map_err(|e| format!("exists `{path}`: {e}"))
}

pub fn list_dir(path: String) -> Result<Vec<String>, String> {
    let mut entries = Vec::new();
    for entry in std::fs::read_dir(&path).map_err(|e| format!("read_dir `{path}`: {e}"))? {
        let entry = entry.map_err(|e| format!("dir entry `{path}`: {e}"))?;
        if let Some(name) = entry.file_name().to_str() {
            entries.push(name.to_string());
        }
    }
    entries.sort();
    Ok(entries)
}

pub fn mkdir_all(path: String) -> Result<(), String> {
    std::fs::create_dir_all(&path).map_err(|e| format!("mkdir_all `{path}`: {e}"))
}

pub fn create_dir(path: String) -> Result<(), String> {
    std::fs::create_dir(&path).map_err(|e| format!("create_dir `{path}`: {e}"))
}

pub fn remove_dir(path: String) -> Result<(), String> {
    std::fs::remove_dir(&path).map_err(|e| format!("remove_dir `{path}`: {e}"))
}

pub fn remove_dir_all(path: String) -> Result<(), String> {
    std::fs::remove_dir_all(&path).map_err(|e| format!("remove_dir_all `{path}`: {e}"))
}

pub fn copy(from: String, to: String) -> Result<u64, String> {
    std::fs::copy(&from, &to).map_err(|e| format!("copy `{from}` -> `{to}`: {e}"))
}

pub fn remove_file(path: String) -> Result<(), String> {
    std::fs::remove_file(&path).map_err(|e| format!("remove_file `{path}`: {e}"))
}
