//! Regular expression matching backed by the Rust `regex` crate.

pub fn is_match(pattern: String, haystack: String) -> Result<bool, String> {
    let re = regex::Regex::new(&pattern).map_err(|e| format!("invalid regex `{pattern}`: {e}"))?;
    Ok(re.is_match(&haystack))
}

pub fn replace_all(pattern: String, haystack: String, replacement: String) -> Result<String, String> {
    let re = regex::Regex::new(&pattern).map_err(|e| format!("invalid regex `{pattern}`: {e}"))?;
    Ok(re.replace_all(&haystack, replacement.as_str()).into_owned())
}
