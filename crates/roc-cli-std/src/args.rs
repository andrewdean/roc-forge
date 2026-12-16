//! Pure functional CLI argument parser matching `ops.Args` in `platform/roc-ops`.

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedArgs {
    pub flags: Vec<String>,
    pub options: Vec<(String, String)>,
    pub positionals: Vec<String>,
}

pub fn parse(argv: Vec<String>) -> ParsedArgs {
    let mut flags = Vec::new();
    let mut options = Vec::new();
    let mut positionals = Vec::new();
    let mut after_double_dash = false;

    for arg in argv {
        if after_double_dash {
            positionals.push(arg);
            continue;
        }
        if arg == "--" {
            after_double_dash = true;
            continue;
        }
        if let Some(rest) = arg.strip_prefix("--") {
            if let Some((k, v)) = rest.split_once('=') {
                options.push((k.to_string(), v.to_string()));
            } else {
                flags.push(arg);
            }
        } else if arg.starts_with('-') && arg.len() > 1 {
            flags.push(arg);
        } else {
            positionals.push(arg);
        }
    }

    ParsedArgs {
        flags,
        options,
        positionals,
    }
}

pub fn has_flag(parsed: ParsedArgs, flag: String) -> bool {
    parsed.flags.iter().any(|f| f == &flag)
}

pub fn has_any_flag(parsed: ParsedArgs, candidates: Vec<String>) -> bool {
    candidates
        .iter()
        .any(|cand| parsed.flags.iter().any(|f| f == cand))
}

pub fn unknown_flags(parsed: ParsedArgs, allowed: Vec<String>) -> Vec<String> {
    parsed
        .flags
        .into_iter()
        .filter(|f| !allowed.iter().any(|a| a == f))
        .collect()
}

pub fn get_opt(parsed: ParsedArgs, key: String) -> Result<String, String> {
    parsed
        .options
        .into_iter()
        .find(|(k, _)| k == &key)
        .map(|(_, v)| v)
        .ok_or_else(|| format!("missing option `--{key}`"))
}

pub fn get_opt_or(parsed: ParsedArgs, key: String, default: String) -> String {
    parsed
        .options
        .into_iter()
        .find(|(k, _)| k == &key)
        .map_or(default, |(_, v)| v)
}
