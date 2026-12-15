//! Stateful interactive REPL session (usable from `roc-forge repl` CLI or a wasm32 browser playground).

use std::collections::BTreeMap;

use roc_forge_hir::{Int64Mode, ProjectConfig};
use roc_forge_script::{
    CapabilityProfile, EvalBudget, HostRegistry, ScriptContext, ScriptError, ScriptPipeline,
    ScriptValue,
};

use crate::eval::Evaluator;

/// Stateful Roc 0.1.0 REPL session accumulating definitions across lines.
#[derive(Debug, Clone)]
pub struct ReplSession {
    definitions: Vec<String>,
    budget: EvalBudget,
    profile: CapabilityProfile,
    history: Vec<String>,
}

impl ReplSession {
    /// Creates a new pure REPL session.
    pub fn new(budget: EvalBudget, profile: CapabilityProfile) -> Self {
        Self {
            definitions: Vec::new(),
            budget,
            profile,
            history: Vec::new(),
        }
    }

    /// Resets all accumulated session definitions.
    pub fn reset(&mut self) {
        self.definitions.clear();
    }

    /// Updates the evaluation budget.
    pub fn set_budget(&mut self, budget: EvalBudget) {
        self.budget = budget;
    }

    /// Returns accumulated definition lines.
    pub fn definitions(&self) -> &[String] {
        &self.definitions
    }

    /// Evaluates one REPL input (either a binding `name = expr` or an expression `expr`).
    pub fn eval_line(
        &mut self,
        input: &str,
        host: &HostRegistry,
        ctx: &ScriptContext,
    ) -> Result<ScriptValue, ScriptError> {
        let trimmed = input.trim();
        if trimmed.is_empty() {
            return Ok(ScriptValue::Unit);
        }
        self.history.push(trimmed.to_owned());

        // Detect top-level binding (`ident = expr`, avoiding `==`, `!=`, `<=`, `>=`).
        if let Some((lhs, _rhs)) = split_top_level_binding(trimmed) {
            let mut candidate = self.definitions.clone();
            // Replace previous binding of the same name so re-definitions don't collide.
            candidate.retain(|line| {
                split_top_level_binding(line).is_none_or(|(existing, _)| existing != lhs)
            });
            candidate.push(trimmed.to_owned());
            let source = build_repl_module(&candidate, "()");
            let pipeline = ScriptPipeline::from_source("Repl", source)
                .verify(&ProjectConfig::default(), Int64Mode::Number)?
                .authorize(self.profile.clone())?;
            let mut eval = Evaluator::new(host, ctx, self.budget);
            let env = eval.load_module(&pipeline)?;
            let value = match env.get(lhs) {
                Some(crate::env::Val::Closure(_)) => ScriptValue::str(format!("<fn {lhs}>")),
                Some(val) => val.to_script_value()?,
                None => ScriptValue::Unit,
            };
            self.definitions = candidate;
            return Ok(value);
        }

        let source = build_repl_module(&self.definitions, trimmed);
        let pipeline = ScriptPipeline::from_source("Repl", source)
            .verify(&ProjectConfig::default(), Int64Mode::Number)?
            .authorize(self.profile.clone())?;
        let mut eval = Evaluator::new(host, ctx, self.budget);
        let env = eval.load_module(&pipeline)?;
        let out = eval.call_function(&env, "__repl_eval", &[ScriptValue::Unit])?;
        Ok(out.value)
    }

    /// Lists currently defined names as a JSON-friendly map of name -> source line.
    pub fn defined_symbols(&self) -> BTreeMap<String, String> {
        let mut out = BTreeMap::new();
        for def in &self.definitions {
            if let Some((lhs, _)) = split_top_level_binding(def) {
                out.insert(lhs.to_owned(), def.clone());
            }
        }
        out
    }
}

fn build_repl_module(defs: &[String], expr: &str) -> String {
    let mut src = String::from("module [__repl_eval]\n\n");
    for d in defs {
        src.push_str(d);
        src.push('\n');
    }
    src.push_str("\n__repl_eval = |_| ");
    src.push_str(expr);
    src.push('\n');
    src
}

fn split_top_level_binding(line: &str) -> Option<(&str, &str)> {
    let eq_idx = line.find('=')?;
    let bytes = line.as_bytes();
    if bytes.get(eq_idx + 1) == Some(&b'=') {
        return None;
    }
    if eq_idx > 0 && matches!(bytes[eq_idx - 1], b'!' | b'<' | b'>' | b'=') {
        return None;
    }
    let lhs = line[..eq_idx].trim();
    if lhs.is_empty()
        || !lhs
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '!')
        || !lhs
            .chars()
            .next()
            .is_some_and(|c| c.is_ascii_lowercase() || c == '_')
    {
        return None;
    }
    Some((lhs, line[eq_idx + 1..].trim()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn repl_accumulates_bindings_and_evaluates_expressions() {
        let mut repl = ReplSession::new(EvalBudget::cli_default(), CapabilityProfile::Pure);
        let host = HostRegistry::empty();
        let ctx = ScriptContext::default();

        assert_eq!(repl.eval_line("x = 21", &host, &ctx).unwrap(), ScriptValue::I64(21));
        assert_eq!(
            repl.eval_line("x * 2", &host, &ctx).unwrap(),
            ScriptValue::I64(42)
        );
        assert_eq!(
            repl.eval_line("double = |n| n * 2", &host, &ctx).unwrap(),
            ScriptValue::str("<fn double>")
        );
        assert_eq!(
            repl.eval_line("double(21)", &host, &ctx).unwrap(),
            ScriptValue::I64(42)
        );
        assert_eq!(
            repl.eval_line("x = 100", &host, &ctx).unwrap(),
            ScriptValue::I64(100)
        );
        assert_eq!(
            repl.eval_line("double(x)", &host, &ctx).unwrap(),
            ScriptValue::I64(200)
        );
    }
}
