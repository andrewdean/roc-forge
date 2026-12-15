# Pure Roc 0.1.0 Apache DataFusion EXPLAIN plan analyzer & formatter.

ExplainPlan :: {}.{
    PlanTab : [Both, Logical, Physical]

    PlanSummary : {
        physical_ops : U64,
        has_filter_pushdown : Bool,
        has_column_pruning : Bool,
    }

    is_ident_byte : U8 -> Bool
    is_ident_byte = |b|
        (b >= 65 and b <= 90) or (b >= 97 and b <= 122) or (b >= 48 and b <= 57) or b == 95

    count_exec_ops : Str -> U64
    count_exec_ops = |physical| {
        bytes = physical.to_utf8()
        len = bytes.len()
        var $count = 0.U64
        var $i = 0.U64
        while $i < len {
            b = match bytes.get($i) {
                Ok(c) => c
                Err(_) => 0.U8
            }
            if b >= 65 and b <= 90 {
                var $j = $i + 1
                while $j < len {
                    c = match bytes.get($j) {
                        Ok(x) => x
                        Err(_) => 0.U8
                    }
                    if is_ident_byte(c) {
                        $j = $j + 1
                    } else {
                        break
                    }
                }
                word = Str.from_utf8_lossy(bytes.sublist({ start: $i, len: $j - $i }))
                if word.ends_with("Exec") {
                    $count = $count + 1
                }
                $i = $j
            } else {
                $i = $i + 1
            }
        }
        $count
    }

    analyze : Str, Str -> PlanSummary
    analyze = |logical, physical| {
        combined = "${physical}\n${logical}"
        {
            physical_ops: count_exec_ops(physical),
            has_filter_pushdown:
                combined.contains("FilterExec")
                    or combined.contains("Filter:")
                    or combined.contains("predicate="),
            has_column_pruning:
                combined.contains("ParquetExec")
                    or combined.contains("projection="),
        }
    }

    summary_badge : PlanSummary -> Str
    summary_badge = |s| {
        var $tags = ["${s.physical_ops.to_str()} physical ops"]
        if s.has_filter_pushdown {
            $tags = $tags.append("Filter/RLS Pushdown")
        }
        if s.has_column_pruning {
            $tags = $tags.append("Column Pruning")
        }
        Str.join_with($tags, " · ")
    }

    format_text : PlanTab, Str, Str -> Str
    format_text = |tab, logical, physical| match tab {
        Logical =>
            if logical.is_empty() {
                "(no logical plan)"
            } else {
                "=== LOGICAL PLAN ===\n${logical}"
            }
        Physical =>
            if physical.is_empty() {
                "(no physical plan)"
            } else {
                "=== PHYSICAL PLAN ===\n${physical}"
            }
        Both => {
            var $parts = []
            if !logical.is_empty() {
                $parts = $parts.append("=== LOGICAL PLAN ===\n${logical}")
            }
            if !physical.is_empty() {
                $parts = $parts.append("=== PHYSICAL PLAN ===\n${physical}")
            }
            if $parts.is_empty() {
                "(no plan returned)"
            } else {
                Str.join_with($parts, "\n\n")
            }
        }
    }
}

expect {
    logical = "Projection: trades.symbol\n  Filter: trades.venue = Utf8(\"IEX\")"
    physical = "ProjectionExec: expr=[symbol@0]\n  FilterExec: predicate=venue@1 = IEX\n    ParquetExec: file_groups={1 group}, projection=[symbol, venue]"
    s = ExplainPlan.analyze(logical, physical)
    s.physical_ops == 3
        and s.has_filter_pushdown
        and s.has_column_pruning
        and ExplainPlan.summary_badge(s) == "3 physical ops · Filter/RLS Pushdown · Column Pruning"
}

expect ExplainPlan.format_text(Logical, "TableScan: trades", "ParquetExec") == "=== LOGICAL PLAN ===\nTableScan: trades"
expect ExplainPlan.format_text(Both, "", "") == "(no plan returned)"
