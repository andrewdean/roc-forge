//! Complete Roc 0.1.0 pattern matcher for `match`, `let`, `for`, and lambda parameters.

use std::collections::BTreeMap;

use roc_forge_syntax::ast::{ListRest, Pattern};
use roc_forge_syntax::span::Spanned;

use crate::env::Val;

/// Attempts to match `pat` against `val`, returning newly bound variable names on success.
pub fn match_pattern(pat: &Spanned<Pattern>, val: &Val) -> Option<BTreeMap<String, Val>> {
    let mut bindings = BTreeMap::new();
    if match_into(&pat.node, val, &mut bindings) {
        Some(bindings)
    } else {
        None
    }
}

fn match_into(pat: &Pattern, val: &Val, out: &mut BTreeMap<String, Val>) -> bool {
    match pat {
        Pattern::Wildcard => true,
        Pattern::Ident(name) => {
            if name != "_" {
                out.insert(name.clone(), val.clone());
            }
            true
        }
        Pattern::Unit => matches!(val, Val::Unit)
            || matches!(val, Val::Record(m) if m.is_empty())
            || matches!(val, Val::Tuple(xs) if xs.is_empty()),
        Pattern::Int(raw) => {
            let cleaned = raw.replace('_', "");
            if let Ok(expected) = cleaned.parse::<i64>() {
                match val {
                    Val::I64(actual) => *actual == expected,
                    Val::U64(actual) => i64::try_from(*actual).is_ok_and(|x| x == expected),
                    _ => false,
                }
            } else {
                false
            }
        }
        Pattern::String(expected) => matches!(val, Val::Str(actual) if actual.as_ref() == expected),
        Pattern::Bool(expected) => matches!(val, Val::Bool(actual) if actual == expected),
        Pattern::Tag {
            name, args, ..
        } => {
            // Unwrap nominal values transparently if matching an inner tag union.
            let target = match val {
                Val::Nominal { inner, .. } => inner.as_ref(),
                other => other,
            };
            match target {
                Val::Tag {
                    name: actual_name,
                    payload,
                } if actual_name.as_ref() == name.as_str() => {
                    if args.len() != payload.len() {
                        // Allow 1-arg pattern matching a multi-element tuple payload if needed.
                        if args.len() == 1 && payload.len() > 1 {
                            return match_into(&args[0].node, &Val::Tuple(payload.clone()), out);
                        }
                        return false;
                    }
                    args.iter()
                        .zip(payload.iter())
                        .all(|(p, v)| match_into(&p.node, v, out))
                }
                // Match `True`/`False` if parsed as Tag in patterns.
                Val::Bool(true) if name == "True" && args.is_empty() => true,
                Val::Bool(false) if name == "False" && args.is_empty() => true,
                _ => false,
            }
        }
        Pattern::NominalUnwrap { path, inner } => {
            let expected_name = path.last().map(String::as_str).unwrap_or_default();
            match val {
                Val::Nominal {
                    type_name,
                    inner: inner_val,
                } if type_name.as_ref() == expected_name => {
                    match_into(&inner.node, inner_val.as_ref(), out)
                }
                other => match_into(&inner.node, other, out),
            }
        }
        Pattern::Tuple(pats) => match val {
            Val::Tuple(vals) if vals.len() == pats.len() => pats
                .iter()
                .zip(vals.iter())
                .all(|(p, v)| match_into(&p.node, v, out)),
            _ => false,
        },
        Pattern::Record(fields) => {
            let target = match val {
                Val::Nominal { inner, .. } => inner.as_ref(),
                other => other,
            };
            let Val::Record(map) = target else {
                return false;
            };
            for field in fields {
                let Some(field_val) = map.get(field.name.as_str()) else {
                    return false;
                };
                match &field.pattern {
                    Some(sub_pat) => {
                        if !match_into(&sub_pat.node, field_val, out) {
                            return false;
                        }
                    }
                    None => {
                        out.insert(field.name.clone(), field_val.clone());
                    }
                }
            }
            true
        }
        Pattern::List {
            before,
            rest,
            after,
        } => {
            let Val::List(items) = val else {
                return false;
            };
            let min_len = before.len() + after.len();
            if rest.is_none() && items.len() != min_len {
                return false;
            }
            if items.len() < min_len {
                return false;
            }
            for (p, v) in before.iter().zip(items.iter()) {
                if !match_into(&p.node, v, out) {
                    return false;
                }
            }
            let tail_start = items.len() - after.len();
            if let Some(ListRest::Named(rest_name)) = rest {
                let mid = items[before.len()..tail_start].to_vec();
                out.insert(rest_name.clone(), Val::list(mid));
            }
            for (p, v) in after.iter().zip(items[tail_start..].iter()) {
                if !match_into(&p.node, v, out) {
                    return false;
                }
            }
            true
        }
        Pattern::As { pattern, name } => {
            if match_into(&pattern.node, val, out) {
                out.insert(name.clone(), val.clone());
                true
            } else {
                false
            }
        }
        Pattern::Or(alts) => {
            for alt in alts {
                let mut branch_bindings = BTreeMap::new();
                if match_into(&alt.node, val, &mut branch_bindings) {
                    out.extend(branch_bindings);
                    return true;
                }
            }
            false
        }
    }
}
