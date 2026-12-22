//! `roc-forge synth` CLI subcommand: preview, export (Parquet / CSV / JSONL), explore built-in
//! Asset Management static corpora, and synthesize Roc generators from schemas/ODCS contracts.

use std::fs::{self, File};
use std::io::{self, Write as _};
use std::path::Path;
use std::sync::Arc;
use std::time::Instant;

use datafusion::prelude::SessionContext;
use parquet::arrow::ArrowWriter;
use parquet::basic::{Compression, ZstdLevel};
use parquet::file::properties::WriterProperties;
use roc_forge_datagen::{
    FaultConfig, get_builtin_corpus, list_builtin_corpora, parse_odcs_or_compact_schema,
    synthesize_roc_from_schema,
};
use roc_forge_datafusion::{
    SynthTableProvider, VersionedCalendarRegistry, VersionedSynthRegistry,
    batches_to_bounded_json,
};

pub fn run_synth_cli(args: &[String]) -> Result<(), io::Error> {
    let sub = args.first().map_or("help", String::as_str);
    match sub {
        "corpora" => cmd_corpora(&args[1..]),
        "preview" => cmd_preview(&args[1..]),
        "export" => cmd_export(&args[1..]),
        "from-schema" => cmd_from_schema(&args[1..]),
        "help" | "-h" | "--help" => {
            print_help();
            Ok(())
        }
        other => Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("unknown `roc-forge synth` subcommand `{other}` (try `corpora`, `preview`, `export`, `from-schema`)"),
        )),
    }
}

fn print_help() {
    println!(
        "roc-forge synth — Deterministic Roc 0.1.0 Test Data Generator CLI\n\n\
         USAGE:\n\
           roc-forge synth corpora [corpus_name]\n\
           roc-forge synth preview <module.roc> [--table=<name>] [--rows=15] [--seed=42] [--format=table|json]\n\
           roc-forge synth export <module.roc> --out=<file.parquet|file.csv|file.jsonl> [--table=<name>] [--rows=10000] [--seed=42]\n\
           roc-forge synth from-schema [--table=<name>] (--cols=\"col:type,...\" | --schema-file=<schema.json>) [--out=<gen.roc>]"
    );
}

fn flag_value<'a>(args: &'a [String], key: &str) -> Option<&'a str> {
    let prefix = format!("{key}=");
    for (i, arg) in args.iter().enumerate() {
        if let Some(v) = arg.strip_prefix(&prefix) {
            return Some(v);
        }
        if arg == key {
            return args.get(i + 1).map(String::as_str);
        }
    }
    None
}

fn cmd_corpora(args: &[String]) -> Result<(), io::Error> {
    if let Some(name) = args.first() {
        let Some(corpus) = get_builtin_corpus(name) else {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                format!("unknown static corpus `{name}`"),
            ));
        };
        println!(
            "Corpus `{}` ({} entries, standard: {})",
            corpus.info.name, corpus.info.row_count, corpus.info.source_standard
        );
        println!("Fields: {}\n", corpus.info.fields.join(", "));
        for entry in corpus.entries.iter().take(25) {
            let row: Vec<String> = corpus
                .info
                .fields
                .iter()
                .map(|f| format!("{f}={}", entry.fields.get(f).map_or("", String::as_str)))
                .collect();
            println!("  {}  (w={})", row.join(" | "), entry.weight);
        }
        if corpus.entries.len() > 25 {
            println!("  ... ({} more entries)", corpus.entries.len() - 25);
        }
        return Ok(());
    }

    println!("Built-in Asset Management & US Static Corpora (17):");
    for c in list_builtin_corpora() {
        println!(
            "  {:<22} {:<18} {:>3} rows  fields=[{}]",
            c.name,
            c.category,
            c.row_count,
            c.fields.join(", ")
        );
    }
    Ok(())
}

fn load_synth_module(
    path: &Path,
) -> Result<(Arc<VersionedSynthRegistry>, Vec<String>), io::Error> {
    let src = fs::read_to_string(path)?;
    let mod_name = path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("SynthCli");
    let cals = Arc::new(VersionedCalendarRegistry::default());
    let reg = Arc::new(VersionedSynthRegistry::new(cals));
    let bundle = reg
        .register_roc_module(mod_name, &src)
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
    let names = bundle.tables.into_iter().map(|t| t.name).collect();
    Ok((reg, names))
}

fn collect_batches_sync(
    reg: &Arc<VersionedSynthRegistry>,
    table_name: &str,
    rows: u64,
    seed: Option<u64>,
) -> Result<(arrow_schema::SchemaRef, Vec<arrow_array::RecordBatch>, u64), io::Error> {
    let snap = reg.snapshot();
    let spec = snap.tables.get(table_name).cloned().ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::NotFound,
            format!("table `{table_name}` not found in module"),
        )
    })?;
    let eff_seed = seed.unwrap_or(spec.default_seed);
    let provider = SynthTableProvider::new(
        spec,
        rows,
        eff_seed,
        FaultConfig::default(),
        Arc::new(snap.tables),
        Arc::new(reg.calendars().snapshot()),
    );
    let schema = datafusion::datasource::TableProvider::schema(&provider);
    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?;
    let batches = rt
        .block_on(async {
            let ctx = SessionContext::new();
            ctx.register_table("synth_out", Arc::new(provider))?;
            let df = ctx.sql(&format!("SELECT * FROM synth_out LIMIT {rows}")).await?;
            df.collect().await
        })
        .map_err(|e| io::Error::other(e.to_string()))?;
    Ok((schema, batches, eff_seed))
}

fn cmd_preview(args: &[String]) -> Result<(), io::Error> {
    let Some(file) = args.first().filter(|a| !a.starts_with('-')) else {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "usage: roc-forge synth preview <module.roc> [--table=<name>] [--rows=15] [--seed=42]",
        ));
    };
    let (reg, table_names) = load_synth_module(Path::new(file))?;
    let target = flag_value(args, "--table")
        .map(str::to_owned)
        .or_else(|| table_names.first().cloned())
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "no SynthTable found in file"))?;
    let rows: u64 = flag_value(args, "--rows")
        .and_then(|s| s.parse().ok())
        .unwrap_or(15)
        .clamp(1, 500);
    let seed = flag_value(args, "--seed").and_then(|s| s.parse().ok());
    let format = flag_value(args, "--format").unwrap_or("json");

    let t0 = Instant::now();
    let (_schema, batches, eff_seed) = collect_batches_sync(&reg, &target, rows, seed)?;
    let json_rows = batches_to_bounded_json(&batches, usize::try_from(rows).unwrap_or(15));
    let elapsed_ms = t0.elapsed().as_secs_f64() * 1000.0;

    if format == "json" {
        println!(
            "{}",
            serde_json::to_string_pretty(&serde_json::json!({
                "table": target,
                "seed": eff_seed,
                "rows": json_rows.len(),
                "elapsed_ms": elapsed_ms,
                "data": json_rows,
            }))
            .unwrap_or_default()
        );
    } else {
        println!(
            "==> dxp.synth.{target} ({} rows, seed={eff_seed}, {elapsed_ms:.2}ms)",
            json_rows.len()
        );
        for r in json_rows {
            println!("  {r}");
        }
    }
    Ok(())
}

fn cmd_export(args: &[String]) -> Result<(), io::Error> {
    let Some(file) = args.first().filter(|a| !a.starts_with('-')) else {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "usage: roc-forge synth export <module.roc> --out=<path.parquet|path.csv|path.jsonl> [--table=<name>] [--rows=10000] [--seed=42]",
        ));
    };
    let Some(out_path_str) = flag_value(args, "--out") else {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "missing required `--out=<path.parquet|path.csv|path.jsonl>`",
        ));
    };
    let (reg, table_names) = load_synth_module(Path::new(file))?;
    let target = flag_value(args, "--table")
        .map(str::to_owned)
        .or_else(|| table_names.first().cloned())
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "no SynthTable found in file"))?;
    let rows: u64 = flag_value(args, "--rows")
        .and_then(|s| s.parse().ok())
        .unwrap_or(10_000);
    let seed = flag_value(args, "--seed").and_then(|s| s.parse().ok());

    let t0 = Instant::now();
    let (schema, batches, eff_seed) = collect_batches_sync(&reg, &target, rows, seed)?;
    let out_path = Path::new(out_path_str);
    if let Some(parent) = out_path.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent)?;
    }

    let ext = out_path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("parquet")
        .to_ascii_lowercase();
    let total_rows: usize = batches.iter().map(arrow_array::RecordBatch::num_rows).sum();

    match ext.as_str() {
        "parquet" | "pq" => {
            let f = File::create(out_path)?;
            let props = WriterProperties::builder()
                .set_compression(Compression::ZSTD(ZstdLevel::default()))
                .build();
            let mut writer = ArrowWriter::try_new(f, schema, Some(props))
                .map_err(|e| io::Error::other(e.to_string()))?;
            for b in &batches {
                writer
                    .write(b)
                    .map_err(|e| io::Error::other(e.to_string()))?;
            }
            writer
                .close()
                .map_err(|e| io::Error::other(e.to_string()))?;
        }
        "csv" => {
            let f = File::create(out_path)?;
            let mut writer = arrow_csv::WriterBuilder::new()
                .with_header(true)
                .build(f);
            for b in &batches {
                writer
                    .write(b)
                    .map_err(|e| io::Error::other(e.to_string()))?;
            }
        }
        "jsonl" | "ndjson" | "json" => {
            let mut f = File::create(out_path)?;
            let json_rows = batches_to_bounded_json(&batches, total_rows);
            for r in json_rows {
                writeln!(f, "{r}")?;
            }
        }
        other => {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("unsupported export extension `.{other}` (use .parquet, .csv, or .jsonl)"),
            ));
        }
    }

    let bytes = fs::metadata(out_path).map_or(0, |m| m.len());
    let elapsed_ms = t0.elapsed().as_secs_f64() * 1000.0;
    println!(
        "Exported dxp.synth.{target} -> {} ({total_rows} rows, {bytes} bytes, seed={eff_seed}, {elapsed_ms:.2}ms)",
        out_path.display()
    );
    Ok(())
}

fn cmd_from_schema(args: &[String]) -> Result<(), io::Error> {
    let raw_schema = if let Some(sf) = flag_value(args, "--schema-file") {
        fs::read_to_string(sf)?
    } else if let Some(cols) = flag_value(args, "--cols") {
        cols.to_owned()
    } else {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "provide `--cols=\"col:type,...\"` or `--schema-file=<schema.json>`",
        ));
    };
    let (inferred_name, cols) = parse_odcs_or_compact_schema(&raw_schema)
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidInput, e))?;
    let table_name = flag_value(args, "--table").unwrap_or(&inferred_name);
    let rows: u64 = flag_value(args, "--rows")
        .and_then(|s| s.parse().ok())
        .unwrap_or(10_000);
    let seed: u64 = flag_value(args, "--seed")
        .and_then(|s| s.parse().ok())
        .unwrap_or(20260101);
    let roc_src = synthesize_roc_from_schema(
        table_name,
        &format!("Zero-PII synthetic twin synthesized from schema `{table_name}`"),
        rows,
        seed,
        &cols,
    );
    if let Some(out) = flag_value(args, "--out") {
        fs::write(out, &roc_src)?;
        println!("Wrote synthesized Roc generator -> {out} ({} columns)", cols.len());
    } else {
        print!("{roc_src}");
    }
    Ok(())
}
