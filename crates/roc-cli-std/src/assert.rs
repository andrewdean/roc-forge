//! Safe assertions returning `Result<(), String>`.

pub fn is_true(cond: bool, msg: String) -> Result<(), String> {
    if cond { Ok(()) } else { Err(msg) }
}

pub fn eq_str(actual: String, expected: String, label: String) -> Result<(), String> {
    if actual == expected {
        Ok(())
    } else {
        Err(format!("{label}: expected `{expected}`, got `{actual}`"))
    }
}

pub fn eq_u64(actual: u64, expected: u64, label: String) -> Result<(), String> {
    if actual == expected {
        Ok(())
    } else {
        Err(format!("{label}: expected {expected}, got {actual}"))
    }
}

pub fn contains(haystack: String, needle: String, label: String) -> Result<(), String> {
    if haystack.contains(needle.as_str()) {
        Ok(())
    } else {
        Err(format!("{label}: expected output to contain `{needle}`"))
    }
}
