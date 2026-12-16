//! Opt-in Nix Package Manager / Flakes [`ScriptExtension`] exposing `Nix.*` (12 functions)
//! under `#![forbid(unsafe_code)]`.
//!
//! Strictly opt-in (NOT loaded by default). Enable per invocation with `--ext=nix` or
//! persistently via `roc-forge ext enable nix`.

use std::collections::BTreeMap;
use std::sync::Arc;

use roc_forge_script::{
    ExtensionFnMeta, ExtensionMeta, HostRegistry, ScriptError, ScriptExtension, ScriptValue,
};

use crate::nix_pkg::{self, NixGcRoot, NixRunOutput, NixStorePath};

/// Opt-in Nix package manager & flakes extension (`Nix.*`, 12 functions).
#[derive(Debug, Default, Clone, Copy)]
pub struct NixExtension;

impl ScriptExtension for NixExtension {
    fn meta(&self) -> ExtensionMeta {
        let fn_defs: &[(&str, &str)] = &[
            ("version", "Return installed `nix --version` string"),
            ("parse_store_path", "Parse and validate a /nix/store/<hash>-<name> store path"),
            ("flake_metadata", "Inspect flake metadata via `nix flake metadata --json`"),
            ("flake_show", "List flake outputs via `nix flake show --json`"),
            ("eval", "Evaluate a Nix installable via `nix eval --json`"),
            ("eval_expr", "Evaluate an inline Nix expression via `nix eval --json --impure --expr`"),
            ("build", "Build a Nix installable via `nix build --no-link --json`"),
            ("derivation_show", "Inspect a derivation via `nix derivation show`"),
            ("path_info", "Inspect Nix store path metadata via `nix path-info --json`"),
            ("search", "Search packages in a flake via `nix search --json`"),
            ("store_gc_roots", "List Nix GC roots via `nix-store --gc --print-roots`"),
            ("run", "Run a Nix installable via `nix run <installable> -- <args...>`"),
        ];
        ExtensionMeta {
            name: "nix".to_owned(),
            version: env!("CARGO_PKG_VERSION").to_owned(),
            description: "Opt-in Nix package manager, Flakes, and Store scripting (nix eval/build/flake/store)"
                .to_owned(),
            modules: vec!["Nix".to_owned()],
            functions: fn_defs
                .iter()
                .map(|(f, doc)| ExtensionFnMeta {
                    module: "Nix".to_owned(),
                    function: (*f).to_owned(),
                    doc: (*doc).to_owned(),
                })
                .collect(),
        }
    }

    fn register(&self, reg: &mut HostRegistry) -> Result<(), ScriptError> {
        reg.register("Nix", "version", |_ctx, _args| {
            Ok(res_to_sv(nix_pkg::version(()).map(ScriptValue::str)))
        });
        reg.register("Nix", "parse_store_path", |_ctx, args| {
            let raw = arg_str(args, 0);
            Ok(res_to_sv(
                nix_pkg::parse_store_path(raw).map(store_path_to_sv),
            ))
        });
        reg.register("Nix", "flake_metadata", |_ctx, args| {
            let flake_ref = arg_str(args, 0);
            Ok(res_to_sv(
                nix_pkg::flake_metadata(flake_ref).map(|v| ScriptValue::from_json(&v)),
            ))
        });
        reg.register("Nix", "flake_show", |_ctx, args| {
            let flake_ref = arg_str(args, 0);
            Ok(res_to_sv(
                nix_pkg::flake_show(flake_ref).map(|v| ScriptValue::from_json(&v)),
            ))
        });
        reg.register("Nix", "eval", |_ctx, args| {
            let installable = arg_str(args, 0);
            Ok(res_to_sv(
                nix_pkg::eval_installable(installable).map(|v| ScriptValue::from_json(&v)),
            ))
        });
        reg.register("Nix", "eval_expr", |_ctx, args| {
            let expr = arg_str(args, 0);
            Ok(res_to_sv(
                nix_pkg::eval_expr(expr).map(|v| ScriptValue::from_json(&v)),
            ))
        });
        reg.register("Nix", "build", |_ctx, args| {
            let installable = arg_str(args, 0);
            Ok(res_to_sv(
                nix_pkg::build(installable).map(|v| ScriptValue::from_json(&v)),
            ))
        });
        reg.register("Nix", "derivation_show", |_ctx, args| {
            let installable = arg_str(args, 0);
            Ok(res_to_sv(
                nix_pkg::derivation_show(installable).map(|v| ScriptValue::from_json(&v)),
            ))
        });
        reg.register("Nix", "path_info", |_ctx, args| {
            let path = arg_str(args, 0);
            Ok(res_to_sv(
                nix_pkg::path_info(path).map(|v| ScriptValue::from_json(&v)),
            ))
        });
        reg.register("Nix", "search", |_ctx, args| {
            let flake_ref = arg_str(args, 0);
            let query = arg_str(args, 1);
            Ok(res_to_sv(
                nix_pkg::search(flake_ref, query).map(|v| ScriptValue::from_json(&v)),
            ))
        });
        reg.register("Nix", "store_gc_roots", |_ctx, _args| {
            Ok(res_to_sv(nix_pkg::store_gc_roots(()).map(|roots| {
                ScriptValue::list(roots.into_iter().map(gc_root_to_sv).collect())
            })))
        });
        reg.register("Nix", "run", |_ctx, args| {
            let installable = arg_str(args, 0);
            let argv = match args.get(1) {
                Some(ScriptValue::List(items)) => items.iter().map(sv_str).collect(),
                Some(other) => vec![sv_str(other)],
                None => Vec::new(),
            };
            Ok(res_to_sv(
                nix_pkg::run_installable(installable, argv).map(run_output_to_sv),
            ))
        });
        Ok(())
    }
}

fn record<const N: usize>(fields: [(&str, ScriptValue); N]) -> ScriptValue {
    let mut map: BTreeMap<Arc<str>, ScriptValue> = BTreeMap::new();
    for (k, v) in fields {
        map.insert(Arc::from(k), v);
    }
    ScriptValue::record(map)
}

fn res_to_sv(res: Result<ScriptValue, String>) -> ScriptValue {
    match res {
        Ok(v) => ScriptValue::ok(v),
        Err(e) => ScriptValue::err(ScriptValue::str(e)),
    }
}

fn sv_str(val: &ScriptValue) -> String {
    match val {
        ScriptValue::Str(s) => s.to_string(),
        other => other.to_string(),
    }
}

fn arg_str(args: &[ScriptValue], idx: usize) -> String {
    args.get(idx).map_or_else(String::new, sv_str)
}

fn store_path_to_sv(p: NixStorePath) -> ScriptValue {
    record([
        ("store_dir", ScriptValue::str(p.store_dir)),
        ("hash", ScriptValue::str(p.hash)),
        ("name", ScriptValue::str(p.name)),
        ("full_path", ScriptValue::str(p.full_path)),
    ])
}

fn gc_root_to_sv(r: NixGcRoot) -> ScriptValue {
    record([
        ("link", ScriptValue::str(r.link)),
        ("target", ScriptValue::str(r.target)),
    ])
}

fn run_output_to_sv(o: NixRunOutput) -> ScriptValue {
    record([
        ("stdout", ScriptValue::str(o.stdout)),
        ("stderr", ScriptValue::str(o.stderr)),
        ("exit_code", ScriptValue::I64(o.exit_code)),
        ("success", ScriptValue::Bool(o.success)),
    ])
}

#[cfg(test)]
mod tests {
    use super::*;
    use roc_forge_script::ScriptContext;

    #[test]
    fn nix_extension_registers_and_parses_store_paths() {
        let ext = NixExtension;
        assert_eq!(ext.meta().name, "nix");
        assert_eq!(ext.meta().functions.len(), 12);

        let mut host = HostRegistry::empty();
        host.install_extension(&ext).expect("install nix ext");
        let ctx = ScriptContext::default();

        let res = host
            .invoke(
                &ctx,
                "Nix",
                "parse_store_path",
                &[ScriptValue::str(
                    "/nix/store/0123456789abcdfghijklmnpqrsvwxyz-hello-2.12.1",
                )],
            )
            .expect("parse_store_path");
        let ScriptValue::Tag { name, payload } = res else {
            panic!("expected Ok");
        };
        assert_eq!(name.as_ref(), "Ok");
        let rec = payload[0].as_record().expect("record");
        assert_eq!(rec.get("name").and_then(ScriptValue::as_str), Some("hello-2.12.1"));
    }
}
