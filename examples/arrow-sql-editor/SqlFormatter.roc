# Pure Roc 0.1.0 string/comment/parenthesis-safe SQL tokenizer & formatter.
# Faithfully ports `formatSqlQuery` from `static/arrow-sql-editor.js` into pure Roc 0.1.0.

SqlFormatter :: {}.{
    TokKind : [Word, Lit, Comment, Punct, Other]
    Token : { kind : TokKind, text : Str }

    is_ws : U8 -> Bool
    is_ws = |b| b == 32 or b == 9 or b == 10 or b == 13

    is_alpha : U8 -> Bool
    is_alpha = |b| (b >= 65 and b <= 90) or (b >= 97 and b <= 122) or b == 95

    is_digit : U8 -> Bool
    is_digit = |b| b >= 48 and b <= 57

    is_word_cont : U8 -> Bool
    is_word_cont = |b| is_alpha(b) or is_digit(b) or b == 36

    ascii_upper : Str -> Str
    ascii_upper = |s| {
        var $out = []
        for b in s.to_utf8() {
            if b >= 97 and b <= 122 {
                $out = $out.append(b - 32)
            } else {
                $out = $out.append(b)
            }
        }
        Str.from_utf8_lossy($out)
    }

    slice_str : List(U8), U64, U64 -> Str
    slice_str = |bytes, start, end|
        if end <= start {
            ""
        } else {
            Str.from_utf8_lossy(bytes.sublist({ start, len: end - start }))
        }

    byte_at : List(U8), U64 -> U8
    byte_at = |bytes, idx| match bytes.get(idx) {
        Ok(b) => b
        Err(_) => 0.U8
    }

    tokenize : Str -> List(Token)
    tokenize = |raw| {
        bytes = raw.trim().to_utf8()
        len = bytes.len()
        var $tokens = []
        var $i = 0.U64

        while $i < len {
            ch = byte_at(bytes, $i)
            if is_ws(ch) {
                while $i < len and is_ws(byte_at(bytes, $i)) {
                    $i = $i + 1
                }
            } else if ch == 39 or ch == 34 {
                # Single-quoted string or double-quoted identifier with doubled-quote escape
                var $j = $i + 1
                while $j < len {
                    if byte_at(bytes, $j) == ch {
                        if $j + 1 < len and byte_at(bytes, $j + 1) == ch {
                            $j = $j + 2
                        } else {
                            $j = $j + 1
                            break
                        }
                    } else {
                        $j = $j + 1
                    }
                }
                $tokens = $tokens.append({ kind: Lit, text: slice_str(bytes, $i, $j) })
                $i = $j
            } else if ch == 45 and $i + 1 < len and byte_at(bytes, $i + 1) == 45 {
                # `--` line comment
                var $j = $i + 2
                while $j < len and byte_at(bytes, $j) != 10 {
                    $j = $j + 1
                }
                $tokens = $tokens.append({ kind: Comment, text: slice_str(bytes, $i, $j) })
                $i = $j
            } else if ch == 47 and $i + 1 < len and byte_at(bytes, $i + 1) == 42 {
                # `/* ... */` block comment
                var $j = $i + 2
                while $j < len {
                    if byte_at(bytes, $j) == 42 and $j + 1 < len and byte_at(bytes, $j + 1) == 47 {
                        $j = $j + 2
                        break
                    }
                    $j = $j + 1
                }
                $tokens = $tokens.append({ kind: Comment, text: slice_str(bytes, $i, $j) })
                $i = $j
            } else if ch == 40 or ch == 41 or ch == 44 {
                # `(`, `)`, `,`
                $tokens = $tokens.append({ kind: Punct, text: slice_str(bytes, $i, $i + 1) })
                $i = $i + 1
            } else if is_alpha(ch) {
                var $j = $i + 1
                while $j < len and is_word_cont(byte_at(bytes, $j)) {
                    $j = $j + 1
                }
                $tokens = $tokens.append({ kind: Word, text: slice_str(bytes, $i, $j) })
                $i = $j
            } else if is_digit(ch) {
                var $j = $i + 1
                while $j < len and is_digit(byte_at(bytes, $j)) {
                    $j = $j + 1
                }
                $tokens = $tokens.append({ kind: Lit, text: slice_str(bytes, $i, $j) })
                $i = $j
            } else {
                $tokens = $tokens.append({ kind: Other, text: slice_str(bytes, $i, $i + 1) })
                $i = $i + 1
            }
        }
        $tokens
    }

    is_clause_1 : Str -> Bool
    is_clause_1 = |w| match w {
        "SELECT" | "FROM" | "WHERE" | "HAVING" | "LIMIT" | "OFFSET" | "JOIN" | "UNION"
        | "INTERSECT" | "EXCEPT" => True
        _ => False
    }

    is_clause_2 : Str -> Bool
    is_clause_2 = |w| match w {
        "GROUP BY" | "ORDER BY" | "INNER JOIN" | "LEFT JOIN" | "RIGHT JOIN" | "FULL JOIN"
        | "CROSS JOIN" | "UNION ALL" => True
        _ => False
    }

    is_clause_3 : Str -> Bool
    is_clause_3 = |w| match w {
        "LEFT OUTER JOIN" | "RIGHT OUTER JOIN" | "FULL OUTER JOIN" => True
        _ => False
    }

    trim_end_spaces : Str -> Str
    trim_end_spaces = |s| {
        bytes = s.to_utf8()
        var $end = bytes.len()
        while $end > 0 and is_ws(byte_at(bytes, $end - 1)) {
            $end = $end - 1
        }
        slice_str(bytes, 0, $end)
    }

    ends_with_call_char : Str -> Bool
    ends_with_call_char = |s| {
        bytes = s.to_utf8()
        if bytes.is_empty() {
            True
        } else {
            last = byte_at(bytes, bytes.len() - 1)
            is_alpha(last) or (last >= 48 and last <= 57) or last == 40
        }
    }

    tok_upper_at : List(Token), U64 -> Str
    tok_upper_at = |toks, idx| match toks.get(idx) {
        Ok(t) => if t.kind == Word { ascii_upper(t.text) } else { "" }
        Err(_) => ""
    }

    format_sql : Str -> Str
    format_sql = |raw| {
        toks = tokenize(raw)
        if toks.is_empty() {
            ""
        } else {
            var $lines = []
            var $cur = ""
            var $depth = 0.U64
            var $in_select = False
            var $idx = 0.U64
            len = toks.len()

            while $idx < len {
                tok = match toks.get($idx) {
                    Ok(t) => t
                    Err(_) => break
                }
                u0 = if tok.kind == Word { ascii_upper(tok.text) } else { "" }
                u1 = tok_upper_at(toks, $idx + 1)
                u2 = tok_upper_at(toks, $idx + 2)

                var $handled = False
                if $depth == 0 and tok.kind == Word {
                    tri = "${u0} ${u1} ${u2}"
                    bi = "${u0} ${u1}"
                    if is_clause_3(tri) {
                        trimmed = trim_end_spaces($cur)
                        if !trimmed.trim().is_empty() { $lines = $lines.append(trimmed) }
                        $in_select = False
                        $cur = tri
                        $idx = $idx + 3
                        $handled = True
                    } else if is_clause_2(bi) {
                        trimmed = trim_end_spaces($cur)
                        if !trimmed.trim().is_empty() { $lines = $lines.append(trimmed) }
                        $in_select = False
                        $cur = bi
                        $idx = $idx + 2
                        $handled = True
                    } else if is_clause_1(u0) {
                        trimmed = trim_end_spaces($cur)
                        if !trimmed.trim().is_empty() { $lines = $lines.append(trimmed) }
                        $in_select = u0 == "SELECT"
                        $cur = u0
                        $idx = $idx + 1
                        $handled = True
                    } else if u0 == "AND" or u0 == "OR" {
                        trimmed = trim_end_spaces($cur)
                        if !trimmed.trim().is_empty() { $lines = $lines.append(trimmed) }
                        $cur = "  ${u0}"
                        $idx = $idx + 1
                        $handled = True
                    }
                }

                if !$handled {
                    if tok.text == "(" {
                        prefix = if ends_with_call_char($cur) { "(" } else { " (" }
                        $cur = "${$cur}${prefix}"
                        $depth = $depth + 1
                    } else if tok.text == ")" {
                        $depth = if $depth > 0 { $depth - 1 } else { 0.U64 }
                        $cur = "${$cur})"
                    } else if tok.text == "," {
                        $cur = "${$cur},"
                        if $depth == 0 and $in_select {
                            trimmed = trim_end_spaces($cur)
                            if !trimmed.trim().is_empty() { $lines = $lines.append(trimmed) }
                            $cur = "  "
                        }
                    } else if tok.text == "." {
                        $cur = "${$cur}."
                    } else {
                        prev_is_dot = match toks.get($idx - 1) {
                            Ok(prev) => $idx > 0 and prev.text == "."
                            Err(_) => False
                        }
                        needs_space =
                            !$cur.is_empty()
                                and !$cur.ends_with(" ")
                                and !$cur.ends_with("(")
                                and !$cur.ends_with(".")
                                and !prev_is_dot
                        $cur = if needs_space { "${$cur} ${tok.text}" } else { "${$cur}${tok.text}" }
                    }
                    $idx = $idx + 1
                }
            }

            final_line = trim_end_spaces($cur)
            if !final_line.trim().is_empty() {
                $lines = $lines.append(final_line)
            }
            Str.join_with($lines, "\n")
        }
    }
}

expect SqlFormatter.format_sql("") == ""

expect {
    formatted = SqlFormatter.format_sql("select v.name, count(*) as n from trades t left outer join venues v on t.venue = v.venue where t.side = 'BUY' and t.qty > 100 group by v.name order by n desc limit 10")
    formatted.contains("SELECT v.name,\n  count(*) as n\nFROM trades t\nLEFT OUTER JOIN venues v on t.venue = v.venue\nWHERE t.side = 'BUY'\n  AND t.qty > 100\nGROUP BY v.name\nORDER BY n desc\nLIMIT 10")
}

expect {
    # Preserves quoted string containing SQL keywords and doubled quotes
    formatted = SqlFormatter.format_sql("SELECT 'from ''where'' select', SUM(a + b) FROM t")
    formatted == "SELECT 'from ''where'' select',\n  SUM(a + b)\nFROM t"
}
