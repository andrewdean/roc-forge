//! Opt-in OCI / Container & ELF USDT Supply-Chain [`ScriptExtension`] exposing `Oci.*`
//! under `#![forbid(unsafe_code)]`.
//!
//! Includes a pure-Rust ELF64 `.note.stapsdt` (`NT_STAPSDT`) parser so Roc deployment scripts can
//! verify compiled USDT probe providers directly on Linux binaries from macOS or Linux without
//! shelling out to `readelf`.

use std::collections::{BTreeMap, BTreeSet};
use std::process::Command;
use std::sync::Arc;

use roc_forge_script::{
    ExtensionFnMeta, ExtensionMeta, HostRegistry, ScriptError, ScriptExtension, ScriptValue,
};

const ELF_MAGIC: &[u8; 4] = b"\x7fELF";
const ELFCLASS64: u8 = 2;
const ELFDATA2LSB: u8 = 1;
const SHT_NOTE: u32 = 7;
const NT_STAPSDT: u32 = 3;

/// Parsed OCI image reference (`registry/repo:tag@sha256:...`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedOciRef {
    pub raw: String,
    pub registry: String,
    pub repository: String,
    pub tag: String,
    pub digest: String,
    pub is_pinned_digest: bool,
    pub is_mutable_tag: bool,
}

/// Discovered ELF `.note.stapsdt` USDT probe marker `(provider, probe)`.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct ElfUsdtMarker {
    pub provider: String,
    pub probe: String,
}

/// Result of verifying USDT markers inside a Linux ELF binary.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UsdtAuditReport {
    pub path: String,
    pub passed: bool,
    pub marker_count: usize,
    pub providers: Vec<String>,
    pub missing_providers: Vec<String>,
}

/// Parses an OCI image reference into validated components.
pub fn parse_oci_ref(raw: &str) -> Result<ParsedOciRef, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.chars().any(char::is_whitespace) {
        return Err(format!("invalid OCI image reference: `{raw}`"));
    }
    let (without_digest, digest) = match trimmed.split_once('@') {
        Some((lhs, d)) => {
            if !d.starts_with("sha256:") || d.len() != 71 {
                return Err(format!("invalid OCI digest `{d}` (expected sha256:<64 hex>)"));
            }
            (lhs, d.to_owned())
        }
        None => (trimmed, String::new()),
    };

    let last_slash = without_digest.rfind('/');
    let (name_part, tag) = match without_digest.rfind(':') {
        Some(colon) if last_slash.is_none_or(|s| colon > s) => (
            &without_digest[..colon],
            without_digest[colon + 1..].to_owned(),
        ),
        _ => (without_digest, String::new()),
    };

    let (registry, repository) = match name_part.split_once('/') {
        Some((first, rest))
            if first.contains('.') || first.contains(':') || first == "localhost" =>
        {
            (first.to_owned(), rest.to_owned())
        }
        _ => ("docker.io".to_owned(), name_part.to_owned()),
    };

    let is_pinned_digest = !digest.is_empty();
    let is_mutable_tag = !is_pinned_digest
        && (tag.is_empty() || tag == "latest" || tag == "dev" || tag == "main");

    Ok(ParsedOciRef {
        raw: trimmed.to_owned(),
        registry,
        repository,
        tag,
        digest,
        is_pinned_digest,
        is_mutable_tag,
    })
}

/// Scans a little-endian 64-bit Linux ELF binary for SystemTap/Oxide `NT_STAPSDT` USDT notes.
///
/// Works cleanly in `#![forbid(unsafe_code)]` Rust on both macOS and Linux.
pub fn scan_elf_usdt_notes(bytes: &[u8]) -> Result<Vec<ElfUsdtMarker>, String> {
    if bytes.len() < 64 || &bytes[0..4] != ELF_MAGIC {
        return Err("not an ELF binary (missing 0x7fELF magic)".to_owned());
    }
    if bytes[4] != ELFCLASS64 || bytes[5] != ELFDATA2LSB {
        return Err("only 64-bit little-endian ELF binaries are supported".to_owned());
    }
    let shoff = usize::try_from(read_u64_le(bytes, 40)?).map_err(|_| "e_shoff overflow")?;
    let shentsize = usize::from(read_u16_le(bytes, 58)?);
    let shnum = usize::from(read_u16_le(bytes, 60)?);

    let mut markers = BTreeSet::new();
    for idx in 0..shnum {
        let off = shoff
            .checked_add(idx.saturating_mul(shentsize))
            .ok_or("section header offset overflow")?;
        if off + 40 > bytes.len() {
            break;
        }
        let sh_type = read_u32_le(bytes, off + 4)?;
        if sh_type != SHT_NOTE {
            continue;
        }
        let sec_off = usize::try_from(read_u64_le(bytes, off + 24)?).map_err(|_| "sh_offset")?;
        let sec_sz = usize::try_from(read_u64_le(bytes, off + 32)?).map_err(|_| "sh_size")?;
        let Some(section) = bytes.get(sec_off..sec_off.saturating_add(sec_sz)) else {
            continue;
        };
        parse_note_section(section, &mut markers);
    }

    Ok(markers.into_iter().collect())
}

fn parse_note_section(sec: &[u8], out: &mut BTreeSet<ElfUsdtMarker>) {
    let mut pos = 0usize;
    while pos + 12 <= sec.len() {
        let Ok(namesz) = read_u32_le(sec, pos).map(|v| v as usize) else {
            break;
        };
        let Ok(descsz) = read_u32_le(sec, pos + 4).map(|v| v as usize) else {
            break;
        };
        let Ok(note_type) = read_u32_le(sec, pos + 8) else {
            break;
        };
        pos += 12;
        let name_aligned = align4(namesz);
        let desc_aligned = align4(descsz);
        if pos + name_aligned + desc_aligned > sec.len() {
            break;
        }
        let name_bytes = &sec[pos..pos + namesz];
        let desc_bytes = &sec[pos + name_aligned..pos + name_aligned + descsz];
        pos += name_aligned + desc_aligned;

        let name = std::str::from_utf8(name_bytes)
            .unwrap_or("")
            .trim_end_matches('\0');
        // NT_STAPSDT (3) on 64-bit ELF: 3 x u64 addresses (loc, base, semaphore) followed by
        // NUL-terminated provider, probe, and arg-spec strings.
        if note_type == NT_STAPSDT && name == "stapsdt" && desc_bytes.len() > 24 {
            let mut parts = desc_bytes[24..].split(|&b| b == 0);
            let provider = parts
                .next()
                .and_then(|s| std::str::from_utf8(s).ok())
                .unwrap_or("")
                .to_owned();
            let probe = parts
                .next()
                .and_then(|s| std::str::from_utf8(s).ok())
                .unwrap_or("")
                .to_owned();
            if !provider.is_empty() && !probe.is_empty() {
                out.insert(ElfUsdtMarker { provider, probe });
            }
        }
    }
}

/// Reads an ELF binary from disk and asserts all `required_providers` are present in `.note.stapsdt`.
pub fn verify_elf_usdt(path: &str, required_providers: &[String]) -> Result<UsdtAuditReport, String> {
    let bytes = std::fs::read(path).map_err(|e| format!("failed to read ELF `{path}`: {e}"))?;
    let markers = scan_elf_usdt_notes(&bytes)?;
    let providers_set: BTreeSet<String> = markers.iter().map(|m| m.provider.clone()).collect();
    let missing: Vec<String> = required_providers
        .iter()
        .filter(|req| !providers_set.contains(*req))
        .cloned()
        .collect();
    let passed = !markers.is_empty() && missing.is_empty();
    Ok(UsdtAuditReport {
        path: path.to_owned(),
        passed,
        marker_count: markers.len(),
        providers: providers_set.into_iter().collect(),
        missing_providers: missing,
    })
}

fn align4(n: usize) -> usize {
    (n + 3) & !3
}

fn read_u16_le(bytes: &[u8], off: usize) -> Result<u16, String> {
    let slice = bytes
        .get(off..off + 2)
        .ok_or_else(|| format!("EOF reading u16 at {off}"))?;
    Ok(u16::from_le_bytes([slice[0], slice[1]]))
}

fn read_u32_le(bytes: &[u8], off: usize) -> Result<u32, String> {
    let slice = bytes
        .get(off..off + 4)
        .ok_or_else(|| format!("EOF reading u32 at {off}"))?;
    Ok(u32::from_le_bytes([slice[0], slice[1], slice[2], slice[3]]))
}

fn read_u64_le(bytes: &[u8], off: usize) -> Result<u64, String> {
    let slice = bytes
        .get(off..off + 8)
        .ok_or_else(|| format!("EOF reading u64 at {off}"))?;
    Ok(u64::from_le_bytes([
        slice[0], slice[1], slice[2], slice[3], slice[4], slice[5], slice[6], slice[7],
    ]))
}

fn run_cli(bin: &str, args: &[String]) -> Result<String, String> {
    let out = Command::new(bin)
        .args(args)
        .output()
        .map_err(|e| format!("failed to invoke `{bin}`: {e}"))?;
    if out.status.success() {
        Ok(String::from_utf8_lossy(&out.stdout).trim().to_owned())
    } else {
        let stderr = String::from_utf8_lossy(&out.stderr).trim().to_owned();
        Err(format!(
            "`{bin} {}` exited with {}: {stderr}",
            args.join(" "),
            out.status
        ))
    }
}

/// Opt-in OCI Container & ELF USDT Supply-Chain extension (`Oci.*`, 9 functions).
#[derive(Debug, Default, Clone, Copy)]
pub struct OciExtension;

impl ScriptExtension for OciExtension {
    fn meta(&self) -> ExtensionMeta {
        let fn_defs: &[(&str, &str)] = &[
            ("parse_ref", "Parse and validate an OCI image reference (registry/repo:tag@sha256:...)"),
            ("verify_elf_usdt", "Parse Linux ELF64 .note.stapsdt markers in pure Rust and assert required USDT providers"),
            ("build", "Build an OCI image via docker buildx (context_dir, dockerfile, tag, platform)"),
            ("push", "Push an OCI image tag to its registry"),
            ("inspect_digest", "Resolve the immutable sha256 RepoDigest for an OCI image"),
            ("cosign_sign", "Sign an OCI image digest via cosign"),
            ("cosign_verify", "Verify an OCI image signature via cosign (issuer, identity_regexp)"),
            ("import_k3d", "Import a local OCI image into a K3d cluster"),
            ("import_lima_k3s", "Import a local OCI image into a Lima K3s node's containerd"),
        ];
        ExtensionMeta {
            name: "oci".to_owned(),
            version: env!("CARGO_PKG_VERSION").to_owned(),
            description: "OCI image builds, pure-Rust ELF .note.stapsdt USDT verification, Cosign & K3d/Lima import".to_owned(),
            modules: vec!["Oci".to_owned()],
            functions: fn_defs
                .iter()
                .map(|(f, doc)| ExtensionFnMeta {
                    module: "Oci".to_owned(),
                    function: (*f).to_owned(),
                    doc: (*doc).to_owned(),
                })
                .collect(),
        }
    }

    fn register(&self, reg: &mut HostRegistry) -> Result<(), ScriptError> {
        reg.register("Oci", "parse_ref", |_ctx, args| {
            let raw = arg_str(args, 0);
            Ok(res_to_sv(parse_oci_ref(&raw).map(|r| {
                rec(vec![
                    ("raw", ScriptValue::str(r.raw)),
                    ("registry", ScriptValue::str(r.registry)),
                    ("repository", ScriptValue::str(r.repository)),
                    ("tag", ScriptValue::str(r.tag)),
                    ("digest", ScriptValue::str(r.digest)),
                    ("is_pinned_digest", ScriptValue::Bool(r.is_pinned_digest)),
                    ("is_mutable_tag", ScriptValue::Bool(r.is_mutable_tag)),
                ])
            })))
        });

        reg.register("Oci", "verify_elf_usdt", |_ctx, args| {
            let path = arg_str(args, 0);
            let req = arg_str_list(args, 1);
            Ok(res_to_sv(verify_elf_usdt(&path, &req).map(|rep| {
                rec(vec![
                    ("path", ScriptValue::str(rep.path)),
                    ("passed", ScriptValue::Bool(rep.passed)),
                    (
                        "marker_count",
                        ScriptValue::I64(i64::try_from(rep.marker_count).unwrap_or(i64::MAX)),
                    ),
                    (
                        "providers",
                        ScriptValue::list(rep.providers.into_iter().map(ScriptValue::str).collect()),
                    ),
                    (
                        "missing_providers",
                        ScriptValue::list(
                            rep.missing_providers
                                .into_iter()
                                .map(ScriptValue::str)
                                .collect(),
                        ),
                    ),
                ])
            })))
        });

        reg.register("Oci", "build", |_ctx, args| {
            let context_dir = arg_str(args, 0);
            let dockerfile = arg_str(args, 1);
            let tag = arg_str(args, 2);
            let platform = arg_str(args, 3);
            let mut cli = vec![
                "buildx".to_owned(),
                "build".to_owned(),
                "--load".to_owned(),
                "-f".to_owned(),
                dockerfile,
                "-t".to_owned(),
                tag,
            ];
            if !platform.is_empty() {
                cli.push("--platform".to_owned());
                cli.push(platform);
            }
            cli.push(context_dir);
            Ok(res_to_sv(run_cli("docker", &cli).map(ScriptValue::str)))
        });

        reg.register("Oci", "push", |_ctx, args| {
            let tag = arg_str(args, 0);
            Ok(res_to_sv(
                run_cli("docker", &["push".to_owned(), tag]).map(ScriptValue::str),
            ))
        });

        reg.register("Oci", "inspect_digest", |_ctx, args| {
            let image = arg_str(args, 0);
            Ok(res_to_sv(
                run_cli(
                    "docker",
                    &[
                        "image".to_owned(),
                        "inspect".to_owned(),
                        "--format".to_owned(),
                        "{{index .RepoDigests 0}}".to_owned(),
                        image,
                    ],
                )
                .map(ScriptValue::str),
            ))
        });

        reg.register("Oci", "cosign_sign", |_ctx, args| {
            let image = arg_str(args, 0);
            Ok(res_to_sv(
                run_cli("cosign", &["sign".to_owned(), "--yes".to_owned(), image])
                    .map(ScriptValue::str),
            ))
        });

        reg.register("Oci", "cosign_verify", |_ctx, args| {
            let image = arg_str(args, 0);
            let issuer = arg_str(args, 1);
            let identity_re = arg_str(args, 2);
            let mut cli = vec!["verify".to_owned()];
            if !issuer.is_empty() {
                cli.push("--certificate-oidc-issuer".to_owned());
                cli.push(issuer);
            }
            if !identity_re.is_empty() {
                cli.push("--certificate-identity-regexp".to_owned());
                cli.push(identity_re);
            }
            cli.push(image);
            Ok(res_to_sv(run_cli("cosign", &cli).map(ScriptValue::str)))
        });

        reg.register("Oci", "import_k3d", |_ctx, args| {
            let image = arg_str(args, 0);
            let cluster = arg_str(args, 1);
            Ok(res_to_sv(
                run_cli(
                    "k3d",
                    &["image".to_owned(), "import".to_owned(), image, "-c".to_owned(), cluster],
                )
                .map(ScriptValue::str),
            ))
        });

        reg.register("Oci", "import_lima_k3s", |_ctx, args| {
            let image = arg_str(args, 0);
            let vm = arg_str(args, 1);
            let cmd = format!(
                "docker save '{}' | limactl shell '{}' -- sudo k3s ctr images import -",
                image.replace('\'', ""),
                vm.replace('\'', "")
            );
            Ok(res_to_sv(
                run_cli("sh", &["-c".to_owned(), cmd]).map(ScriptValue::str),
            ))
        });

        Ok(())
    }
}

fn arg_str(args: &[ScriptValue], idx: usize) -> String {
    args.get(idx).map_or_else(String::new, sv_to_str)
}

fn arg_str_list(args: &[ScriptValue], idx: usize) -> Vec<String> {
    match args.get(idx) {
        Some(ScriptValue::List(items)) => items.iter().map(sv_to_str).collect(),
        _ => Vec::new(),
    }
}

fn sv_to_str(v: &ScriptValue) -> String {
    match v {
        ScriptValue::Str(s) => s.to_string(),
        other => other.to_string(),
    }
}

fn rec(fields: Vec<(&str, ScriptValue)>) -> ScriptValue {
    let mut map = BTreeMap::new();
    for (k, v) in fields {
        map.insert(Arc::from(k), v);
    }
    ScriptValue::Record(Arc::new(map))
}

fn res_to_sv(r: Result<ScriptValue, String>) -> ScriptValue {
    match r {
        Ok(v) => ScriptValue::ok(v),
        Err(e) => ScriptValue::err(ScriptValue::str(e)),
    }
}

#[cfg(test)]
mod tests {
    use roc_forge_eval::eval_module_function;
    use roc_forge_script::{CapabilityProfile, EvalBudget, ScriptContext};

    use super::*;

    fn build_synthetic_elf_with_usdt(markers: &[(&str, &str)]) -> Vec<u8> {
        let mut note_sec = Vec::new();
        for (provider, probe) in markers {
            let name = b"stapsdt\0";
            let mut desc = vec![0u8; 24]; // loc, base, semaphore
            desc.extend_from_slice(provider.as_bytes());
            desc.push(0);
            desc.extend_from_slice(probe.as_bytes());
            desc.push(0);
            desc.extend_from_slice(b"8@%rdi\0");

            note_sec.extend_from_slice(&u32::try_from(name.len()).expect("len").to_le_bytes());
            note_sec.extend_from_slice(&u32::try_from(desc.len()).expect("len").to_le_bytes());
            note_sec.extend_from_slice(&NT_STAPSDT.to_le_bytes());
            note_sec.extend_from_slice(name);
            while note_sec.len() % 4 != 0 {
                note_sec.push(0);
            }
            note_sec.extend_from_slice(&desc);
            while note_sec.len() % 4 != 0 {
                note_sec.push(0);
            }
        }

        // Minimal 64-byte ELF64 header + 1 section header (64 bytes) + note section
        let shoff: u64 = 64;
        let note_off: u64 = 128;
        let mut elf = vec![0u8; 128];
        elf[0..4].copy_from_slice(ELF_MAGIC);
        elf[4] = ELFCLASS64;
        elf[5] = ELFDATA2LSB;
        elf[40..48].copy_from_slice(&shoff.to_le_bytes());
        elf[58..60].copy_from_slice(&64u16.to_le_bytes()); // e_shentsize
        elf[60..62].copy_from_slice(&1u16.to_le_bytes()); // e_shnum
        // Section header 0: SHT_NOTE
        elf[68..72].copy_from_slice(&SHT_NOTE.to_le_bytes());
        elf[88..96].copy_from_slice(&note_off.to_le_bytes());
        elf[96..104].copy_from_slice(&(note_sec.len() as u64).to_le_bytes());
        elf.extend_from_slice(&note_sec);
        elf
    }

    #[test]
    fn parses_oci_refs_and_verifies_elf64_usdt_notes_from_roc() {
        let pinned = parse_oci_ref(
            "123456789012.dkr.ecr.us-east-1.amazonaws.com/dxp/dq:v0.4.0@sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
        )
        .expect("pinned ref");
        assert!(pinned.is_pinned_digest);
        assert!(!pinned.is_mutable_tag);
        assert_eq!(pinned.registry, "123456789012.dkr.ecr.us-east-1.amazonaws.com");

        let dev = parse_oci_ref("dxp/dq:dev").expect("dev ref");
        assert!(!dev.is_pinned_digest);
        assert!(dev.is_mutable_tag);

        let elf = build_synthetic_elf_with_usdt(&[
            ("roc_flow", "step_end"),
            ("dq_media", "asset_stage_end"),
            ("portico_async", "task_poll_enter"),
        ]);
        let tmp = std::env::temp_dir().join("roc_oci_ext_usdt_test.elf");
        std::fs::write(&tmp, &elf).expect("write synthetic elf");

        let mut host = HostRegistry::empty();
        host.install_extension(&OciExtension).expect("install oci");

        let script = r#"
app [check] { cli: platform "roc-cli-std" }
import cli.Oci

check = |elf_path| {
    rep = Oci.verify_elf_usdt!(elf_path, ["roc_flow", "dq_media", "portico_async"])?
    Ok(rep.passed)
}
"#;
        let out = eval_module_function(
            "OciUsdtGate",
            script,
            "check",
            &[ScriptValue::str(tmp.display().to_string())],
            CapabilityProfile::allow_list(["Oci"]),
            &host,
            &ScriptContext::default(),
            EvalBudget::cli_default(),
        )
        .expect("roc oci check");
        assert_eq!(out.value, ScriptValue::ok(ScriptValue::Bool(true)));
        let _ = std::fs::remove_file(&tmp);
    }
}
