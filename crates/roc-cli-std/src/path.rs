//! Path manipulation helpers.

use std::path::Path;

pub fn join(base: String, part: String) -> String {
    Path::new(&base)
        .join(&part)
        .to_string_lossy()
        .into_owned()
}

pub fn basename(path: String) -> String {
    Path::new(&path)
        .file_name()
        .map_or_else(String::new, |s| s.to_string_lossy().into_owned())
}

pub fn dirname(path: String) -> String {
    Path::new(&path)
        .parent()
        .map_or_else(String::new, |s| s.to_string_lossy().into_owned())
}
