use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};
use std::str::FromStr;

/// UI stack preset for `roc-forge init`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum UiPreset {
    /// Pure Roc + zero-bundler ESM output (no Node/pnpm required).
    #[default]
    Minimal,
    /// Tailwind v4 utilities + Web Awesome 3 (single token system, no `DaisyUI`).
    Wa,
    /// Tailwind v4 + `DaisyUI` v5 + cherry-picked Web Awesome 3 primitives.
    Daisy,
}

impl FromStr for UiPreset {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "minimal" | "none" => Ok(Self::Minimal),
            "wa" | "webawesome" => Ok(Self::Wa),
            "daisy" | "daisyui" => Ok(Self::Daisy),
            other => Err(format!(
                "invalid --ui `{other}` (expected `minimal`, `wa`, or `daisy`)"
            )),
        }
    }
}

impl fmt::Display for UiPreset {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Minimal => write!(f, "minimal"),
            Self::Wa => write!(f, "wa"),
            Self::Daisy => write!(f, "daisy"),
        }
    }
}

/// Validated mode for `roc-forge init`: a full starter project, a Shadow DOM Web Component, a native Roc->Rust CLI, or stdlib stubs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InitMode {
    FullProject { ui: UiPreset, hmr: bool },
    StubsOnly { hmr: bool },
    WebComponent,
    RocCli { cli_std_path: Option<String> },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScaffoldFile {
    pub rel_path: &'static str,
    pub content: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ScaffoldSummary {
    pub written: Vec<PathBuf>,
    pub skipped: Vec<PathBuf>,
}

/// Pure scaffold planner: returns the ordered list of files to generate without performing I/O.
#[must_use]
pub fn plan_scaffold(mode: InitMode, project_name: &str) -> Vec<ScaffoldFile> {
    let safe_name = sanitize_package_name(project_name);
    match mode {
        InitMode::WebComponent => {
            let tag_name = if safe_name.contains('-') {
                safe_name
            } else if safe_name.is_empty() {
                "rf-widget".to_string()
            } else {
                format!("rf-{safe_name}")
            };
            vec![
                ScaffoldFile {
                    rel_path: "main.roc",
                    content: "package [Widget] {\n    web: \"./target/roc-forge/std/main.roc\",\n}\n"
                        .to_string(),
                },
                ScaffoldFile {
                    rel_path: "Widget.roc",
                    content: web_component_roc(&tag_name),
                },
                ScaffoldFile {
                    rel_path: "roc-forge.toml",
                    content: web_component_toml(&tag_name),
                },
            ]
        }
        InitMode::RocCli { cli_std_path } => {
            let crate_name = safe_name.replace('-', "_");
            match cli_std_path {
                Some(std_path) => vec![
                    ScaffoldFile {
                        rel_path: "Cargo.toml",
                        content: roc_cli_std_cargo_toml(&crate_name, &safe_name, &std_path),
                    },
                    ScaffoldFile {
                        rel_path: "roc-forge.toml",
                        content: ROC_CLI_STD_TOML.to_string(),
                    },
                    ScaffoldFile {
                        rel_path: "roc/CliHelper.roc",
                        content: ROC_CLI_HELPER_ROC.to_string(),
                    },
                    ScaffoldFile {
                        rel_path: "roc/main.roc",
                        content: roc_cli_std_main_roc(&safe_name),
                    },
                    ScaffoldFile {
                        rel_path: "README.md",
                        content: roc_cli_readme(&safe_name),
                    },
                ],
                None => vec![
                    ScaffoldFile {
                        rel_path: "Cargo.toml",
                        content: roc_cli_cargo_toml(&crate_name, &safe_name),
                    },
                    ScaffoldFile {
                        rel_path: "roc-forge.toml",
                        content: "[emit]\nformat = \"rs\"\nout_dir = \"src/gen\"\n".to_string(),
                    },
                    ScaffoldFile {
                        rel_path: "roc/CliHelper.roc",
                        content: ROC_CLI_HELPER_ROC.to_string(),
                    },
                    ScaffoldFile {
                        rel_path: "roc/main.roc",
                        content: roc_cli_main_roc(&safe_name),
                    },
                    ScaffoldFile {
                        rel_path: "README.md",
                        content: roc_cli_readme(&safe_name),
                    },
                ],
            }
        }
        InitMode::StubsOnly { hmr } => {
            let mut files = stdlib_stub_files();
            if hmr {
                files.push(ScaffoldFile {
                    rel_path: "DevReload.roc",
                    content: DEV_RELOAD_ROC.to_string(),
                });
            }
            files
        }
        InitMode::FullProject { ui, hmr } => {
            let mut files = stdlib_stub_files();
            if hmr {
                files.push(ScaffoldFile {
                    rel_path: "DevReload.roc",
                    content: DEV_RELOAD_ROC.to_string(),
                });
            }
            files.push(ScaffoldFile {
                rel_path: "HelloIsland.roc",
                content: hello_island_roc(ui),
            });
            files.push(ScaffoldFile {
                rel_path: "roc-forge.toml",
                content: roc_forge_toml(ui, hmr),
            });
            files.push(ScaffoldFile {
                rel_path: "index.html",
                content: index_html(&safe_name, ui, hmr),
            });
            match ui {
                UiPreset::Minimal => {}
                UiPreset::Wa | UiPreset::Daisy => {
                    files.push(ScaffoldFile {
                        rel_path: "package.json",
                        content: package_json(&safe_name, ui),
                    });
                    files.push(ScaffoldFile {
                        rel_path: "pnpm-workspace.yaml",
                        content: PNPM_WORKSPACE_YAML.to_string(),
                    });
                    files.push(ScaffoldFile {
                        rel_path: "styles/app.css",
                        content: app_css(ui, hmr),
                    });
                    files.push(ScaffoldFile {
                        rel_path: "mise.toml",
                        content: mise_toml(ui, hmr),
                    });
                }
            }
            files
        }
    }
}

/// Relative path under a project root where `roc-forge` generates its native Roc 0.1.0 stdlib package.
///
/// Mirrors Cargo's `target/` convention so source directories stay free of copied stub files
/// while native `roc check`, `roc test`, and Roc LSP resolve `import web.Js` / `import web.JsJson`
/// via a root `main.roc` (`package [] { web: "./target/roc-forge/std/main.roc" }`).
pub const STD_PACKAGE_REL_DIR: &str = "target/roc-forge/std";

/// Pure planner for the generated native Roc 0.1.0 package emitted under `target/roc-forge/std/`.
#[must_use]
pub fn plan_std_package() -> Vec<ScaffoldFile> {
    let mut files = vec![ScaffoldFile {
        rel_path: "main.roc",
        content: "package [Js, JsJson, Attr, Html, Ui] {}\n".to_string(),
    }];
    files.extend(stdlib_stub_files());
    files.extend(elm_html_stub_files());
    files
}

/// Materializes `target/roc-forge/std/` under `project_root`, writing files only when missing or
/// changed so file mtimes remain stable for Roc's incremental compiler cache and LSP.
pub fn sync_std_package(project_root: &Path) -> std::io::Result<PathBuf> {
    let std_dir = project_root.join(STD_PACKAGE_REL_DIR);
    fs::create_dir_all(&std_dir)?;
    for file in plan_std_package() {
        let dest = std_dir.join(file.rel_path);
        let unchanged = fs::read_to_string(&dest).is_ok_and(|existing| existing == file.content);
        if !unchanged {
            if let Some(parent) = dest.parent() {
                fs::create_dir_all(parent)?;
            }
            fs::write(&dest, &file.content)?;
        }
    }
    Ok(std_dir)
}

/// Materializes planned scaffold files onto disk, skipping existing files unless `force` is true.
pub fn write_scaffold(
    target_dir: &Path,
    files: &[ScaffoldFile],
    force: bool,
) -> std::io::Result<ScaffoldSummary> {
    fs::create_dir_all(target_dir)?;
    let mut summary = ScaffoldSummary::default();
    for file in files {
        let dest = target_dir.join(file.rel_path);
        if dest.exists() && !force {
            summary.skipped.push(dest);
            continue;
        }
        if let Some(parent) = dest.parent() {
            fs::create_dir_all(parent)?;
        }
        fs::write(&dest, &file.content)?;
        summary.written.push(dest);
    }
    Ok(summary)
}

fn sanitize_package_name(raw: &str) -> String {
    let cleaned: String = raw
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c.to_ascii_lowercase()
            } else {
                '-'
            }
        })
        .collect();
    let trimmed = cleaned.trim_matches('-');
    if trimmed.is_empty() {
        "roc-forge-app".to_string()
    } else {
        trimmed.to_string()
    }
}

fn stdlib_stub_files() -> Vec<ScaffoldFile> {
    vec![
        ScaffoldFile {
            rel_path: "Js.roc",
            content: JS_STUB_ROC.to_string(),
        },
        ScaffoldFile {
            rel_path: "JsJson.roc",
            content: JS_JSON_STUB_ROC.to_string(),
        },
        ScaffoldFile {
            rel_path: "Ui.roc",
            content: UI_STUB_ROC.to_string(),
        },
    ]
}

fn elm_html_stub_files() -> [ScaffoldFile; 2] {
    [
        ScaffoldFile {
            rel_path: "Attr.roc",
            content: ATTR_STUB_ROC.to_string(),
        },
        ScaffoldFile {
            rel_path: "Html.roc",
            content: HTML_STUB_ROC.to_string(),
        },
    ]
}

fn web_component_toml(tag_name: &str) -> String {
    format!(
        "\
[emit]
format = \"js+dts\"
out_dir = \"dist\"
int64 = \"number\"
sourcemap = true
runtime = \"@roc-forge/runtime\"
web_component_runtime = \"@roc-forge/wc\"

[component.{tag_name}]
module = \"Widget\"
dom = \"shadow\"
mount = \"self\"
observed_attributes = [\"label\", \"display-mode\"]
"
    )
}

fn web_component_roc(tag_name: &str) -> String {
    format!(
        r#"import web.Attr
import web.Html

Widget :: {{
    label : Str,
    clicks : I64,
}} .{{
    init : Widget
    init = {{
        label: "Ready",
        clicks: 0,
    }}

    on_attr : Str, Str, Widget -> Widget
    on_attr = |name, value, model| {{
        if name == "label" {{
            {{ ..model, label: value }}
        }} else {{
            model
        }}
    }}

    update : Str, Str, Widget -> Widget
    update = |action, _payload, model| {{
        if action == "ping" {{
            {{ ..model, clicks: model.clicks + 1 }}
        }} else {{
            model
        }}
    }}

    view : Widget -> Html.Node
    view = |model| {{
        Html.div(
            [Attr.class("w-stack"), Attr.attr("data-component", "{tag_name}")],
            [
                Html.div(
                    [Attr.class("w-row")],
                    [
                        Html.span([Attr.class("pill pill-primary")], [Html.text(model.label)]),
                    ],
                ),
                Html.button(
                    [Attr.class("btn btn-primary btn-sm"), Attr.on_click("ping")],
                    [Html.text("Ping (${{model.clicks.to_str()}})")],
                ),
            ],
        )
    }}
}}

expect Widget.update("ping", "", Widget.init).clicks == 1
"#
    )
}

fn roc_forge_toml(ui: UiPreset, hmr: bool) -> String {
    let out_dir = match ui {
        UiPreset::Minimal => "dist",
        UiPreset::Wa | UiPreset::Daisy => "static/gen",
    };
    let mut out = format!(
        "\
[emit]
format = \"js+dts\"
out_dir = \"{out_dir}\"
int64 = \"number\"
sourcemap = true

[component.hello-island]
module = \"HelloIsland\"
dom = \"light\"
mount = \"self\"
observed_attributes = [\"label\"]
"
    );
    if hmr {
        out.push_str(
            "\n[component.dev-reload]\n\
module = \"DevReload\"\n\
dom = \"light\"\n\
mount = \"self\"\n",
        );
    }
    out
}

fn hello_island_roc(ui: UiPreset) -> String {
    let (card_cls, btn_cls, badge_cls) = match ui {
        UiPreset::Minimal => (
            "roc-card",
            "roc-btn",
            "roc-badge",
        ),
        UiPreset::Wa => (
            "rounded-xl border p-6 shadow-sm max-w-md space-y-4",
            "px-3 py-1.5 rounded-lg border font-medium cursor-pointer",
            "px-2.5 py-0.5 rounded-full text-xs font-semibold border tabular-nums",
        ),
        UiPreset::Daisy => (
            "card bg-base-100 border border-base-300 shadow-sm max-w-md p-6 space-y-4",
            "btn btn-primary btn-sm",
            "badge badge-neutral tabular-nums",
        ),
    };

    format!(
        r#"# Pure Roc 0.1.0 Interactive Web Component Island: `<hello-island>` (0 hand-written JS)

import Ui

HelloIsland :: {{}}.{{
    Model : {{
        label : Str,
        count : I64,
    }}

    Msg : [
        AttrChanged(Str, Str),
        Increment,
        Decrement,
        Reset,
    ]

    init : List(Ui.AttrEntry) -> (Model, List(Ui.Cmd(Msg)))
    init = |attrs| {{
        raw_label = Ui.get_attr(attrs, "label")
        label = if raw_label == "" {{ "Roc Web Component" }} else {{ raw_label }}
        ({{ label, count: 0 }}, [])
    }}

    update : Model, Msg -> (Model, List(Ui.Cmd(Msg)))
    update = |model, msg| match msg {{
        AttrChanged("label", value) =>
            ({{ ..model, label: if value == "" {{ model.label }} else {{ value }} }}, [])
        Increment => ({{ ..model, count: model.count + 1 }}, [])
        Decrement => ({{ ..model, count: model.count - 1 }}, [])
        Reset => ({{ ..model, count: 0 }}, [])
        _ => (model, [])
    }}

    subscriptions : Model -> List(Ui.Sub)
    subscriptions = |_| []

    view : Model -> Ui.VNode(Msg)
    view = |model|
        Ui.el(
            "section",
            [Ui.attr("class", "{card_cls}")],
            [
                Ui.el(
                    "div",
                    [Ui.attr("class", "flex items-center justify-between gap-2")],
                    [
                        Ui.el("h2", [Ui.attr("class", "text-lg font-semibold")], [Ui.text(model.label)]),
                        Ui.el("span", [Ui.attr("class", "{badge_cls}")], [Ui.text("Count: ${{model.count.to_str()}}")]),
                    ],
                ),
                Ui.el(
                    "div",
                    [Ui.attr("class", "flex items-center gap-2")],
                    [
                        Ui.el_ev("button", [Ui.attr("type", "button"), Ui.attr("class", "{btn_cls}")], [Ui.on_click(Decrement)], [Ui.text("-")]),
                        Ui.el_ev("button", [Ui.attr("type", "button"), Ui.attr("class", "{btn_cls}")], [Ui.on_click(Increment)], [Ui.text("+1")]),
                        Ui.el_ev("button", [Ui.attr("type", "button"), Ui.attr("class", "{btn_cls}")], [Ui.on_click(Reset)], [Ui.text("Reset")]),
                    ],
                ),
            ],
        )
}}

expect {{
    (m0, _) = HelloIsland.init([Ui.attr("label", "Counter")])
    (m1, _) = HelloIsland.update(m0, Increment)
    (m2, _) = HelloIsland.update(m1, Increment)
    (m3, _) = HelloIsland.update(m2, Decrement)
    m0.label == "Counter" and m2.count == 2 and m3.count == 1
}}
"#
    )
}

fn index_html(project_name: &str, ui: UiPreset, hmr: bool) -> String {
    let dev_tag = if hmr {
        "\n  <dev-reload></dev-reload>"
    } else {
        ""
    };
    match ui {
        UiPreset::Minimal => {
            let dev_script = if hmr {
                "\n  <script type=\"module\" src=\"./dist/DevReload.js\"></script>"
            } else {
                ""
            };
            format!(
                "<!doctype html>\n\
<html lang=\"en\">\n\
<head>\n\
  <meta charset=\"utf-8\" />\n\
  <meta name=\"viewport\" content=\"width=device-width, initial-scale=1\" />\n\
  <title>{project_name} · roc-forge</title>\n\
  <script type=\"module\" src=\"./dist/HelloIsland.js\"></script>{dev_script}\n\
</head>\n\
<body>\n\
  <main style=\"font-family: system-ui, sans-serif; padding: 2rem;\">\n\
    <hello-island label=\"{project_name}\"></hello-island>\n\
  </main>{dev_tag}\n\
</body>\n\
</html>\n"
            )
        }
        UiPreset::Wa | UiPreset::Daisy => format!(
            "<!doctype html>\n\
<html lang=\"en\">\n\
<head>\n\
  <meta charset=\"utf-8\" />\n\
  <meta name=\"viewport\" content=\"width=device-width, initial-scale=1\" />\n\
  <title>{project_name} · roc-forge ({ui})</title>\n\
  <link rel=\"stylesheet\" href=\"/static/dist/app.css\" />\n\
  <script type=\"module\" src=\"/static/dist/bundle.js\"></script>\n\
</head>\n\
<body class=\"min-h-screen p-8\">\n\
  <main class=\"max-w-3xl mx-auto space-y-6\">\n\
    <hello-island label=\"{project_name}\"></hello-island>\n\
  </main>{dev_tag}\n\
</body>\n\
</html>\n"
        ),
    }
}

fn package_json(project_name: &str, ui: UiPreset) -> String {
    let daisy_dep = match ui {
        UiPreset::Daisy => "\n    \"daisyui\": \"^5.5.0\",",
        UiPreset::Minimal | UiPreset::Wa => "",
    };
    format!(
        "{{
  \"name\": \"{project_name}\",
  \"private\": true,
  \"type\": \"module\",
  \"dependencies\": {{
    \"@awesome.me/webawesome\": \"^3.0.0\"
  }},
  \"devDependencies\": {{
    \"@tailwindcss/cli\": \"^4.1.0\",{daisy_dep}
    \"esbuild\": \"^0.25.0\",
    \"tailwindcss\": \"^4.1.0\"
  }}
}}
"
    )
}

fn app_css(ui: UiPreset, hmr: bool) -> String {
    let daisy_plugin = match ui {
        UiPreset::Daisy => "\n@plugin \"daisyui\" {\n  themes: light --default, dark --prefersdark;\n}\n",
        UiPreset::Minimal | UiPreset::Wa => "\n",
    };
    let dev_source = if hmr {
        "@source \"../DevReload.roc\";\n"
    } else {
        ""
    };
    let hmr_rule = if hmr {
        "\n#dev-hmr-badge[data-css-swaps]:not([data-css-swaps=\"0\"]) {\n  border-color: #16a34a;\n  color: #16a34a;\n}\n"
    } else {
        ""
    };
    format!(
        "/* Generated by `roc-forge init --ui={ui}` */\n\
@import \"tailwindcss\";{daisy_plugin}\
@import \"../static/dist/wa-theme.css\";\n\n\
@source \"../HelloIsland.roc\";\n\
{dev_source}\n\
.tabular-nums {{\n\
  font-variant-numeric: tabular-nums;\n\
}}\n\
{hmr_rule}"
    )
}

fn mise_toml(_ui: UiPreset, hmr: bool) -> String {
    let dev_import = if hmr {
        "import \"./static/gen/DevReload.js\";\n"
    } else {
        ""
    };
    format!(
        "[tools]\n\
\"github:roc-lang/roc\" = \"0.1.0\"\n\
pnpm = \"latest\"\n\n\
[tasks.build-islands]\n\
description = \"Transpile pure Roc Web Components into static/gen/\"\n\
run = \"roc-forge build . --config roc-forge.toml --emit=js+dts --sourcemap --out static/gen\"\n\n\
[tasks.bundle-wa-theme]\n\
description = \"Bundle Web Awesome theme CSS via esbuild\"\n\
run = \"\"\"\n\
mkdir -p static/dist\n\
pnpm exec esbuild node_modules/@awesome.me/webawesome/dist/styles/themes/default.css \\\n\
  --bundle --minify --outfile=static/dist/wa-theme.css\n\
\"\"\"\n\n\
[tasks.build-css]\n\
description = \"Build minified Tailwind v4 CSS\"\n\
depends = [\"bundle-wa-theme\"]\n\
run = \"pnpm exec tailwindcss -i styles/app.css -o static/dist/app.css --minify\"\n\n\
[tasks.bundle]\n\
description = \"Bundle Roc islands + Web Awesome primitives via esbuild\"\n\
depends = [\"build-islands\"]\n\
run = \"\"\"\n\
mkdir -p static/dist\n\
pnpm exec esbuild --bundle --format=esm --minify --sourcemap \\\n\
  --sourcefile=entry.js --outfile=static/dist/bundle.js <<'EOF'\n\
import \"./static/gen/HelloIsland.js\";\n\
{dev_import}\
EOF\n\
\"\"\"\n\n\
[tasks.build]\n\
description = \"Build CSS and JS bundles\"\n\
depends = [\"build-css\", \"bundle\"]\n\n\
[tasks.dev]\n\
description = \"Watch Roc islands (auto-rebundling via esbuild) and Tailwind CSS\"\n\
run = \"\"\"\n\
trap 'kill 0' EXIT\n\
roc-forge watch . --config roc-forge.toml --emit=js+dts --sourcemap --out static/gen --exec \"mise run bundle\" &\n\
pnpm exec tailwindcss -i styles/app.css -o static/dist/app.css --watch &\n\
wait\n\
\"\"\"\n"
    )
}

const PNPM_WORKSPACE_YAML: &str = "\
allowBuilds:
  \"@parcel/watcher\": false
  esbuild: true
";

const JS_STUB_ROC: &str = r#"# Pure Roc 0.1.0 stdlib stub for built-in `roc-runtime` `Js` helpers.
# Generated into `target/roc-forge/std/Js.roc` for native `roc check`, `roc test`, and Roc LSP.

Js :: {}.{
    Val : [NumVal(F64), StrVal(Str), BoolVal(Bool), NullVal, ObjVal(Str), Handle(Str)]

    from_str : Str -> Val
    from_str = |s| StrVal(s)

    from_f64 : F64 -> Val
    from_f64 = |n| NumVal(n)

    from_bool : Bool -> Val
    from_bool = |b| BoolVal(b)

    encode_uri : Str -> Str
    encode_uri = |s| s

    to_str : Val -> Str
    to_str = |v| match v {
        StrVal(s) => s
        NumVal(n) => n.to_str()
        BoolVal(b) => if b { "true" } else { "false" }
        ObjVal(raw) => raw
        Handle(h) => h
        NullVal => ""
    }

    to_f64 : Val -> F64
    to_f64 = |v| match v {
        NumVal(n) => n
        StrVal(s) => parse_num(s)
        _ => 0.0
    }

    to_u64 : Val -> U64
    to_u64 = |v| match v {
        NumVal(n) => parse_u64(n.to_str())
        StrVal(s) => parse_u64(s)
        _ => 0.U64
    }

    get_prop : Val, Str -> Try(Val, [Missing])
    get_prop = |v, key| match v {
        ObjVal(raw) => extract_json_val(raw, key)
        _ => Err(Missing)
    }

    event_target_value : Val -> Str
    event_target_value = |v| match v {
        StrVal(s) => s
        NumVal(n) => n.to_str()
        _ => ""
    }

    event_target_checked : Val -> Bool
    event_target_checked = |v| match v {
        BoolVal(b) => b
        _ => False
    }

    event_detail_str : Val, Str -> Try(Str, [Missing])
    event_detail_str = |v, _| match v {
        StrVal(s) => Ok(s)
        _ => Err(Missing)
    }

    event_scroll_top : Val -> U64
    event_scroll_top = |v| to_u64(v)

    event_client_height : Val -> U64
    event_client_height = |_| 442.U64

    event_scroll_height : Val -> U64
    event_scroll_height = |_| 10000000.U64

    event_current_target : Val -> Val
    event_current_target = |v| v

    set_scroll_top : Val, U64 -> {}
    set_scroll_top = |_, _| {}

    set_doc_attr : Str, Str -> {}
    set_doc_attr = |_, _| {}

    toggle_doc_class : Str, Bool -> {}
    toggle_doc_class = |_, _| {}

    hot_reload_css : Str, Str -> {}
    hot_reload_css = |_, _| {}

    reload_page : {} -> {}
    reload_page = |{}| {}

    ascii_zero : U8
    ascii_zero = 48.U8

    ascii_nine : U8
    ascii_nine = 57.U8

    ascii_dot : U8
    ascii_dot = 46.U8

    ascii_digit : U8 -> Try(U64, [NotADigit])
    ascii_digit = |b|
        if b >= ascii_zero and b <= ascii_nine {
            Ok((b - ascii_zero).to_u64())
        } else {
            Err(NotADigit)
        }

    parse_u64 : Str -> U64
    parse_u64 = |raw| {
        final =
            raw.trim().to_utf8()
            |> List.fold(
                Acc(0.U64),
                |state, b| match state {
                    Done(n) => Done(n)
                    Acc(n) => match ascii_digit(b) {
                        Ok(d) => Acc(n * 10 + d)
                        Err(_) => Done(n)
                    }
                },
            )
        match final {
            Acc(n) | Done(n) => n
        }
    }

    parse_num : Str -> F64
    parse_num = |raw| {
        final =
            raw.trim().to_utf8()
            |> List.fold(
                Empty,
                |state, b| match state {
                    Done(v) => Done(v)
                    Empty => match ascii_digit(b) {
                        Ok(d) => Whole(d)
                        Err(_) => Done(0.0)
                    }
                    Whole(w) => match ascii_digit(b) {
                        Ok(d) => Whole(w * 10 + d)
                        Err(_) =>
                            if b == ascii_dot {
                                Frac(w, 0.U64, 1.0)
                            } else {
                                Done(w.to_f64())
                            }
                    }
                    Frac(w, f, sc) => match ascii_digit(b) {
                        Ok(d) => Frac(w, f * 10 + d, sc * 10.0)
                        Err(_) => Done(w.to_f64() + (f.to_f64() / sc))
                    }
                },
            )
        match final {
            Empty => 0.0
            Whole(w) => w.to_f64()
            Frac(w, f, sc) => w.to_f64() + (f.to_f64() / sc)
            Done(v) => v
        }
    }

    extract_json_val : Str, Str -> Try(Val, [Missing])
    extract_json_val = |raw, key| {
        str_needle = "\"${key}\":\""
        str_parts = raw.split_on(str_needle)
        if str_parts.len() >= 2 {
            match str_parts.get(1) {
                Ok(rest) => match rest.split_on("\"").get(0) {
                    Ok(s) => Ok(StrVal(s))
                    Err(_) => Err(Missing)
                }
                Err(_) => Err(Missing)
            }
        } else {
            num_needle = "\"${key}\":"
            num_parts = raw.split_on(num_needle)
            if num_parts.len() >= 2 {
                match num_parts.get(1) {
                    Ok(rest) => {
                        t = rest.trim()
                        if t.starts_with("true") {
                            Ok(BoolVal(True))
                        } else if t.starts_with("false") {
                            Ok(BoolVal(False))
                        } else if t.starts_with("null") {
                            Ok(NullVal)
                        } else {
                            Ok(NumVal(parse_num(t)))
                        }
                    }
                    Err(_) => Err(Missing)
                }
            } else {
                Err(Missing)
            }
        }
    }
}

expect Js.to_str(Js.from_str("AAPL")) == "AAPL"
"#;

const JS_JSON_STUB_ROC: &str = r#"# Pure Roc 0.1.0 stdlib stub for built-in `roc-runtime` `JsJson` helpers.
# Generated into `target/roc-forge/std/JsJson.roc` for native `roc check`, `roc test`, and Roc LSP.

import Js

JsJson :: {}.{
    Doc : Str

    parse : Str -> Try(Doc, [InvalidJson(Str)])
    parse = |raw|
        if raw.trim().starts_with("{") {
            Ok(raw)
        } else {
            Err(InvalidJson("not an object"))
        }

    get_str : Doc, Str -> Try(Str, [Missing])
    get_str = |doc, key| {
        needle = "\"${key}\":\""
        parts = doc.split_on(needle)
        if parts.len() < 2 {
            Err(Missing)
        } else {
            match parts.get(1) {
                Ok(rest) => match rest.split_on("\"").get(0) {
                    Ok(v) => Ok(v)
                    Err(_) => Err(Missing)
                }
                Err(_) => Err(Missing)
            }
        }
    }

    get_f64 : Doc, Str -> Try(F64, [Missing])
    get_f64 = |doc, key| match Js.get_prop(ObjVal(doc), key) {
        Ok(NumVal(n)) => Ok(n)
        _ => Err(Missing)
    }

    get_u64 : Doc, Str -> Try(U64, [Missing])
    get_u64 = |doc, key| match Js.get_prop(ObjVal(doc), key) {
        Ok(NumVal(n)) => Ok(Js.to_u64(NumVal(n)))
        _ => Err(Missing)
    }

    get_bool : Doc, Str -> Try(Bool, [Missing])
    get_bool = |doc, key| match Js.get_prop(ObjVal(doc), key) {
        Ok(BoolVal(b)) => Ok(b)
        _ => Err(Missing)
    }

    get_dict : Doc, Str -> Try(Doc, [Missing])
    get_dict = |doc, key| {
        needle = "\"${key}\":{"
        parts = doc.split_on(needle)
        if parts.len() < 2 {
            Err(Missing)
        } else {
            match parts.get(1) {
                Ok(rest) => Ok("{${rest}")
                Err(_) => Err(Missing)
            }
        }
    }

    get_list : Doc, Str -> Try(List(Js.Val), [Missing])
    get_list = |doc, key| {
        needle = "\"${key}\":["
        parts = doc.split_on(needle)
        if parts.len() < 2 {
            Err(Missing)
        } else {
            match parts.get(1) {
                Ok(rest) => match rest.split_on("]").get(0) {
                    Ok(inner) => {
                        trimmed = inner.trim()
                        if trimmed.is_empty() {
                            Ok([])
                        } else if trimmed.starts_with("{") {
                            items =
                                trimmed.split_on("},{")
                                |> List.map(|chunk| {
                                    clean = chunk.drop_prefix("{").drop_suffix("}")
                                    ObjVal("{${clean}}")
                                })
                            Ok(items)
                        } else {
                            items =
                                trimmed.split_on(",")
                                |> List.map(|chunk| chunk.trim().drop_prefix("\"").drop_suffix("\""))
                                |> List.keep_if(|s| !s.is_empty())
                                |> List.map(|s| StrVal(s))
                            Ok(items)
                        }
                    }
                    Err(_) => Err(Missing)
                }
                Err(_) => Err(Missing)
            }
        }
    }
}

expect {
    res = JsJson.parse("{\"status\":\"granted\",\"cols\":[\"symbol\",\"price\"]}")
    match res {
        Ok(doc) => match (JsJson.get_str(doc, "status"), JsJson.get_list(doc, "cols")) {
            (Ok("granted"), Ok(cols)) => cols.len() == 2
            _ => False
        }
        Err(_) => False
    }
}
"#;

const UI_STUB_ROC: &str = r#"# Pure Roc 0.1.0 VNode / Mount / Prop / Event / Sub / Cmd definitions for `roc-web-component.js`.

import Js

Ui :: {}.{
    AttrEntry : { name : Str, value : Str }
    PropEntry : { name : Str, value : Js.Val }
    StyleEntry : { name : Str, value : Str }

    EventEntry(msg) : {
        name : Str,
        key : Str,
        prevent_default : Bool,
        handler : Js.Val -> msg,
    }

    VNode(msg) :: [
        Text(Str),
        Element({
            tag : Str,
            key : Str,
            attrs : List(AttrEntry),
            props : List(PropEntry),
            styles : List(StyleEntry),
            events : List(EventEntry(msg)),
            children : List(VNode(msg)),
        }),
        Mount({
            id : Str,
            tag : Str,
            attrs : List(AttrEntry),
        }),
    ]

    Sub : [
        Ws({ id : Str, url : Str, binary : Bool }),
        Sse({ id : Str, url : Str }),
        WindowEvent({ id : Str, name : Str }),
        Interval({ id : Str, ms : U64 }),
    ]

    Cmd(msg) : [
        WsSend({ id : Str, payload : Str }),
        DispatchEvent({ name : Str, detail_json : Str, bubbles : Bool }),
        FetchText({ id : Str, url : Str }),
        StorageSet({ key : Str, value : Str }),
        StorageGet({ id : Str, key : Str }),
        ClipboardWrite(Str),
        Debounce({ id : Str, ms : U64, msg : msg }),
        Delay({ id : Str, ms : U64, msg : msg }),
        Effect((msg -> {}) -> {}),
    ]

    get_attr : List(AttrEntry), Str -> Str
    get_attr = |attrs, key|
        attrs
        |> List.keep_if(|entry| entry.name == key)
        |> List.last()
        |> Try.map_ok(|entry| entry.value)
        |> Try.ok_or("")

    attr : Str, Str -> AttrEntry
    attr = |name, value| { name, value }

    prop_bool : Str, Bool -> PropEntry
    prop_bool = |name, b| { name, value: Js.from_bool(b) }

    prop_f64 : Str, F64 -> PropEntry
    prop_f64 = |name, n| { name, value: Js.from_f64(n) }

    prop_str : Str, Str -> PropEntry
    prop_str = |name, s| { name, value: Js.from_str(s) }

    on_click : msg -> EventEntry(msg)
    on_click = |msg| { name: "click", key: "", prevent_default: False, handler: |_| msg }

    on_event : Str, (Js.Val -> msg) -> EventEntry(msg)
    on_event = |name, handler| { name, key: "", prevent_default: False, handler }

    text : Str -> VNode(msg)
    text = |s| Text(s)

    el : Str, List(AttrEntry), List(VNode(msg)) -> VNode(msg)
    el = |tag, attrs, children|
        Element({ tag, key: "", attrs, props: [], styles: [], events: [], children })

    el_ev : Str, List(AttrEntry), List(EventEntry(msg)), List(VNode(msg)) -> VNode(msg)
    el_ev = |tag, attrs, events, children|
        Element({ tag, key: "", attrs, props: [], styles: [], events, children })

    el_wc : Str, List(AttrEntry), List(PropEntry), List(EventEntry(msg)), List(VNode(msg)) -> VNode(msg)
    el_wc = |tag, attrs, props, events, children|
        Element({ tag, key: "", attrs, props, styles: [], events, children })

    mount : Str, Str, List(AttrEntry) -> VNode(msg)
    mount = |id, tag, attrs| Mount({ id, tag, attrs })

    ws_text_sub : Str, Str -> Sub
    ws_text_sub = |id, url| Ws({ id, url, binary: False })

    sse_sub : Str, Str -> Sub
    sse_sub = |id, url| Sse({ id, url })

    win_event_sub : Str, Str -> Sub
    win_event_sub = |id, name| WindowEvent({ id, name })

    interval_sub : Str, U64 -> Sub
    interval_sub = |id, ms| Interval({ id, ms })

    ws_send : Str, Str -> Cmd(msg)
    ws_send = |id, payload| WsSend({ id, payload })

    dispatch_event : Str, Str, Bool -> Cmd(msg)
    dispatch_event = |name, detail_json, bubbles|
        DispatchEvent({ name, detail_json, bubbles })

    fetch_text : Str, Str -> Cmd(msg)
    fetch_text = |id, url| FetchText({ id, url })

    debounce : Str, U64, msg -> Cmd(msg)
    debounce = |id, ms, msg| Debounce({ id, ms, msg })

    delay : Str, U64, msg -> Cmd(msg)
    delay = |id, ms, msg| Delay({ id, ms, msg })

    effect : ((msg -> {}) -> {}) -> Cmd(msg)
    effect = |fn| Effect(fn)
}
"#;

const ATTR_STUB_ROC: &str = r#"# Pure Roc 0.1.0 Elm / Elmish Typed Attribute, Style, Property & Event Module (`import web.Attr`).
# - Native `roc check`, `roc test`, and Roc LSP type-check every attribute and `msg` event handler statically.
# - `roc-forge build` lowers `Attr.*` directly onto `_roc.attr.*` in `@roc-forge/runtime`.

import Js

Attr :: {}.{
    EventSpec(msg) : {
        name : Str,
        key : Str,
        prevent_default : Bool,
        handler : Js.Val -> msg,
    }

    Attribute(msg) : [
        Attr(Str, Str),
        Prop(Str, Js.Val),
        Style(Str, Str),
        Event(EventSpec(msg)),
        None,
    ]

    none : {} -> Attribute(msg)
    none = |{}| None

    attr : Str, Str -> Attribute(msg)
    attr = |attr_name, val| Attr(attr_name, val)

    data : Str, Str -> Attribute(msg)
    data = |attr_name, val| Attr("data-${attr_name}", val)

    style : Str, Str -> Attribute(msg)
    style = |prop_name, val| Style(prop_name, val)

    class : Str -> Attribute(msg)
    class = |val| Attr("class", val)

    id : Str -> Attribute(msg)
    id = |val| Attr("id", val)

    type_ : Str -> Attribute(msg)
    type_ = |val| Attr("type", val)

    value : Str -> Attribute(msg)
    value = |val| Attr("value", val)

    placeholder : Str -> Attribute(msg)
    placeholder = |val| Attr("placeholder", val)

    href : Str -> Attribute(msg)
    href = |val| Attr("href", val)

    role : Str -> Attribute(msg)
    role = |val| Attr("role", val)

    aria_label : Str -> Attribute(msg)
    aria_label = |val| Attr("aria-label", val)

    aria_pressed : Bool -> Attribute(msg)
    aria_pressed = |flag| Attr("aria-pressed", if flag { "true" } else { "false" })

    name : Str -> Attribute(msg)
    name = |val| Attr("name", val)

    title : Str -> Attribute(msg)
    title = |val| Attr("title", val)

    disabled : Bool -> Attribute(msg)
    disabled = |flag| if flag { Attr("disabled", "true") } else { None }

    hidden : Bool -> Attribute(msg)
    hidden = |flag| if flag { Attr("hidden", "true") } else { None }

    selected : Bool -> Attribute(msg)
    selected = |flag| if flag { Attr("selected", "true") } else { None }

    hm_get : Str -> Attribute(msg)
    hm_get = |url| Attr("data-hx-get", url)

    hm_post : Str -> Attribute(msg)
    hm_post = |url| Attr("data-hx-post", url)

    hm_target : Str -> Attribute(msg)
    hm_target = |selector| Attr("data-hx-target", selector)

    hm_swap : Str -> Attribute(msg)
    hm_swap = |mode| Attr("data-hx-swap", mode)

    hm_key : Str -> Attribute(msg)
    hm_key = |k| Attr("data-key", k)

    key : Str -> Attribute(msg)
    key = |k| Attr("data-key", k)

    hm_trigger : Str -> Attribute(msg)
    hm_trigger = |trigger| Attr("data-hx-trigger", trigger)

    hm_include : Str -> Attribute(msg)
    hm_include = |selector| Attr("data-hx-include", selector)

    hm_push_url : Str -> Attribute(msg)
    hm_push_url = |val| Attr("data-hx-push-url", val)

    colspan : U64 -> Attribute(msg)
    colspan = |n| Attr("colspan", n.to_str())

    tabindex : I64 -> Attribute(msg)
    tabindex = |n| Attr("tabindex", n.to_str())

    width : Str -> Attribute(msg)
    width = |val| Attr("width", val)

    height : Str -> Attribute(msg)
    height = |val| Attr("height", val)

    view_box : Str -> Attribute(msg)
    view_box = |val| Attr("viewBox", val)

    prop_str : Str, Str -> Attribute(msg)
    prop_str = |prop_name, val| Prop(prop_name, Js.from_str(val))

    prop_f64 : Str, F64 -> Attribute(msg)
    prop_f64 = |prop_name, val| Prop(prop_name, Js.from_f64(val))

    prop_bool : Str, Bool -> Attribute(msg)
    prop_bool = |prop_name, val| Prop(prop_name, Js.from_bool(val))

    on_click : msg -> Attribute(msg)
    on_click = |msg| Event({ name: "click", key: "", prevent_default: False, handler: |_| msg })

    on_input : (Str -> msg) -> Attribute(msg)
    on_input = |to_msg| Event({ name: "input", key: "", prevent_default: False, handler: |ev| to_msg(Js.event_target_value(ev)) })

    on_change : (Str -> msg) -> Attribute(msg)
    on_change = |to_msg| Event({ name: "change", key: "", prevent_default: False, handler: |ev| to_msg(Js.event_target_value(ev)) })

    on_focus : msg -> Attribute(msg)
    on_focus = |msg| Event({ name: "focus", key: "", prevent_default: False, handler: |_| msg })

    on_blur : msg -> Attribute(msg)
    on_blur = |msg| Event({ name: "blur", key: "", prevent_default: False, handler: |_| msg })

    on_scroll : (Js.Val -> msg) -> Attribute(msg)
    on_scroll = |handler| Event({ name: "scroll", key: "", prevent_default: False, handler })

    on_event : Str, (Js.Val -> msg) -> Attribute(msg)
    on_event = |ev_name, handler| Event({ name: ev_name, key: "", prevent_default: False, handler })
}

expect match Attr.disabled(False) {
    None => True
    _ => False
}

expect match Attr.data("symbol", "AAPL") {
    Attr("data-symbol", "AAPL") => True
    _ => False
}
"#;

const HTML_STUB_ROC: &str = r#"# Pure Roc 0.1.0 Elm / Elmish Typed Html Module (`import web.Html`).
# Single unified `List(Attr.Attribute(msg))` signature per element — zero manual VNode boilerplate.
# - Native `roc check`, `roc test`, and Roc LSP type-check every view tree statically.
# - `roc-forge build` lowers `Html.*` directly onto `_roc.html.*` in `@roc-forge/runtime`.

import Attr
import Js

Html :: {}.{
    AttrEntry : { name : Str, value : Str }
    PropEntry : { name : Str, value : Js.Val }
    StyleEntry : { name : Str, value : Str }

    VNode(msg) :: [
        Text(Str),
        Element({
            tag : Str,
            key : Str,
            attrs : List(AttrEntry),
            props : List(PropEntry),
            styles : List(StyleEntry),
            events : List(Attr.EventSpec(msg)),
            children : List(VNode(msg)),
        }),
        Mount({
            id : Str,
            tag : Str,
            attrs : List(AttrEntry),
        }),
        Fragment(List(VNode(msg))),
    ]

    none : {} -> VNode(msg)
    none = |{}| Text("")

    text : Str -> VNode(msg)
    text = |s| Text(s)

    fragment : List(VNode(msg)) -> VNode(msg)
    fragment = |children| Fragment(children)

    mount : Str, Str, List(AttrEntry) -> VNode(msg)
    mount = |id, tag, attrs| Mount({ id, tag, attrs })

    keyed : Str, Str, List(Attr.Attribute(msg)), List(VNode(msg)) -> VNode(msg)
    keyed = |tag, key, items, children| {
        init_acc = { attrs: [], props: [], styles: [], events: [] }
        parts =
            items
            |> List.fold(
                init_acc,
                |acc, item| match item {
                    Attr(name, value) => { ..acc, attrs: acc.attrs.append({ name, value }) }
                    Prop(name, value) => { ..acc, props: acc.props.append({ name, value }) }
                    Style(name, value) => { ..acc, styles: acc.styles.append({ name, value }) }
                    Event(ev) => { ..acc, events: acc.events.append(ev) }
                    None => acc
                },
            )
        Element({
            tag,
            key,
            attrs: parts.attrs,
            props: parts.props,
            styles: parts.styles,
            events: parts.events,
            children,
        })
    }

    node : Str, List(Attr.Attribute(msg)), List(VNode(msg)) -> VNode(msg)
    node = |tag, attrs, children| keyed(tag, "", attrs, children)

    div : List(Attr.Attribute(msg)), List(VNode(msg)) -> VNode(msg)
    div = |attrs, c| node("div", attrs, c)

    span : List(Attr.Attribute(msg)), List(VNode(msg)) -> VNode(msg)
    span = |attrs, c| node("span", attrs, c)

    p : List(Attr.Attribute(msg)), List(VNode(msg)) -> VNode(msg)
    p = |attrs, c| node("p", attrs, c)

    section : List(Attr.Attribute(msg)), List(VNode(msg)) -> VNode(msg)
    section = |attrs, c| node("section", attrs, c)

    header : List(Attr.Attribute(msg)), List(VNode(msg)) -> VNode(msg)
    header = |attrs, c| node("header", attrs, c)

    footer : List(Attr.Attribute(msg)), List(VNode(msg)) -> VNode(msg)
    footer = |attrs, c| node("footer", attrs, c)

    main_ : List(Attr.Attribute(msg)), List(VNode(msg)) -> VNode(msg)
    main_ = |attrs, c| node("main", attrs, c)

    nav : List(Attr.Attribute(msg)), List(VNode(msg)) -> VNode(msg)
    nav = |attrs, c| node("nav", attrs, c)

    article : List(Attr.Attribute(msg)), List(VNode(msg)) -> VNode(msg)
    article = |attrs, c| node("article", attrs, c)

    aside : List(Attr.Attribute(msg)), List(VNode(msg)) -> VNode(msg)
    aside = |attrs, c| node("aside", attrs, c)

    h1 : List(Attr.Attribute(msg)), List(VNode(msg)) -> VNode(msg)
    h1 = |attrs, c| node("h1", attrs, c)

    h2 : List(Attr.Attribute(msg)), List(VNode(msg)) -> VNode(msg)
    h2 = |attrs, c| node("h2", attrs, c)

    h3 : List(Attr.Attribute(msg)), List(VNode(msg)) -> VNode(msg)
    h3 = |attrs, c| node("h3", attrs, c)

    h4 : List(Attr.Attribute(msg)), List(VNode(msg)) -> VNode(msg)
    h4 = |attrs, c| node("h4", attrs, c)

    strong : List(Attr.Attribute(msg)), List(VNode(msg)) -> VNode(msg)
    strong = |attrs, c| node("strong", attrs, c)

    small : List(Attr.Attribute(msg)), List(VNode(msg)) -> VNode(msg)
    small = |attrs, c| node("small", attrs, c)

    code : List(Attr.Attribute(msg)), List(VNode(msg)) -> VNode(msg)
    code = |attrs, c| node("code", attrs, c)

    pre : List(Attr.Attribute(msg)), List(VNode(msg)) -> VNode(msg)
    pre = |attrs, c| node("pre", attrs, c)

    a : List(Attr.Attribute(msg)), List(VNode(msg)) -> VNode(msg)
    a = |attrs, c| node("a", attrs, c)

    button : List(Attr.Attribute(msg)), List(VNode(msg)) -> VNode(msg)
    button = |attrs, c| node("button", attrs, c)

    input : List(Attr.Attribute(msg)), List(VNode(msg)) -> VNode(msg)
    input = |attrs, c| node("input", attrs, c)

    label : List(Attr.Attribute(msg)), List(VNode(msg)) -> VNode(msg)
    label = |attrs, c| node("label", attrs, c)

    select : List(Attr.Attribute(msg)), List(VNode(msg)) -> VNode(msg)
    select = |attrs, c| node("select", attrs, c)

    option : List(Attr.Attribute(msg)), List(VNode(msg)) -> VNode(msg)
    option = |attrs, c| node("option", attrs, c)

    form : List(Attr.Attribute(msg)), List(VNode(msg)) -> VNode(msg)
    form = |attrs, c| node("form", attrs, c)

    ul : List(Attr.Attribute(msg)), List(VNode(msg)) -> VNode(msg)
    ul = |attrs, c| node("ul", attrs, c)

    ol : List(Attr.Attribute(msg)), List(VNode(msg)) -> VNode(msg)
    ol = |attrs, c| node("ol", attrs, c)

    li : List(Attr.Attribute(msg)), List(VNode(msg)) -> VNode(msg)
    li = |attrs, c| node("li", attrs, c)

    table : List(Attr.Attribute(msg)), List(VNode(msg)) -> VNode(msg)
    table = |attrs, c| node("table", attrs, c)

    thead : List(Attr.Attribute(msg)), List(VNode(msg)) -> VNode(msg)
    thead = |attrs, c| node("thead", attrs, c)

    tbody : List(Attr.Attribute(msg)), List(VNode(msg)) -> VNode(msg)
    tbody = |attrs, c| node("tbody", attrs, c)

    tr : List(Attr.Attribute(msg)), List(VNode(msg)) -> VNode(msg)
    tr = |attrs, c| node("tr", attrs, c)

    th : List(Attr.Attribute(msg)), List(VNode(msg)) -> VNode(msg)
    th = |attrs, c| node("th", attrs, c)

    td : List(Attr.Attribute(msg)), List(VNode(msg)) -> VNode(msg)
    td = |attrs, c| node("td", attrs, c)

    svg : List(Attr.Attribute(msg)), List(VNode(msg)) -> VNode(msg)
    svg = |attrs, c| node("svg", attrs, c)

    line : List(Attr.Attribute(msg)), List(VNode(msg)) -> VNode(msg)
    line = |attrs, c| node("line", attrs, c)

    rect : List(Attr.Attribute(msg)), List(VNode(msg)) -> VNode(msg)
    rect = |attrs, c| node("rect", attrs, c)

    circle : List(Attr.Attribute(msg)), List(VNode(msg)) -> VNode(msg)
    circle = |attrs, c| node("circle", attrs, c)

    path : List(Attr.Attribute(msg)), List(VNode(msg)) -> VNode(msg)
    path = |attrs, c| node("path", attrs, c)

    g : List(Attr.Attribute(msg)), List(VNode(msg)) -> VNode(msg)
    g = |attrs, c| node("g", attrs, c)

    svg_text : List(Attr.Attribute(msg)), List(VNode(msg)) -> VNode(msg)
    svg_text = |attrs, c| node("text", attrs, c)

    escape_html : Str -> Str
    escape_html = |raw|
        raw
            |> Str.replace_each("&", "&amp;")
            |> Str.replace_each("<", "&lt;")
            |> Str.replace_each(">", "&gt;")
            |> Str.replace_each("\"", "&quot;")

    is_void_tag : Str -> Bool
    is_void_tag = |tag| match tag {
        "area" | "base" | "br" | "col" | "embed" | "hr" | "img" | "input" | "link" | "meta" | "param" | "source" | "track" | "wbr" => True
        _ => False
    }

    is_bool_attr : Str -> Bool
    is_bool_attr = |name| match name {
        "disabled" | "hidden" | "checked" | "selected" | "readonly" | "required" | "multiple" | "open" | "autofocus" | "novalidate" => True
        _ => False
    }

    to_html : VNode(msg) -> Str
    to_html = |vnode| match vnode {
        Text(s) => escape_html(s)
        Fragment(nodes) =>
            nodes
                |> List.map(|child| to_html(child))
                |> Str.join_with("")
        Mount(m) => {
            attrs_str =
                m.attrs
                    |> List.map(|entry| " ${entry.name}=\"${escape_html(entry.value)}\"")
                    |> Str.join_with("")
            "<${m.tag} id=\"${escape_html(m.id)}\"${attrs_str}></${m.tag}>"
        }
        Element(e) => {
            attrs_str =
                e.attrs
                    |> List.map(|entry|
                        if is_bool_attr(entry.name) {
                            if entry.value == "true" or entry.value == entry.name or entry.value.is_empty() {
                                " ${entry.name}"
                            } else {
                                ""
                            }
                        } else {
                            " ${entry.name}=\"${escape_html(entry.value)}\""
                        }
                    )
                    |> Str.join_with("")
            key_str =
                if e.key.is_empty() {
                    ""
                } else {
                    " data-key=\"${escape_html(e.key)}\""
                }
            style_str =
                if e.styles.is_empty() {
                    ""
                } else {
                    joined =
                        e.styles
                            |> List.map(|st| "${escape_html(st.name)}:${escape_html(st.value)};")
                            |> Str.join_with("")
                    " style=\"${joined}\""
                }
            open_tag = "<${e.tag}${key_str}${attrs_str}${style_str}>"
            if is_void_tag(e.tag) {
                open_tag
            } else {
                inner =
                    e.children
                        |> List.map(|child| to_html(child))
                        |> Str.join_with("")
                "${open_tag}${inner}</${e.tag}>"
            }
        }
    }
}

expect {
    tree = Html.div(
        [Attr.class("card"), Attr.style("height", "40px"), Attr.on_click(Clicked)],
        [Html.span([Attr.data("id", "1")], [Html.text("ok")])],
    )
    match tree {
        Element(e) =>
            e.tag == "div"
                and e.attrs.len() == 1
                and e.styles.len() == 1
                and e.events.len() == 1
                and e.children.len() == 1
        _ => False
    }
}
"#;

const DEV_RELOAD_ROC: &str = r#"# Pure Roc 0.1.0 Dev-Only Live CSS HMR & JS Auto-Reload Island: `<dev-reload>` (0 JS)
# Mount ONLY in dev mode; listens to SSE `/sse/dev-reload`:
# - `{"kind":"css","path":"/static/dist/app.css","v":"..."}` -> zero-FOUC CSS swap (no page reload)
# - `{"kind":"js","path":"/static/dist/bundle.js","v":"..."}` -> clean page reload

import Js
import JsJson
import Ui

DevReload :: {}.{
    Model : {
        css_swaps : U64,
        last_file : Str,
    }

    Msg : [
        AttrChanged(Str, Str),
        SseMessage(Str, Str),
        SseError(Str),
    ]

    init : List(Ui.AttrEntry) -> (Model, List(Ui.Cmd(Msg)))
    init = |_| ({ css_swaps: 0, last_file: "" }, [])

    update : Model, Msg -> (Model, List(Ui.Cmd(Msg)))
    update = |model, msg| match msg {
        SseMessage("dev", payload) => match JsJson.parse(payload) {
            Ok(doc) => match JsJson.get_str(doc, "kind") {
                Ok("css") => {
                    path = match JsJson.get_str(doc, "path") {
                        Ok(p) => p
                        Err(_) => ""
                    }
                    ver = match JsJson.get_str(doc, "v") {
                        Ok(v) => v
                        Err(_) => (model.css_swaps + 1).to_str()
                    }
                    (
                        { css_swaps: model.css_swaps + 1, last_file: path },
                        [Ui.effect(|_| Js.hot_reload_css(path, ver))],
                    )
                }
                Ok("js") => (model, [Ui.effect(|_| Js.reload_page({}))])
                _ => (model, [])
            }
            Err(_) => (model, [])
        }
        _ => (model, [])
    }

    subscriptions : Model -> List(Ui.Sub)
    subscriptions = |_| [Ui.sse_sub("dev", "/sse/dev-reload")]

    view : Model -> Ui.VNode(Msg)
    view = |model| {
        label =
            if model.css_swaps == 0 {
                "CSS HMR Ready"
            } else {
                "CSS HMR · ${model.css_swaps.to_str()} swap(s)"
            }
        Ui.el(
            "div",
            [
                Ui.attr("id", "dev-hmr-badge"),
                Ui.attr("data-css-swaps", model.css_swaps.to_str()),
                Ui.attr("class", "fixed bottom-3 right-3 z-50 px-3 py-1.5 rounded-full text-xs font-semibold shadow-md border bg-base-100 opacity-90 pointer-events-none tabular-nums"),
            ],
            [Ui.text(label)],
        )
    }
}

expect {
    (m0, _) = DevReload.init([])
    (m1, css_cmds) = DevReload.update(m0, SseMessage("dev", "{\"kind\":\"css\",\"path\":\"/static/dist/app.css\",\"v\":\"123\"}"))
    (m2, js_cmds) = DevReload.update(m1, SseMessage("dev", "{\"kind\":\"js\",\"path\":\"/static/dist/bundle.js\",\"v\":\"124\"}"))
    m1.css_swaps == 1 and css_cmds.len() == 1 and m2.css_swaps == 1 and js_cmds.len() == 1
}
"#;

fn roc_cli_cargo_toml(crate_name: &str, bin_name: &str) -> String {
    format!(
        "[workspace]\n\n[package]\nname = \"{crate_name}\"\nversion = \"0.1.0\"\nedition = \"2024\"\n\n[[bin]]\nname = \"{bin_name}\"\npath = \"src/gen/main.rs\"\n"
    )
}

fn roc_cli_std_cargo_toml(crate_name: &str, bin_name: &str, cli_std_path: &str) -> String {
    format!(
        "[workspace]\n\n[package]\nname = \"{crate_name}\"\nversion = \"0.1.0\"\nedition = \"2024\"\n\n[dependencies]\nroc-cli-std = {{ path = \"{cli_std_path}\" }}\n\n[[bin]]\nname = \"{bin_name}\"\npath = \"src/gen/main.rs\"\n"
    )
}

const ROC_CLI_STD_TOML: &str = "\
[emit]
format = \"rs\"
out_dir = \"src/gen\"

[rust.extern.Args]
path = \"roc_cli_std::args\"

[rust.extern.Aws]
path = \"roc_cli_std::aws\"

[rust.extern.Cedar]
path = \"roc_cli_std::cedar\"

[rust.extern.Env]
path = \"roc_cli_std::env\"

[rust.extern.Fs]
path = \"roc_cli_std::fs\"

[rust.extern.Http]
path = \"roc_cli_std::http\"

[rust.extern.JsonDoc]
path = \"roc_cli_std::json_doc\"

[rust.extern.K8s]
path = \"roc_cli_std::k8s\"

[rust.extern.Par]
path = \"roc_cli_std::par\"

[rust.extern.Path]
path = \"roc_cli_std::path\"

[rust.extern.Proc]
path = \"roc_cli_std::proc\"

[rust.extern.Supervisor]
path = \"roc_cli_std::supervisor\"

[rust.extern.Term]
path = \"roc_cli_std::term\"
";

fn roc_cli_std_main_roc(bin_name: &str) -> String {
    format!(
        r#"app [main!] {{ cli: platform "roc-cli-std" }}

import CliHelper
import cli.Args
import cli.Term

format_summary : List(Str) -> Str
format_summary = |words| "unique=${{CliHelper.count_unique(words).to_str()}} first=${{CliHelper.first_or(words, "none")}}"

expect format_summary(["alpha", "beta", "alpha"]) == "unique=2 first=alpha"

main! : List(Str) => Try({{}}, [Exit(I32)])
main! = |argv| {{
    parsed = Args.parse(argv)
    if Args.has_any_flag(parsed, ["-h", "--help"]) {{
        Term.println!("Usage: {bin_name} [words...]")
        return Ok({{}})
    }}
    Term.step!(format_summary(parsed.positionals))
    Ok({{}})
}}
"#
    )
}

const ROC_CLI_HELPER_ROC: &str = r#"# Pure Roc 0.1.0 helper module transpiled directly to `#![forbid(unsafe_code)]` Rust.

CliHelper :: [].{
    first_or : List(a), a -> a
    first_or = |xs, fallback| match xs.get(0) {
        Ok(v) => v
        Err(_) => fallback
    }

    count_unique : List(Str) -> U64
    count_unique = |words| Set.from_list(words).len()

    word_histogram : List(Str) -> Dict(Str, U64)
    word_histogram = |words| {
        var $counts = Dict.empty({})
        for w in words {
            prev = match Dict.get($counts, w) {
                Ok(n) => n
                Err(_) => 0.U64
            }
            $counts = Dict.insert($counts, w, prev + 1)
        }
        $counts
    }
}

expect CliHelper.first_or(["alpha", "beta"], "none") == "alpha"
expect CliHelper.count_unique(["a", "b", "a", "c"]) == 3.U64
expect Dict.get(CliHelper.word_histogram(["x", "y", "x"]), "x") == Ok(2.U64)
"#;

fn roc_cli_main_roc(bin_name: &str) -> String {
    format!(
        r#"app [main!] {{ pf: platform "std" }}

import CliHelper

dispatch : List(Str) -> Try(Str, I32)
dispatch = |argv| match argv {{
    [] => Ok("Usage: {bin_name} <count|first> [words...]")
    ["-h" | "--help"] => Ok("Usage: {bin_name} <count|first> [words...]")
    ["count", .. as words] => Ok("unique=${{CliHelper.count_unique(words).to_str()}}")
    ["first", .. as words] => Ok(CliHelper.first_or(words, "none"))
    _ => Err(2)
}}

expect dispatch(["count", "a", "b", "a"]) == Ok("unique=2")
expect dispatch(["first", "hello", "world"]) == Ok("hello")

main! : List(Str) => Try({{}}, [Exit(I32)])
main! = |argv| match dispatch(argv) {{
    Ok(_) => Ok({{}})
    Err(code) => Err(Exit(code))
}}
"#
    )
}

fn roc_cli_readme(bin_name: &str) -> String {
    format!(
        "# {bin_name}\n\n`#![forbid(unsafe_code)]` Roc 0.1.0 CLI application transpiled to native Rust via `roc-forge --emit=rs`.\n\n```bash\nroc-forge check roc\nroc-forge test roc\nroc-forge run roc/main.roc -- count a b a\nroc-forge build roc/main.roc --emit=rs --bin --release --out ./target/{bin_name}\n```\n"
    )
}

