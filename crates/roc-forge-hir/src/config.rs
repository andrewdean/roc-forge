use std::collections::BTreeMap;
use std::fmt;
use std::str::FromStr;

/// Validated HTML Custom Element tag name (must start with lowercase ASCII and contain `-`).
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ComponentTag(String);

impl ComponentTag {
    pub fn parse(raw: impl Into<String>) -> Result<Self, ConfigError> {
        let s = raw.into();
        let valid_first = s.bytes().next().is_some_and(|b| b.is_ascii_lowercase());
        let has_hyphen = s.contains('-');
        let valid_chars = s
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-');
        if valid_first && has_hyphen && valid_chars {
            Ok(Self(s))
        } else {
            Err(ConfigError::InvalidComponentTag(s))
        }
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for ComponentTag {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// Target emission mode — illegal combinations are unrepresentable.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum EmitTarget {
    #[default]
    TypeScript,
    JavaScript {
        emit_dts: bool,
    },
    Test,
    Rust,
}

impl FromStr for EmitTarget {
    type Err = ConfigError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "ts" | "typescript" => Ok(Self::TypeScript),
            "js" | "javascript" => Ok(Self::JavaScript { emit_dts: false }),
            "js+dts" | "js-dts" => Ok(Self::JavaScript { emit_dts: true }),
            "test" => Ok(Self::Test),
            "rs" | "rust" => Ok(Self::Rust),
            other => Err(ConfigError::InvalidValue {
                key: "emit.format".into(),
                value: other.into(),
            }),
        }
    }
}

/// Representation of Roc 64-bit integers (`U64` / `I64`) in JS/TS.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Int64Mode {
    #[default]
    Number,
    BigInt,
}

impl FromStr for Int64Mode {
    type Err = ConfigError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "number" => Ok(Self::Number),
            "bigint" => Ok(Self::BigInt),
            other => Err(ConfigError::InvalidValue {
                key: "emit.int64".into(),
                value: other.into(),
            }),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum LightMount {
    #[default]
    FirstChild,
    SelfElement,
}

/// Encodes Light DOM vs Shadow DOM without meaningless boolean/mount combinations.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DomMode {
    Light { mount: LightMount },
    Shadow,
}

impl Default for DomMode {
    fn default() -> Self {
        Self::Light {
            mount: LightMount::FirstChild,
        }
    }
}

/// Expressive JS/TS interop binding kind declared in `[extern.<Mod>.symbols]`.
/// Eliminates the need for hand-written JS wrapper files around ESM libraries.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ExternBinding {
    /// Imported function call: `import { foo } from "..."; foo(a, b)`
    Fn(String),
    /// Imported constructor: `import { Foo } from "..."; new Foo(a, b)`
    New(String),
    /// Instance method on 1st argument: `a.foo(b, c)`
    Method(String),
    /// Static method on imported symbol: `import { Foo } from "..."; Foo.bar(a, b)`
    StaticMethod { target: String, method: String },
    /// Property getter on 1st argument (supports dotted chains): `a.schema.fields`
    Get(String),
    /// Property setter on 1st argument: `((o, v) => { o.prop = v; return o; })(a, b)`
    Set(String),
    /// Imported constant/value (no call): `PostgreSQL` or `EditorView.lineWrapping`
    Value { root: String, path: Option<String> },
    /// Browser/JS global function or value: `encodeURIComponent(a)`
    Global(String),
}

impl ExternBinding {
    /// Parse a symbol spec string from `roc-forge.toml`:
    /// - `"tableFromIPC"` -> `Fn("tableFromIPC")`
    /// - `"new:EditorView"` -> `New("EditorView")`
    /// - `"method:getChildAt"` -> `Method("getChildAt")`
    /// - `"static:DataType.isInt"` -> `StaticMethod { target: "DataType", method: "isInt" }`
    /// - `"get:schema.fields"` -> `Get("schema.fields")`
    /// - `"set:value"` -> `Set("value")`
    /// - `"value:PostgreSQL"` or `"value:EditorView.lineWrapping"` -> `Value`
    /// - `"global:encodeURIComponent"` -> `Global("encodeURIComponent")`
    pub fn parse(raw: &str) -> Result<Self, ConfigError> {
        let trimmed = raw.trim();
        if let Some(rest) = trimmed.strip_prefix("new:") {
            return Ok(Self::New(rest.trim().to_string()));
        }
        if let Some(rest) = trimmed.strip_prefix("method:") {
            return Ok(Self::Method(rest.trim().to_string()));
        }
        if let Some(rest) = trimmed.strip_prefix("static:") {
            let (target, method) = rest.trim().split_once('.').ok_or_else(|| {
                ConfigError::InvalidValue {
                    key: "extern.symbols".into(),
                    value: trimmed.to_string(),
                }
            })?;
            return Ok(Self::StaticMethod {
                target: target.trim().to_string(),
                method: method.trim().to_string(),
            });
        }
        if let Some(rest) = trimmed.strip_prefix("get:") {
            return Ok(Self::Get(rest.trim().to_string()));
        }
        if let Some(rest) = trimmed.strip_prefix("set:") {
            return Ok(Self::Set(rest.trim().to_string()));
        }
        if let Some(rest) = trimmed.strip_prefix("value:") {
            let r = rest.trim();
            return if let Some((root, path)) = r.split_once('.') {
                Ok(Self::Value {
                    root: root.trim().to_string(),
                    path: Some(path.trim().to_string()),
                })
            } else {
                Ok(Self::Value {
                    root: r.to_string(),
                    path: None,
                })
            };
        }
        if let Some(rest) = trimmed.strip_prefix("global:") {
            return Ok(Self::Global(rest.trim().to_string()));
        }
        Ok(Self::Fn(trimmed.to_string()))
    }

    /// Name of the ESM export that must be imported from `from`, if any.
    pub fn imported_symbol(&self) -> Option<&str> {
        match self {
            Self::Fn(name) | Self::New(name) | Self::Value { root: name, .. } => Some(name.as_str()),
            Self::StaticMethod { target, .. } => Some(target.as_str()),
            Self::Method(_) | Self::Get(_) | Self::Set(_) | Self::Global(_) => None,
        }
    }
}

/// External JS/TS ESM module binding configured in `roc-forge.toml`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExternModuleConfig {
    pub roc_module: String,
    pub from: String,
    pub test_from: Option<String>,
    pub default_import: Option<String>,
    /// Explicit Roc `snake_case` -> JS/TS binding descriptor (defaults to `Fn(camelCase)`).
    pub symbols: BTreeMap<String, ExternBinding>,
}

/// Direct Web Component registration spec configured in `roc-forge.toml`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ComponentConfig {
    pub tag: ComponentTag,
    pub roc_module: String,
    pub class_name: String,
    pub dom: DomMode,
    pub observed_attributes: Vec<String>,
    pub properties: Vec<String>,
    pub stylesheets: Vec<String>,
}

/// HTML SSR hypermedia attribute configuration under `[emit.html]` in `roc-forge.toml`.
///
/// Decouples the compiler's `Attr.hm_*` and keyed-element codegen from any single web
/// framework (defaults to `data-hx-*` and `data-key`; frameworks such as `portico` or
/// HTMX can override to `data-pt-` / `hx-` in their project config).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HtmlEmitConfig {
    /// Prefix prepended to `Attr.hm_{get,post,target,swap,trigger,include,push_url}` (default: `"data-hx-"`).
    pub hypermedia_prefix: String,
    /// Attribute emitted for keyed HTML nodes and `Attr.key` / `Attr.hm_key` (default: `"data-key"`).
    pub key_attr: String,
}

impl Default for HtmlEmitConfig {
    fn default() -> Self {
        Self {
            hypermedia_prefix: "data-hx-".into(),
            key_attr: "data-key".into(),
        }
    }
}

/// Opt-in scripting extension configuration under `[extensions]` in `roc-forge.toml`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ExtensionsConfig {
    /// Extension names enabled for scripts in this project (e.g. `enabled = ["k8s"]`).
    pub enabled: Vec<String>,
    /// Optional explicit binary paths keyed by extension name (`[extensions.k8s] path = "..."`).
    pub paths: BTreeMap<String, String>,
}

/// Parsed `roc-forge.toml` project configuration.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProjectConfig {
    pub emit: EmitTarget,
    pub int64: Int64Mode,
    pub sourcemap: bool,
    pub out_dir: String,
    pub include_dirs: Vec<String>,
    pub runtime_import: String,
    pub web_component_runtime_import: String,
    pub html: HtmlEmitConfig,
    pub externs: BTreeMap<String, ExternModuleConfig>,
    /// Rust crate/module path bindings declared via `[rust.extern.<Mod>]` (`path = "roc_cli_std::fs"`).
    pub rust_externs: BTreeMap<String, String>,
    pub components: Vec<ComponentConfig>,
    /// Opt-in scripting extensions (`[extensions]`).
    pub extensions: ExtensionsConfig,
}

impl Default for ProjectConfig {
    fn default() -> Self {
        Self {
            emit: EmitTarget::TypeScript,
            int64: Int64Mode::Number,
            sourcemap: false,
            out_dir: "dist".into(),
            include_dirs: Vec::new(),
            runtime_import: "./roc-runtime.js".into(),
            web_component_runtime_import: "./roc-web-component.js".into(),
            html: HtmlEmitConfig::default(),
            externs: BTreeMap::new(),
            rust_externs: BTreeMap::new(),
            components: Vec::new(),
            extensions: ExtensionsConfig::default(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConfigError {
    Syntax { line: usize, message: String },
    InvalidValue { key: String, value: String },
    MissingField { section: String, field: String },
    InvalidComponentTag(String),
}

impl fmt::Display for ConfigError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Syntax { line, message } => {
                write!(f, "roc-forge.toml:{line}: {message}")
            }
            Self::InvalidValue { key, value } => {
                write!(f, "invalid value `{value}` for `{key}`")
            }
            Self::MissingField { section, field } => {
                write!(f, "missing required field `{field}` in `[{section}]`")
            }
            Self::InvalidComponentTag(tag) => {
                write!(
                    f,
                    "invalid custom element tag `{tag}` (must be lowercase and contain `-`)"
                )
            }
        }
    }
}

impl std::error::Error for ConfigError {}

#[derive(Debug, Clone, PartialEq, Eq)]
enum TomlValue {
    Str(String),
    Bool(bool),
    Array(Vec<String>),
}

impl ProjectConfig {
    /// Parse a `roc-forge.toml` document with zero external dependencies.
    pub fn parse_toml(source: &str) -> Result<Self, ConfigError> {
        let sections = parse_toml_sections(source)?;
        let mut cfg = Self::default();

        if let Some(emit) = sections.get("emit") {
            if let Some(TomlValue::Str(fmt_str)) = emit.get("format") {
                cfg.emit = fmt_str.parse()?;
            }
            if let Some(TomlValue::Str(i64_str)) = emit.get("int64") {
                cfg.int64 = i64_str.parse()?;
            }
            if let Some(sm_val) = emit.get("sourcemap") {
                cfg.sourcemap = match sm_val {
                    TomlValue::Bool(b) => *b,
                    TomlValue::Str(sm) => match sm.as_str() {
                        "true" => true,
                        "false" => false,
                        other => {
                            return Err(ConfigError::InvalidValue {
                                key: "emit.sourcemap".into(),
                                value: other.into(),
                            });
                        }
                    },
                    TomlValue::Array(_) => {
                        return Err(ConfigError::InvalidValue {
                            key: "emit.sourcemap".into(),
                            value: "[...]".into(),
                        });
                    }
                };
            }
            if let Some(TomlValue::Str(dir)) = emit.get("out_dir") {
                cfg.out_dir.clone_from(dir);
            }
            if let Some(TomlValue::Array(dirs)) = emit.get("include") {
                cfg.include_dirs.clone_from(dirs);
            }
            if let Some(TomlValue::Str(rt)) = emit.get("runtime") {
                cfg.runtime_import.clone_from(rt);
            }
            if let Some(TomlValue::Str(wc)) = emit.get("web_component_runtime") {
                cfg.web_component_runtime_import.clone_from(wc);
            }
        }

        if let Some(emit_html) = sections.get("emit.html") {
            if let Some(TomlValue::Str(prefix)) = emit_html.get("hypermedia_prefix") {
                cfg.html.hypermedia_prefix.clone_from(prefix);
            }
            if let Some(TomlValue::Str(key_attr)) = emit_html.get("key_attr") {
                cfg.html.key_attr.clone_from(key_attr);
            }
        }

        if let Some(ext_sec) = sections.get("extensions")
            && let Some(TomlValue::Array(list)) = ext_sec.get("enabled")
        {
            cfg.extensions.enabled.clone_from(list);
        }
        for (sec_name, fields) in &sections {
            if let Some(ext_name) = sec_name.strip_prefix("extensions.")
                && !ext_name.is_empty()
                && let Some(TomlValue::Str(bin_path)) = fields.get("path")
            {
                cfg.extensions
                    .paths
                    .insert(ext_name.to_owned(), bin_path.clone());
            }
        }

        // First collect `[extern.<Mod>]` sections.
        for (sec_name, fields) in &sections {
            if let Some(rest) = sec_name.strip_prefix("extern.") {
                if let Some((mod_name, sub)) = rest.split_once('.') {
                    if sub == "symbols" {
                        let entry = cfg
                            .externs
                            .entry(mod_name.to_string())
                            .or_insert_with(|| ExternModuleConfig {
                                roc_module: mod_name.to_string(),
                                from: String::new(),
                                test_from: None,
                                default_import: None,
                                symbols: BTreeMap::new(),
                            });
                        for (k, v) in fields {
                            if let TomlValue::Str(spec) = v {
                                entry.symbols.insert(k.clone(), ExternBinding::parse(spec)?);
                            }
                        }
                    }
                    continue;
                }
                let from = match fields.get("from") {
                    Some(TomlValue::Str(s)) => s.clone(),
                    _ => {
                        return Err(ConfigError::MissingField {
                            section: sec_name.clone(),
                            field: "from".into(),
                        });
                    }
                };
                let test_from = match fields.get("test_from") {
                    Some(TomlValue::Str(s)) => Some(s.clone()),
                    _ => None,
                };
                let default_import = match fields.get("default") {
                    Some(TomlValue::Str(s)) => Some(s.clone()),
                    _ => None,
                };
                let entry = cfg
                    .externs
                    .entry(rest.to_string())
                    .or_insert_with(|| ExternModuleConfig {
                        roc_module: rest.to_string(),
                        from: String::new(),
                        test_from: None,
                        default_import: None,
                        symbols: BTreeMap::new(),
                    });
                entry.from = from;
                entry.test_from = test_from;
                entry.default_import = default_import;
            } else if let Some(mod_name) = sec_name.strip_prefix("rust.extern.") {
                let path = match fields.get("path") {
                    Some(TomlValue::Str(s)) => s.clone(),
                    _ => {
                        return Err(ConfigError::MissingField {
                            section: sec_name.clone(),
                            field: "path".into(),
                        });
                    }
                };
                cfg.rust_externs.insert(mod_name.to_string(), path);
            }
        }

        // Collect `[component.<tag-name>]` sections.
        for (sec_name, fields) in &sections {
            if let Some(raw_tag) = sec_name.strip_prefix("component.") {
                let tag = ComponentTag::parse(raw_tag)?;
                let roc_module = match fields.get("module") {
                    Some(TomlValue::Str(s)) => s.clone(),
                    _ => {
                        return Err(ConfigError::MissingField {
                            section: sec_name.clone(),
                            field: "module".into(),
                        });
                    }
                };
                let class_name = match fields.get("class_name") {
                    Some(TomlValue::Str(s)) => s.clone(),
                    _ => format!("{}Element", to_pascal_case(tag.as_str())),
                };
                let dom_str = match fields.get("dom") {
                    Some(TomlValue::Str(s)) => s.as_str(),
                    _ => "light",
                };
                let mount_str = match fields.get("mount") {
                    Some(TomlValue::Str(s)) => s.as_str(),
                    _ => "first-child",
                };
                let dom = match dom_str {
                    "shadow" => DomMode::Shadow,
                    "light" => {
                        let mount = match mount_str {
                            "first-child" => LightMount::FirstChild,
                            "self" => LightMount::SelfElement,
                            other => {
                                return Err(ConfigError::InvalidValue {
                                    key: format!("{sec_name}.mount"),
                                    value: other.into(),
                                });
                            }
                        };
                        DomMode::Light { mount }
                    }
                    other => {
                        return Err(ConfigError::InvalidValue {
                            key: format!("{sec_name}.dom"),
                            value: other.into(),
                        });
                    }
                };
                let observed_attributes = match fields.get("observed_attributes") {
                    Some(TomlValue::Array(arr)) => arr.clone(),
                    _ => Vec::new(),
                };
                let properties = match fields.get("properties") {
                    Some(TomlValue::Array(arr)) => arr.clone(),
                    _ => Vec::new(),
                };
                let stylesheets = match fields.get("stylesheets") {
                    Some(TomlValue::Array(arr)) => arr.clone(),
                    None => Vec::new(),
                    Some(TomlValue::Str(s)) => {
                        return Err(ConfigError::InvalidValue {
                            key: format!("{sec_name}.stylesheets"),
                            value: s.clone(),
                        });
                    }
                    Some(TomlValue::Bool(b)) => {
                        return Err(ConfigError::InvalidValue {
                            key: format!("{sec_name}.stylesheets"),
                            value: b.to_string(),
                        });
                    }
                };
                cfg.components.push(ComponentConfig {
                    tag,
                    roc_module,
                    class_name,
                    dom,
                    observed_attributes,
                    properties,
                    stylesheets,
                });
            }
        }

        Ok(cfg)
    }

    pub fn component_for_module(&self, module_name: &str) -> Option<&ComponentConfig> {
        self.components
            .iter()
            .find(|c| c.roc_module == module_name)
    }
}

fn parse_toml_sections(
    source: &str,
) -> Result<BTreeMap<String, BTreeMap<String, TomlValue>>, ConfigError> {
    let mut sections: BTreeMap<String, BTreeMap<String, TomlValue>> = BTreeMap::new();
    let mut current_section = String::new();

    for (idx, raw_line) in source.lines().enumerate() {
        let line_no = idx + 1;
        let line = strip_toml_comment(raw_line).trim();
        if line.is_empty() {
            continue;
        }
        if let Some(inner) = line.strip_prefix('[').and_then(|s| s.strip_suffix(']')) {
            current_section = inner.trim().to_string();
            sections.entry(current_section.clone()).or_default();
            continue;
        }
        let Some((key, raw_val)) = line.split_once('=') else {
            return Err(ConfigError::Syntax {
                line: line_no,
                message: format!("expected `key = value`, found `{line}`"),
            });
        };
        let key = key.trim().to_string();
        let val = parse_toml_value(raw_val.trim(), line_no)?;
        sections
            .entry(current_section.clone())
            .or_default()
            .insert(key, val);
    }

    Ok(sections)
}

fn strip_toml_comment(line: &str) -> &str {
    let mut in_str = false;
    let mut escaped = false;
    for (idx, ch) in line.char_indices() {
        if in_str {
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == '"' {
                in_str = false;
            }
        } else if ch == '"' {
            in_str = true;
        } else if ch == '#' {
            return &line[..idx];
        }
    }
    line
}

fn parse_toml_value(raw: &str, line: usize) -> Result<TomlValue, ConfigError> {
    if raw == "true" {
        return Ok(TomlValue::Bool(true));
    }
    if raw == "false" {
        return Ok(TomlValue::Bool(false));
    }
    if let Some(inner) = raw.strip_prefix('"').and_then(|s| s.strip_suffix('"')) {
        return Ok(TomlValue::Str(unescape_toml_str(inner)));
    }
    if let Some(inner) = raw.strip_prefix('[').and_then(|s| s.strip_suffix(']')) {
        let items = inner
            .split(',')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|item| {
                item.strip_prefix('"')
                    .and_then(|s| s.strip_suffix('"'))
                    .map(unescape_toml_str)
                    .ok_or_else(|| ConfigError::Syntax {
                        line,
                        message: format!("expected quoted string in array, found `{item}`"),
                    })
            })
            .collect::<Result<Vec<_>, _>>()?;
        return Ok(TomlValue::Array(items));
    }
    Err(ConfigError::Syntax {
        line,
        message: format!("unsupported TOML value `{raw}`"),
    })
}

fn unescape_toml_str(s: &str) -> String {
    s.replace("\\\"", "\"").replace("\\\\", "\\")
}

/// Convert `kebab-case` or `snake_case` to `PascalCase` (e.g. `arrow-kpi` -> `ArrowKpi`).
pub fn to_pascal_case(s: &str) -> String {
    s.split(['-', '_'])
        .filter(|part| !part.is_empty())
        .map(|part| {
            let mut chars = part.chars();
            chars.next().map_or_else(String::new, |first| {
                first.to_uppercase().chain(chars).collect()
            })
        })
        .collect()
}

/// Convert `snake_case` to `camelCase` (e.g. `table_from_ipc` -> `tableFromIpc`).
pub fn to_camel_case(s: &str) -> String {
    let mut parts = s.split('_').filter(|part| !part.is_empty());
    let Some(first) = parts.next() else {
        return String::new();
    };
    let rest: String = parts
        .map(|part| {
            let mut chars = part.chars();
            chars.next().map_or_else(String::new, |c| {
                c.to_uppercase().chain(chars).collect()
            })
        })
        .collect();
    format!("{first}{rest}")
}

/// Convert `PascalCase`, `camelCase`, or `kebab-case` to Rust `snake_case`
/// (e.g. `TradesDomain` -> `trades_domain`, `Trades10mDomain` -> `trades10m_domain`, `EventBus` -> `event_bus`).
pub fn to_snake_case(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 4);
    let chars: Vec<char> = s.chars().collect();
    for (idx, &ch) in chars.iter().enumerate() {
        if ch == '-' || ch == '_' {
            if !out.ends_with('_') && !out.is_empty() {
                out.push('_');
            }
            continue;
        }
        if ch.is_ascii_uppercase() {
            let prev_is_lower_or_digit =
                idx > 0 && (chars[idx - 1].is_ascii_lowercase() || chars[idx - 1].is_ascii_digit());
            let next_is_lower = chars
                .get(idx + 1)
                .is_some_and(char::is_ascii_lowercase);
            let prev_is_upper = idx > 0 && chars[idx - 1].is_ascii_uppercase();
            if !out.is_empty()
                && !out.ends_with('_')
                && (prev_is_lower_or_digit || (prev_is_upper && next_is_lower))
            {
                out.push('_');
            }
            out.push(ch.to_ascii_lowercase());
        } else {
            out.push(ch);
        }
    }
    out
}
