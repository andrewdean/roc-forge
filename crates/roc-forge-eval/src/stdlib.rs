//! Pure built-in Roc 0.1.0 standard library for `roc-forge-eval` (100% OS-independent,
//! `wasm32-unknown-unknown` clean, deterministic, and fuel/memory accounted).

use std::collections::BTreeMap;
use std::sync::Arc;

use regex::Regex;
use roc_forge_script::{ScriptError, ScriptValue};

use crate::env::Val;
use crate::eval::Evaluator;

/// Dispatches qualified stdlib calls like `Str.join_with(xs, ",")` or `List.map(xs, f)`.
pub fn call_std_module(
    eval: &mut Evaluator<'_>,
    module: &str,
    func: &str,
    args: &[Val],
) -> Result<Val, ScriptError> {
    match module {
        "Str" => call_str(eval, func, args),
        "List" => call_list(eval, func, args),
        "Num" | "I64" | "F64" | "U64" | "U8" | "Math" => call_num(func, args),
        "Dict" => call_dict(eval, func, args),
        "Set" => call_set(eval, func, args),
        "Json" | "JsJson" => call_json(func, args),
        "Regex" => call_regex(func, args),
        "Try" | "Result" => call_result(eval, func, args),
        "Flow" => crate::flow::call_flow(eval, func, args),
        "Sql" => crate::sql_dsl::call_sql(func, args),
        "Rel" => crate::sql_dsl::call_rel(func, args),
        "Temporal" => crate::sql_dsl::call_temporal(func, args),
        "Model" => crate::sql_dsl::call_model(func, args),
        "Projection" => crate::sql_dsl::call_projection(func, args),
        "DqSql" => crate::sql_dsl::call_dq_sql(func, args),
        "Scd" => crate::patterns_dsl::call_scd(func, args),
        "Kimball" => crate::patterns_dsl::call_kimball(func, args),
        "Cdc" => crate::patterns_dsl::call_cdc(func, args),
        "Incremental" => crate::patterns_dsl::call_incremental(func, args),
        "Medallion" => crate::patterns_dsl::call_medallion(func, args),
        "DataVault" => crate::patterns_dsl::call_data_vault(func, args),
        "Semantic" => crate::patterns_dsl::call_semantic(func, args),
        "Maintenance" => crate::sql_dsl::call_maintenance(func, args),
        "Asset" => crate::orchestrate_dsl::call_asset(func, args),
        "Calendar" => crate::orchestrate_dsl::call_calendar(func, args),
        "Partition" => crate::orchestrate_dsl::call_partition(func, args),
        "Trigger" => crate::orchestrate_dsl::call_trigger(func, args),
        "Deps" => crate::orchestrate_dsl::call_deps(func, args),
        "Expect" => crate::orchestrate_dsl::call_expect(func, args),
        "LatePolicy" => crate::orchestrate_dsl::call_late_policy(func, args),
        "DqMode" => crate::orchestrate_dsl::call_dq_mode(func, args),
        "Maintain" => crate::orchestrate_dsl::call_maintain(func, args),
        "Stream" => crate::orchestrate_dsl::call_stream(func, args),
        "Connect" => crate::connector_dsl::call_connect(func, args),
        "ContractVerify" => crate::connector_dsl::call_contract_verify(func, args),
        "Rights" => crate::rights_unstructured_dsl::call_rights(func, args),
        "Unstructured" => crate::rights_unstructured_dsl::call_unstructured(func, args),
        "Html" => crate::html_dsl::call_html(func, args, &eval.project_config.html),
        "Attr" => crate::html_dsl::call_attr(func, args, &eval.project_config.html),
        "Datastar" => crate::html_dsl::call_datastar(func, args, &eval.project_config.html),
        "Response" => crate::service_dsl::call_response(func, args, &eval.project_config.html),
        "Sse" => crate::service_dsl::call_sse(func, args, &eval.project_config.html),
        "Ws" => crate::service_dsl::call_ws(func, args),
        "Grpc" => crate::service_dsl::call_grpc(func, args),
        "Flight" => crate::service_dsl::call_flight(func, args),
        "Call" => crate::service_dsl::call_outbound_builder(func, args),
        "Gen" => crate::datagen_dsl::call_gen(eval, func, args),
        "Corpus" => crate::datagen_dsl::call_corpus(func, args),
        "Guard" => crate::datagen_dsl::call_guard(func, args),
        "SynthTable" => crate::datagen_dsl::call_synth_table(eval, func, args),
        "Rng" => crate::datagen_dsl::call_rng(func, args),
        "Bool" => call_bool(func, args),
        _ => Err(ScriptError::UndefinedSymbol {
            name: format!("{module}.{func}"),
        }),
    }
}

/// Dispatches method-call syntax (`receiver.method(args...)`) on built-in values.
pub fn call_value_method(
    eval: &mut Evaluator<'_>,
    receiver: &Val,
    method: &str,
    args: &[Val],
) -> Result<Val, ScriptError> {
    let mut full_args = Vec::with_capacity(args.len() + 1);
    full_args.push(receiver.clone());
    full_args.extend_from_slice(args);

    match receiver {
        Val::Str(_) => call_str(eval, method, &full_args),
        Val::List(_) => call_list(eval, method, &full_args),
        Val::Bytes(bs) => match method {
            "len" => Ok(Val::I64(i64::try_from(bs.len()).unwrap_or(i64::MAX))),
            "is_empty" => Ok(Val::Bool(bs.is_empty())),
            "get" => {
                expect_arity("Bytes.get", &full_args, 2)?;
                let idx = usize::try_from(full_args[1].as_i64("Bytes.get")?.max(0)).unwrap_or(usize::MAX);
                Ok(bs.get(idx).map_or_else(
                    || Val::err(Val::tag("OutOfBounds", Vec::new())),
                    |&b| Val::ok(Val::U64(u64::from(b))),
                ))
            }
            _ => {
                let as_list = Val::list(bs.iter().map(|&b| Val::U64(u64::from(b))).collect());
                full_args[0] = as_list;
                call_list(eval, method, &full_args)
            }
        },
        Val::I64(_) | Val::U64(_) | Val::F64(_) => call_num(method, &full_args),
        Val::Dict(_) => call_dict(eval, method, &full_args),
        Val::Bool(_) => call_bool(method, &full_args),
        Val::Tag { name, .. } if matches!(name.as_ref(), "Ok" | "Err" | "Some" | "None") => {
            call_result(eval, method, &full_args)
        }
        _ => Err(ScriptError::TypeMismatch {
            expected: format!("value supporting method `.{method}`"),
            found: receiver.type_name().to_owned(),
            context: format!("method call `.{method}`"),
        }),
    }
}

fn expect_arity(callee: &str, args: &[Val], expected: usize) -> Result<(), ScriptError> {
    if args.len() == expected {
        Ok(())
    } else {
        Err(ScriptError::InvalidArity {
            callee: callee.to_owned(),
            expected,
            found: args.len(),
        })
    }
}

fn call_str(eval: &mut Evaluator<'_>, func: &str, args: &[Val]) -> Result<Val, ScriptError> {
    match func {
        "len" | "count_utf8_bytes" => {
            expect_arity("Str.len", args, 1)?;
            let s = args[0].as_str("Str.len")?;
            Ok(Val::I64(i64::try_from(s.len()).unwrap_or(i64::MAX)))
        }
        "is_empty" => {
            expect_arity("Str.is_empty", args, 1)?;
            Ok(Val::Bool(args[0].as_str("Str.is_empty")?.is_empty()))
        }
        "trim" => {
            expect_arity("Str.trim", args, 1)?;
            Ok(Val::str(args[0].as_str("Str.trim")?.trim()))
        }
        "trim_start" => {
            expect_arity("Str.trim_start", args, 1)?;
            Ok(Val::str(args[0].as_str("Str.trim_start")?.trim_start()))
        }
        "trim_end" => {
            expect_arity("Str.trim_end", args, 1)?;
            Ok(Val::str(args[0].as_str("Str.trim_end")?.trim_end()))
        }
        "to_lowercase" | "to_lower" => {
            expect_arity("Str.to_lowercase", args, 1)?;
            Ok(Val::str(args[0].as_str("Str.to_lowercase")?.to_lowercase()))
        }
        "to_uppercase" | "to_upper" => {
            expect_arity("Str.to_uppercase", args, 1)?;
            Ok(Val::str(args[0].as_str("Str.to_uppercase")?.to_uppercase()))
        }
        "contains" => {
            expect_arity("Str.contains", args, 2)?;
            let hay = args[0].as_str("Str.contains")?;
            let needle = args[1].as_str("Str.contains")?;
            Ok(Val::Bool(hay.contains(needle)))
        }
        "starts_with" => {
            expect_arity("Str.starts_with", args, 2)?;
            Ok(Val::Bool(
                args[0]
                    .as_str("Str.starts_with")?
                    .starts_with(args[1].as_str("Str.starts_with")?),
            ))
        }
        "ends_with" => {
            expect_arity("Str.ends_with", args, 2)?;
            Ok(Val::Bool(
                args[0]
                    .as_str("Str.ends_with")?
                    .ends_with(args[1].as_str("Str.ends_with")?),
            ))
        }
        "drop_prefix" => {
            expect_arity("Str.drop_prefix", args, 2)?;
            let s = args[0].as_str("Str.drop_prefix")?;
            let prefix = args[1].as_str("Str.drop_prefix")?;
            Ok(Val::str(s.strip_prefix(prefix).unwrap_or(s)))
        }
        "drop_suffix" => {
            expect_arity("Str.drop_suffix", args, 2)?;
            let s = args[0].as_str("Str.drop_suffix")?;
            let suffix = args[1].as_str("Str.drop_suffix")?;
            Ok(Val::str(s.strip_suffix(suffix).unwrap_or(s)))
        }
        "with_prefix" => {
            expect_arity("Str.with_prefix", args, 2)?;
            let s = args[0].as_str("Str.with_prefix")?;
            let prefix = args[1].as_str("Str.with_prefix")?;
            eval.charge_bytes(s.len() + prefix.len())?;
            Ok(Val::str(format!("{prefix}{s}")))
        }
        "with_suffix" => {
            expect_arity("Str.with_suffix", args, 2)?;
            let s = args[0].as_str("Str.with_suffix")?;
            let suffix = args[1].as_str("Str.with_suffix")?;
            eval.charge_bytes(s.len() + suffix.len())?;
            Ok(Val::str(format!("{s}{suffix}")))
        }
        "concat" => {
            expect_arity("Str.concat", args, 2)?;
            let a = args[0].as_str("Str.concat")?;
            let b = args[1].as_str("Str.concat")?;
            eval.charge_bytes(a.len() + b.len())?;
            Ok(Val::str(format!("{a}{b}")))
        }
        "repeat" => {
            expect_arity("Str.repeat", args, 2)?;
            let s = args[0].as_str("Str.repeat")?;
            let count = usize::try_from(args[1].as_i64("Str.repeat")?.max(0)).unwrap_or(0);
            let total = s.len().saturating_mul(count);
            eval.charge_bytes(total)?;
            Ok(Val::str(s.repeat(count)))
        }
        "split_on" | "split" => {
            expect_arity("Str.split_on", args, 2)?;
            let s = args[0].as_str("Str.split_on")?;
            let sep = args[1].as_str("Str.split_on")?;
            let parts: Vec<Val> = s.split(sep).map(Val::str).collect();
            eval.charge_bytes(parts.len() * 32)?;
            Ok(Val::list(parts))
        }
        "join_with" => {
            expect_arity("Str.join_with", args, 2)?;
            let items = args[0].as_list("Str.join_with")?;
            let sep = args[1].as_str("Str.join_with")?;
            let mut out = String::new();
            for (idx, item) in items.iter().enumerate() {
                if idx > 0 {
                    out.push_str(sep);
                }
                out.push_str(item.as_str("Str.join_with element")?);
            }
            eval.charge_bytes(out.len())?;
            Ok(Val::str(out))
        }
        "replace_each" | "replace" => {
            expect_arity("Str.replace_each", args, 3)?;
            let s = args[0].as_str("Str.replace_each")?;
            let from = args[1].as_str("Str.replace_each")?;
            let to = args[2].as_str("Str.replace_each")?;
            let replaced = s.replace(from, to);
            eval.charge_bytes(replaced.len())?;
            Ok(Val::str(replaced))
        }
        "replace_first" => {
            expect_arity("Str.replace_first", args, 3)?;
            let s = args[0].as_str("Str.replace_first")?;
            let from = args[1].as_str("Str.replace_first")?;
            let to = args[2].as_str("Str.replace_first")?;
            let replaced = s.replacen(from, to, 1);
            eval.charge_bytes(replaced.len())?;
            Ok(Val::str(replaced))
        }
        "chars" | "graphemes" => {
            expect_arity("Str.chars", args, 1)?;
            let s = args[0].as_str("Str.chars")?;
            let items: Vec<Val> = s.chars().map(|c| Val::str(c.to_string())).collect();
            eval.charge_bytes(items.len() * 8)?;
            Ok(Val::list(items))
        }
        "to_bytes" | "bytes" => {
            expect_arity("Str.to_bytes", args, 1)?;
            let s = args[0].as_str("Str.to_bytes")?;
            let items: Vec<Val> = s.bytes().map(|b| Val::I64(i64::from(b))).collect();
            eval.charge_bytes(items.len() * 8)?;
            Ok(Val::list(items))
        }
        "slice" => {
            expect_arity("Str.slice", args, 3)?;
            let s = args[0].as_str("Str.slice")?;
            let start = usize::try_from(args[1].as_i64("Str.slice start")?.max(0)).unwrap_or(0);
            let end = usize::try_from(args[2].as_i64("Str.slice end")?.max(0)).unwrap_or(0);
            let sliced: String = s
                .chars()
                .skip(start)
                .take(end.saturating_sub(start))
                .collect();
            eval.charge_bytes(sliced.len())?;
            Ok(Val::str(sliced))
        }
        "to_i64" => {
            expect_arity("Str.to_i64", args, 1)?;
            let s = args[0].as_str("Str.to_i64")?.trim();
            match s.parse::<i64>() {
                Ok(n) => Ok(Val::ok(Val::I64(n))),
                Err(_) => Ok(Val::err(Val::tag("InvalidNumStr", Vec::new()))),
            }
        }
        "to_i32" => {
            expect_arity("Str.to_i32", args, 1)?;
            let s = args[0].as_str("Str.to_i32")?.trim();
            match s.parse::<i32>() {
                Ok(n) => Ok(Val::ok(Val::I64(i64::from(n)))),
                Err(_) => Ok(Val::err(Val::tag("InvalidNumStr", Vec::new()))),
            }
        }
        "to_u64" => {
            expect_arity("Str.to_u64", args, 1)?;
            let s = args[0].as_str("Str.to_u64")?.trim();
            match s.parse::<u64>() {
                Ok(n) => Ok(Val::ok(Val::U64(n))),
                Err(_) => Ok(Val::err(Val::tag("InvalidNumStr", Vec::new()))),
            }
        }
        "to_u32" => {
            expect_arity("Str.to_u32", args, 1)?;
            let s = args[0].as_str("Str.to_u32")?.trim();
            match s.parse::<u32>() {
                Ok(n) => Ok(Val::ok(Val::U64(u64::from(n)))),
                Err(_) => Ok(Val::err(Val::tag("InvalidNumStr", Vec::new()))),
            }
        }
        "to_u16" => {
            expect_arity("Str.to_u16", args, 1)?;
            let s = args[0].as_str("Str.to_u16")?.trim();
            match s.parse::<u16>() {
                Ok(n) => Ok(Val::ok(Val::U64(u64::from(n)))),
                Err(_) => Ok(Val::err(Val::tag("InvalidNumStr", Vec::new()))),
            }
        }
        "to_u8" => {
            expect_arity("Str.to_u8", args, 1)?;
            let s = args[0].as_str("Str.to_u8")?.trim();
            match s.parse::<u8>() {
                Ok(n) => Ok(Val::ok(Val::U64(u64::from(n)))),
                Err(_) => Ok(Val::err(Val::tag("InvalidNumStr", Vec::new()))),
            }
        }
        "to_f64" | "to_dec" => {
            expect_arity("Str.to_f64", args, 1)?;
            let s = args[0].as_str("Str.to_f64")?.trim();
            match s.parse::<f64>() {
                Ok(n) => Ok(Val::ok(Val::F64(n))),
                Err(_) => Ok(Val::err(Val::tag("InvalidNumStr", Vec::new()))),
            }
        }
        "to_utf8" => {
            expect_arity("Str.to_utf8", args, 1)?;
            let bytes = args[0].as_str("Str.to_utf8")?.as_bytes();
            eval.charge_bytes(bytes.len())?;
            Ok(Val::Bytes(Arc::from(bytes)))
        }
        "from_utf8" => {
            expect_arity("Str.from_utf8", args, 1)?;
            let bytes: Vec<u8> = match &args[0] {
                Val::Bytes(b) => b.to_vec(),
                Val::List(xs) => xs
                    .iter()
                    .map(|x| {
                        u8::try_from(x.as_i64("Str.from_utf8 byte")?)
                            .map_err(|_| ScriptError::TypeMismatch {
                                expected: "U8".to_owned(),
                                found: "I64(out of range)".to_owned(),
                                context: "Str.from_utf8".to_owned(),
                            })
                    })
                    .collect::<Result<Vec<u8>, _>>()?,
                other => {
                    return Err(ScriptError::TypeMismatch {
                        expected: "Bytes or List(U8)".to_owned(),
                        found: other.type_name().to_owned(),
                        context: "Str.from_utf8".to_owned(),
                    });
                }
            };
            match String::from_utf8(bytes) {
                Ok(s) => Ok(Val::ok(Val::str(s))),
                Err(_) => Ok(Val::err(Val::tag("BadUtf8", Vec::new()))),
            }
        }
        "to_str" => {
            expect_arity("Str.to_str", args, 1)?;
            Ok(Val::str(args[0].to_interp_string()))
        }
        _ => Err(ScriptError::UndefinedSymbol {
            name: format!("Str.{func}"),
        }),
    }
}

fn call_list(eval: &mut Evaluator<'_>, func: &str, args: &[Val]) -> Result<Val, ScriptError> {
    match func {
        "len" => {
            expect_arity("List.len", args, 1)?;
            let xs = args[0].as_list("List.len")?;
            Ok(Val::I64(i64::try_from(xs.len()).unwrap_or(i64::MAX)))
        }
        "is_empty" => {
            expect_arity("List.is_empty", args, 1)?;
            Ok(Val::Bool(args[0].as_list("List.is_empty")?.is_empty()))
        }
        "first" => {
            expect_arity("List.first", args, 1)?;
            let xs = args[0].as_list("List.first")?;
            Ok(xs.first().cloned().map_or_else(
                || Val::err(Val::tag("ListWasEmpty", Vec::new())),
                Val::ok,
            ))
        }
        "last" => {
            expect_arity("List.last", args, 1)?;
            let xs = args[0].as_list("List.last")?;
            Ok(xs.last().cloned().map_or_else(
                || Val::err(Val::tag("ListWasEmpty", Vec::new())),
                Val::ok,
            ))
        }
        "get" => {
            expect_arity("List.get", args, 2)?;
            let xs = args[0].as_list("List.get")?;
            let idx = args[1].as_i64("List.get index")?;
            let item = usize::try_from(idx).ok().and_then(|i| xs.get(i)).cloned();
            Ok(item.map_or_else(|| Val::err(Val::tag("OutOfBounds", Vec::new())), Val::ok))
        }
        "append" => {
            expect_arity("List.append", args, 2)?;
            let mut xs = args[0].as_list("List.append")?.to_vec();
            xs.push(args[1].clone());
            eval.charge_bytes(xs.len() * 32)?;
            Ok(Val::list(xs))
        }
        "concat" => {
            expect_arity("List.concat", args, 2)?;
            let a = args[0].as_list("List.concat")?;
            let b = args[1].as_list("List.concat")?;
            eval.charge_bytes((a.len() + b.len()) * 32)?;
            let mut out = Vec::with_capacity(a.len() + b.len());
            out.extend_from_slice(a);
            out.extend_from_slice(b);
            Ok(Val::list(out))
        }
        "repeat" => {
            expect_arity("List.repeat", args, 2)?;
            let count = usize::try_from(args[1].as_i64("List.repeat")?.max(0)).unwrap_or(0);
            let bytes = count.saturating_mul(args[0].approx_bytes());
            eval.charge_bytes(bytes)?;
            Ok(Val::list(vec![args[0].clone(); count]))
        }
        "range" => {
            expect_arity("List.range", args, 2)?;
            let start = args[0].as_i64("List.range start")?;
            let end = args[1].as_i64("List.range end")?;
            if end <= start {
                return Ok(Val::list(Vec::new()));
            }
            let count = usize::try_from(end - start).unwrap_or(usize::MAX);
            eval.charge_bytes(count.saturating_mul(32))?;
            Ok(Val::list((start..end).map(Val::I64).collect()))
        }
        "reverse" => {
            expect_arity("List.reverse", args, 1)?;
            let mut xs = args[0].as_list("List.reverse")?.to_vec();
            xs.reverse();
            Ok(Val::list(xs))
        }
        "take_first" => {
            expect_arity("List.take_first", args, 2)?;
            let xs = args[0].as_list("List.take_first")?;
            let n = usize::try_from(args[1].as_i64("List.take_first")?.max(0)).unwrap_or(0);
            Ok(Val::list(xs.iter().take(n).cloned().collect()))
        }
        "drop_first" => {
            expect_arity("List.drop_first", args, 2)?;
            let xs = args[0].as_list("List.drop_first")?;
            let n = usize::try_from(args[1].as_i64("List.drop_first")?.max(0)).unwrap_or(0);
            Ok(Val::list(xs.iter().skip(n).cloned().collect()))
        }
        "drop_last" => {
            expect_arity("List.drop_last", args, 2)?;
            let xs = args[0].as_list("List.drop_last")?;
            let n = usize::try_from(args[1].as_i64("List.drop_last")?.max(0)).unwrap_or(0);
            let keep = xs.len().saturating_sub(n);
            Ok(Val::list(xs.iter().take(keep).cloned().collect()))
        }
        "take_last" => {
            expect_arity("List.take_last", args, 2)?;
            let xs = args[0].as_list("List.take_last")?;
            let n = usize::try_from(args[1].as_i64("List.take_last")?.max(0)).unwrap_or(0);
            let skip = xs.len().saturating_sub(n);
            Ok(Val::list(xs.iter().skip(skip).cloned().collect()))
        }
        "contains" => {
            expect_arity("List.contains", args, 2)?;
            let xs = args[0].as_list("List.contains")?;
            Ok(Val::Bool(xs.iter().any(|x| x == &args[1])))
        }
        "map" => {
            expect_arity("List.map", args, 2)?;
            let xs = args[0].as_list("List.map")?.to_vec();
            let f = args[1].clone();
            let mut out = Vec::with_capacity(xs.len());
            for item in xs {
                eval.charge_step()?;
                out.push(eval.apply_value(&f, &[item])?);
            }
            eval.charge_bytes(out.len() * 32)?;
            Ok(Val::list(out))
        }
        "keep_if" => {
            expect_arity("List.keep_if", args, 2)?;
            let xs = args[0].as_list("List.keep_if")?.to_vec();
            let pred = args[1].clone();
            let mut out = Vec::new();
            for item in xs {
                eval.charge_step()?;
                if eval.apply_value(&pred, std::slice::from_ref(&item))?.as_bool("List.keep_if")? {
                    out.push(item);
                }
            }
            Ok(Val::list(out))
        }
        "drop_if" => {
            expect_arity("List.drop_if", args, 2)?;
            let xs = args[0].as_list("List.drop_if")?.to_vec();
            let pred = args[1].clone();
            let mut out = Vec::new();
            for item in xs {
                eval.charge_step()?;
                if !eval.apply_value(&pred, std::slice::from_ref(&item))?.as_bool("List.drop_if")? {
                    out.push(item);
                }
            }
            Ok(Val::list(out))
        }
        "fold" => {
            expect_arity("List.fold", args, 3)?;
            let xs = args[0].as_list("List.fold")?.to_vec();
            let mut acc = args[1].clone();
            let f = args[2].clone();
            for item in xs {
                eval.charge_step()?;
                acc = eval.apply_value(&f, &[acc, item])?;
            }
            Ok(acc)
        }
        "any" => {
            expect_arity("List.any", args, 2)?;
            let xs = args[0].as_list("List.any")?.to_vec();
            let pred = args[1].clone();
            for item in xs {
                eval.charge_step()?;
                if eval.apply_value(&pred, &[item])?.as_bool("List.any")? {
                    return Ok(Val::Bool(true));
                }
            }
            Ok(Val::Bool(false))
        }
        "all" => {
            expect_arity("List.all", args, 2)?;
            let xs = args[0].as_list("List.all")?.to_vec();
            let pred = args[1].clone();
            for item in xs {
                eval.charge_step()?;
                if !eval.apply_value(&pred, &[item])?.as_bool("List.all")? {
                    return Ok(Val::Bool(false));
                }
            }
            Ok(Val::Bool(true))
        }
        "find_first" => {
            expect_arity("List.find_first", args, 2)?;
            let xs = args[0].as_list("List.find_first")?.to_vec();
            let pred = args[1].clone();
            for item in xs {
                eval.charge_step()?;
                if eval.apply_value(&pred, std::slice::from_ref(&item))?.as_bool("List.find_first")? {
                    return Ok(Val::ok(item));
                }
            }
            Ok(Val::err(Val::tag("NotFound", Vec::new())))
        }
        "sum" => {
            expect_arity("List.sum", args, 1)?;
            let xs = args[0].as_list("List.sum")?;
            let has_float = xs.iter().any(|x| matches!(x, Val::F64(_)));
            if has_float {
                let mut total = 0.0;
                for x in xs {
                    total += x.as_f64("List.sum")?;
                }
                Ok(Val::F64(total))
            } else {
                let mut total: i64 = 0;
                for x in xs {
                    total = total.wrapping_add(x.as_i64("List.sum")?);
                }
                Ok(Val::I64(total))
            }
        }
        "join_with" => call_str(eval, "join_with", args),
        _ => Err(ScriptError::UndefinedSymbol {
            name: format!("List.{func}"),
        }),
    }
}

fn call_num(func: &str, args: &[Val]) -> Result<Val, ScriptError> {
    match func {
        "to_str" => {
            expect_arity("Num.to_str", args, 1)?;
            Ok(Val::str(args[0].to_interp_string()))
        }
        "abs" => {
            expect_arity("Num.abs", args, 1)?;
            match &args[0] {
                Val::I64(n) => Ok(Val::I64(n.saturating_abs())),
                Val::F64(n) => Ok(Val::F64(n.abs())),
                Val::U64(n) => Ok(Val::U64(*n)),
                other => Err(ScriptError::TypeMismatch {
                    expected: "Num".to_owned(),
                    found: other.type_name().to_owned(),
                    context: "Num.abs".to_owned(),
                }),
            }
        }
        "min" => {
            expect_arity("Num.min", args, 2)?;
            if matches!((&args[0], &args[1]), (Val::F64(_), _) | (_, Val::F64(_))) {
                Ok(Val::F64(args[0].as_f64("Num.min")?.min(args[1].as_f64("Num.min")?)))
            } else {
                Ok(Val::I64(args[0].as_i64("Num.min")?.min(args[1].as_i64("Num.min")?)))
            }
        }
        "max" => {
            expect_arity("Num.max", args, 2)?;
            if matches!((&args[0], &args[1]), (Val::F64(_), _) | (_, Val::F64(_))) {
                Ok(Val::F64(args[0].as_f64("Num.max")?.max(args[1].as_f64("Num.max")?)))
            } else {
                Ok(Val::I64(args[0].as_i64("Num.max")?.max(args[1].as_i64("Num.max")?)))
            }
        }
        "floor" => {
            expect_arity("Num.floor", args, 1)?;
            #[allow(clippy::cast_possible_truncation)]
            Ok(Val::I64(args[0].as_f64("Num.floor")?.floor() as i64))
        }
        "ceiling" | "ceil" => {
            expect_arity("Num.ceiling", args, 1)?;
            #[allow(clippy::cast_possible_truncation)]
            Ok(Val::I64(args[0].as_f64("Num.ceiling")?.ceil() as i64))
        }
        "round" => {
            expect_arity("Num.round", args, 1)?;
            #[allow(clippy::cast_possible_truncation)]
            Ok(Val::I64(args[0].as_f64("Num.round")?.round() as i64))
        }
        "sqrt" => {
            expect_arity("Num.sqrt", args, 1)?;
            Ok(Val::F64(args[0].as_f64("Num.sqrt")?.sqrt()))
        }
        "to_f64" | "to_frac" => {
            expect_arity("Num.to_f64", args, 1)?;
            Ok(Val::F64(args[0].as_f64("Num.to_f64")?))
        }
        "to_i64" => {
            expect_arity("Num.to_i64", args, 1)?;
            #[allow(clippy::cast_possible_truncation)]
            Ok(Val::I64(match &args[0] {
                Val::F64(f) => *f as i64,
                other => other.as_i64("Num.to_i64")?,
            }))
        }
        _ => Err(ScriptError::UndefinedSymbol {
            name: format!("Num.{func}"),
        }),
    }
}

fn call_dict(eval: &mut Evaluator<'_>, func: &str, args: &[Val]) -> Result<Val, ScriptError> {
    match func {
        "empty" => Ok(Val::Dict(Arc::new(BTreeMap::new()))),
        "len" => {
            expect_arity("Dict.len", args, 1)?;
            let Val::Dict(m) = &args[0] else {
                return Err(ScriptError::TypeMismatch {
                    expected: "Dict".to_owned(),
                    found: args[0].type_name().to_owned(),
                    context: "Dict.len".to_owned(),
                });
            };
            Ok(Val::I64(i64::try_from(m.len()).unwrap_or(i64::MAX)))
        }
        "insert" => {
            expect_arity("Dict.insert", args, 3)?;
            let Val::Dict(m) = &args[0] else {
                return Err(ScriptError::TypeMismatch {
                    expected: "Dict".to_owned(),
                    found: args[0].type_name().to_owned(),
                    context: "Dict.insert".to_owned(),
                });
            };
            let mut next = m.as_ref().clone();
            next.insert(args[1].to_interp_string(), (args[1].clone(), args[2].clone()));
            eval.charge_bytes(next.len() * 64)?;
            Ok(Val::Dict(Arc::new(next)))
        }
        "get" => {
            expect_arity("Dict.get", args, 2)?;
            let Val::Dict(m) = &args[0] else {
                return Err(ScriptError::TypeMismatch {
                    expected: "Dict".to_owned(),
                    found: args[0].type_name().to_owned(),
                    context: "Dict.get".to_owned(),
                });
            };
            let key = args[1].to_interp_string();
            Ok(m.get(&key).map_or_else(
                || Val::err(Val::tag("KeyNotFound", Vec::new())),
                |(_, v)| Val::ok(v.clone()),
            ))
        }
        "remove" => {
            expect_arity("Dict.remove", args, 2)?;
            let Val::Dict(m) = &args[0] else {
                return Err(ScriptError::TypeMismatch {
                    expected: "Dict".to_owned(),
                    found: args[0].type_name().to_owned(),
                    context: "Dict.remove".to_owned(),
                });
            };
            let mut next = m.as_ref().clone();
            next.remove(&args[1].to_interp_string());
            Ok(Val::Dict(Arc::new(next)))
        }
        "contains" => {
            expect_arity("Dict.contains", args, 2)?;
            let Val::Dict(m) = &args[0] else {
                return Err(ScriptError::TypeMismatch {
                    expected: "Dict".to_owned(),
                    found: args[0].type_name().to_owned(),
                    context: "Dict.contains".to_owned(),
                });
            };
            Ok(Val::Bool(m.contains_key(&args[1].to_interp_string())))
        }
        "keys" => {
            expect_arity("Dict.keys", args, 1)?;
            let Val::Dict(m) = &args[0] else {
                return Err(ScriptError::TypeMismatch {
                    expected: "Dict".to_owned(),
                    found: args[0].type_name().to_owned(),
                    context: "Dict.keys".to_owned(),
                });
            };
            Ok(Val::list(m.values().map(|(k, _)| k.clone()).collect()))
        }
        "values" => {
            expect_arity("Dict.values", args, 1)?;
            let Val::Dict(m) = &args[0] else {
                return Err(ScriptError::TypeMismatch {
                    expected: "Dict".to_owned(),
                    found: args[0].type_name().to_owned(),
                    context: "Dict.values".to_owned(),
                });
            };
            Ok(Val::list(m.values().map(|(_, v)| v.clone()).collect()))
        }
        "to_list" => {
            expect_arity("Dict.to_list", args, 1)?;
            let Val::Dict(m) = &args[0] else {
                return Err(ScriptError::TypeMismatch {
                    expected: "Dict".to_owned(),
                    found: args[0].type_name().to_owned(),
                    context: "Dict.to_list".to_owned(),
                });
            };
            Ok(Val::list(
                m.values()
                    .map(|(k, v)| Val::tuple(vec![k.clone(), v.clone()]))
                    .collect(),
            ))
        }
        _ => Err(ScriptError::UndefinedSymbol {
            name: format!("Dict.{func}"),
        }),
    }
}

fn call_set(eval: &mut Evaluator<'_>, func: &str, args: &[Val]) -> Result<Val, ScriptError> {
    match func {
        "empty" => Ok(Val::Dict(Arc::new(BTreeMap::new()))),
        "from_list" => {
            expect_arity("Set.from_list", args, 1)?;
            let items = args[0].as_list("Set.from_list")?;
            let mut m = BTreeMap::new();
            for item in items {
                eval.charge_step()?;
                m.insert(item.to_interp_string(), (item.clone(), Val::Unit));
            }
            eval.charge_bytes(m.len() * 32)?;
            Ok(Val::Dict(Arc::new(m)))
        }
        "insert" => {
            expect_arity("Set.insert", args, 2)?;
            let Val::Dict(m) = &args[0] else {
                return Err(ScriptError::TypeMismatch {
                    expected: "Set".to_owned(),
                    found: args[0].type_name().to_owned(),
                    context: "Set.insert".to_owned(),
                });
            };
            let mut next = (**m).clone();
            next.insert(args[1].to_interp_string(), (args[1].clone(), Val::Unit));
            eval.charge_bytes(32)?;
            Ok(Val::Dict(Arc::new(next)))
        }
        "remove" => {
            expect_arity("Set.remove", args, 2)?;
            let Val::Dict(m) = &args[0] else {
                return Err(ScriptError::TypeMismatch {
                    expected: "Set".to_owned(),
                    found: args[0].type_name().to_owned(),
                    context: "Set.remove".to_owned(),
                });
            };
            let mut next = (**m).clone();
            next.remove(&args[1].to_interp_string());
            Ok(Val::Dict(Arc::new(next)))
        }
        "contains" => {
            expect_arity("Set.contains", args, 2)?;
            let Val::Dict(m) = &args[0] else {
                return Err(ScriptError::TypeMismatch {
                    expected: "Set".to_owned(),
                    found: args[0].type_name().to_owned(),
                    context: "Set.contains".to_owned(),
                });
            };
            Ok(Val::Bool(m.contains_key(&args[1].to_interp_string())))
        }
        "len" => {
            expect_arity("Set.len", args, 1)?;
            let Val::Dict(m) = &args[0] else {
                return Err(ScriptError::TypeMismatch {
                    expected: "Set".to_owned(),
                    found: args[0].type_name().to_owned(),
                    context: "Set.len".to_owned(),
                });
            };
            #[allow(clippy::cast_possible_wrap)]
            Ok(Val::I64(m.len() as i64))
        }
        "is_empty" => {
            expect_arity("Set.is_empty", args, 1)?;
            let Val::Dict(m) = &args[0] else {
                return Err(ScriptError::TypeMismatch {
                    expected: "Set".to_owned(),
                    found: args[0].type_name().to_owned(),
                    context: "Set.is_empty".to_owned(),
                });
            };
            Ok(Val::Bool(m.is_empty()))
        }
        "to_list" => {
            expect_arity("Set.to_list", args, 1)?;
            let Val::Dict(m) = &args[0] else {
                return Err(ScriptError::TypeMismatch {
                    expected: "Set".to_owned(),
                    found: args[0].type_name().to_owned(),
                    context: "Set.to_list".to_owned(),
                });
            };
            Ok(Val::list(m.values().map(|(k, _)| k.clone()).collect()))
        }
        "union" => {
            expect_arity("Set.union", args, 2)?;
            let (Val::Dict(a), Val::Dict(b)) = (&args[0], &args[1]) else {
                return Err(ScriptError::TypeMismatch {
                    expected: "Set, Set".to_owned(),
                    found: format!("{}, {}", args[0].type_name(), args[1].type_name()),
                    context: "Set.union".to_owned(),
                });
            };
            let mut out = (**a).clone();
            for (k, v) in b.as_ref() {
                out.insert(k.clone(), v.clone());
            }
            eval.charge_bytes(out.len() * 32)?;
            Ok(Val::Dict(Arc::new(out)))
        }
        "intersection" => {
            expect_arity("Set.intersection", args, 2)?;
            let (Val::Dict(a), Val::Dict(b)) = (&args[0], &args[1]) else {
                return Err(ScriptError::TypeMismatch {
                    expected: "Set, Set".to_owned(),
                    found: format!("{}, {}", args[0].type_name(), args[1].type_name()),
                    context: "Set.intersection".to_owned(),
                });
            };
            let out: BTreeMap<_, _> = a
                .iter()
                .filter(|(k, _)| b.contains_key(*k))
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect();
            Ok(Val::Dict(Arc::new(out)))
        }
        "difference" => {
            expect_arity("Set.difference", args, 2)?;
            let (Val::Dict(a), Val::Dict(b)) = (&args[0], &args[1]) else {
                return Err(ScriptError::TypeMismatch {
                    expected: "Set, Set".to_owned(),
                    found: format!("{}, {}", args[0].type_name(), args[1].type_name()),
                    context: "Set.difference".to_owned(),
                });
            };
            let out: BTreeMap<_, _> = a
                .iter()
                .filter(|(k, _)| !b.contains_key(*k))
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect();
            Ok(Val::Dict(Arc::new(out)))
        }
        _ => Err(ScriptError::UndefinedSymbol {
            name: format!("Set.{func}"),
        }),
    }
}

fn call_json(func: &str, args: &[Val]) -> Result<Val, ScriptError> {
    match func {
        "parse" => {
            expect_arity("Json.parse", args, 1)?;
            let raw = args[0].as_str("Json.parse")?;
            match serde_json::from_str::<serde_json::Value>(raw) {
                Ok(v) => Ok(Val::ok(Val::from_script_value(&ScriptValue::from_json(&v)))),
                Err(e) => Ok(Val::err(Val::str(e.to_string()))),
            }
        }
        "stringify" | "to_str" => {
            expect_arity("Json.stringify", args, 1)?;
            let sv = args[0].to_script_value()?;
            Ok(Val::str(sv.to_json().to_string()))
        }
        _ => Err(ScriptError::UndefinedSymbol {
            name: format!("Json.{func}"),
        }),
    }
}

fn call_regex(func: &str, args: &[Val]) -> Result<Val, ScriptError> {
    match func {
        "is_match" => {
            expect_arity("Regex.is_match", args, 2)?;
            let pat = args[0].as_str("Regex.is_match pattern")?;
            let text = args[1].as_str("Regex.is_match text")?;
            let re = Regex::new(pat).map_err(|e| ScriptError::HostError {
                module: "Regex".to_owned(),
                function: "is_match".to_owned(),
                message: e.to_string(),
            })?;
            Ok(Val::Bool(re.is_match(text)))
        }
        "replace_all" => {
            expect_arity("Regex.replace_all", args, 3)?;
            let pat = args[0].as_str("Regex.replace_all pattern")?;
            let text = args[1].as_str("Regex.replace_all text")?;
            let rep = args[2].as_str("Regex.replace_all replacement")?;
            let re = Regex::new(pat).map_err(|e| ScriptError::HostError {
                module: "Regex".to_owned(),
                function: "replace_all".to_owned(),
                message: e.to_string(),
            })?;
            Ok(Val::str(re.replace_all(text, rep).into_owned()))
        }
        _ => Err(ScriptError::UndefinedSymbol {
            name: format!("Regex.{func}"),
        }),
    }
}

fn call_result(eval: &mut Evaluator<'_>, func: &str, args: &[Val]) -> Result<Val, ScriptError> {
    match func {
        "with_default" => {
            expect_arity("Result.with_default", args, 2)?;
            match &args[0] {
                Val::Tag { name, payload }
                    if matches!(name.as_ref(), "Ok" | "Some") && payload.len() == 1 =>
                {
                    Ok(payload[0].clone())
                }
                _ => Ok(args[1].clone()),
            }
        }
        "is_ok" => {
            expect_arity("Result.is_ok", args, 1)?;
            Ok(Val::Bool(matches!(
                &args[0],
                Val::Tag { name, .. } if name.as_ref() == "Ok"
            )))
        }
        "is_err" => {
            expect_arity("Result.is_err", args, 1)?;
            Ok(Val::Bool(matches!(
                &args[0],
                Val::Tag { name, .. } if name.as_ref() == "Err"
            )))
        }
        "map_ok" | "map" => {
            expect_arity("Result.map_ok", args, 2)?;
            match &args[0] {
                Val::Tag { name, payload } if name.as_ref() == "Ok" && payload.len() == 1 => {
                    let mapped = eval.apply_value(&args[1], &[payload[0].clone()])?;
                    Ok(Val::ok(mapped))
                }
                other => Ok(other.clone()),
            }
        }
        "try" | "and_then" => {
            expect_arity("Result.and_then", args, 2)?;
            match &args[0] {
                Val::Tag { name, payload } if name.as_ref() == "Ok" && payload.len() == 1 => {
                    eval.apply_value(&args[1], &[payload[0].clone()])
                }
                other => Ok(other.clone()),
            }
        }
        "map_err" => {
            expect_arity("Result.map_err", args, 2)?;
            match &args[0] {
                Val::Tag { name, payload } if name.as_ref() == "Err" && payload.len() == 1 => {
                    let mapped = eval.apply_value(&args[1], &[payload[0].clone()])?;
                    Ok(Val::err(mapped))
                }
                other => Ok(other.clone()),
            }
        }
        "or_else" | "recover" => {
            expect_arity("Result.or_else", args, 2)?;
            match &args[0] {
                Val::Tag { name, payload } if name.as_ref() == "Err" && payload.len() == 1 => {
                    eval.apply_value(&args[1], &[payload[0].clone()])
                }
                other => Ok(other.clone()),
            }
        }
        "tap" => {
            expect_arity("Result.tap", args, 2)?;
            if let Val::Tag { name, payload } = &args[0]
                && name.as_ref() == "Ok"
                && payload.len() == 1
            {
                let _ = eval.apply_value(&args[1], &[payload[0].clone()])?;
            }
            Ok(args[0].clone())
        }
        "tap_err" => {
            expect_arity("Result.tap_err", args, 2)?;
            if let Val::Tag { name, payload } = &args[0]
                && name.as_ref() == "Err"
                && payload.len() == 1
            {
                let _ = eval.apply_value(&args[1], &[payload[0].clone()])?;
            }
            Ok(args[0].clone())
        }
        "ensure" => {
            expect_arity("Result.ensure", args, 3)?;
            match &args[0] {
                Val::Tag { name, payload } if name.as_ref() == "Ok" && payload.len() == 1 => {
                    let ok = eval
                        .apply_value(&args[1], &[payload[0].clone()])?
                        .as_bool("Result.ensure")?;
                    if ok {
                        Ok(args[0].clone())
                    } else {
                        Ok(Val::err(args[2].clone()))
                    }
                }
                other => Ok(other.clone()),
            }
        }
        "all" => {
            expect_arity("Result.all", args, 1)?;
            let items = args[0].as_list("Result.all")?;
            let mut oks = Vec::with_capacity(items.len());
            let mut errs = Vec::new();
            for item in items {
                match item {
                    Val::Tag { name, payload } if name.as_ref() == "Ok" && payload.len() == 1 => {
                        oks.push(payload[0].clone());
                    }
                    Val::Tag { name, payload } if name.as_ref() == "Err" && payload.len() == 1 => {
                        errs.push(payload[0].clone());
                    }
                    other => oks.push(other.clone()),
                }
            }
            if errs.is_empty() {
                Ok(Val::ok(Val::list(oks)))
            } else {
                Ok(Val::err(Val::list(errs)))
            }
        }
        "ok" => {
            expect_arity("Result.ok", args, 1)?;
            Ok(Val::ok(args[0].clone()))
        }
        "err" => {
            expect_arity("Result.err", args, 1)?;
            Ok(Val::err(args[0].clone()))
        }
        _ => Err(ScriptError::UndefinedSymbol {
            name: format!("Result.{func}"),
        }),
    }
}

fn call_bool(func: &str, args: &[Val]) -> Result<Val, ScriptError> {
    match func {
        "not" => {
            expect_arity("Bool.not", args, 1)?;
            Ok(Val::Bool(!args[0].as_bool("Bool.not")?))
        }
        "to_str" => {
            expect_arity("Bool.to_str", args, 1)?;
            Ok(Val::str(if args[0].as_bool("Bool.to_str")? {
                "True"
            } else {
                "False"
            }))
        }
        _ => Err(ScriptError::UndefinedSymbol {
            name: format!("Bool.{func}"),
        }),
    }
}
