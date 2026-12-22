pub mod ast;
pub mod lexer;
pub mod parser;
pub mod span;
pub mod token;

pub use ast::ModuleFile;
pub use parser::{
    DocComment, LossyParseResult, extract_doc_comments, parse_expr_str, parse_module,
    parse_module_lossy,
};
pub use span::{BytePos, LineIndex, LspPosition, LspRange, Span, Spanned, SyntaxError};

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ast::{Expr, TopLevelItem};

    #[test]
    fn parses_roc_010_type_module_with_blocks_loops_and_expects() {
        let src = r#"
import pf.Query
import Domain/Grid

Trade :: {}.{
    Side : [AllSides, Buy, Sell]
    State : { side : Side, count : U64 }

    parse_side : Str -> Try(Side, [UnknownFilter(Str)])
    parse_side = |raw| match raw.trim() {
        "all" => Ok(AllSides)
        "BUY" => Ok(Buy)
        "SELL" => Ok(Sell)
        other => Err(UnknownFilter(other))
    }

    sum_up : List(U64) -> U64
    sum_up = |xs| {
        var $total = 0.U64
        for x in xs {
            $total = $total + x
        }
        $total
    }
}

expect Trade.parse_side("BUY") == Ok(Buy)
expect Trade.sum_up([1, 2, 3]) == 6
"#;
        let file = parse_module(src).expect("should parse valid Roc 0.1.0");
        assert_eq!(file.imports.len(), 2);
        assert_eq!(file.items.len(), 3);
        assert!(matches!(file.items[0].node, TopLevelItem::TypeModule(_)));
        assert!(matches!(file.items[1].node, TopLevelItem::Expect(_)));
        assert!(matches!(file.items[2].node, TopLevelItem::Expect(_)));
    }

    #[test]
    fn parses_string_interpolation_and_record_update() {
        let expr = parse_expr_str(r#""hello ${user.name}!""#).expect("interp");
        assert!(matches!(expr.node, Expr::String(parts) if parts.len() == 3));

        let upd = parse_expr_str("{ ..state, active: True, count }").expect("record update");
        assert!(matches!(
            upd.node,
            Expr::Record {
                spread: Some(_),
                ref fields
            } if fields.len() == 2
        ));
    }

    #[test]
    fn parses_nominal_wrap_unwrap_and_try_operator() {
        let src = r"
Wire := [].{
    Writer :: List(U8).{
        u8 : Wire.Writer, U8 -> Wire.Writer
        u8 = |Writer.(buf), n| Writer.(buf.append(n))
    }
    read_pair : List(U8) -> Try((U8, U8), [Ended])
    read_pair = |xs| {
        a = xs.get(0)?
        b = xs.get(1)?
        Ok((a, b))
    }
}
";
        let file = parse_module(src).expect("should parse Wire-style module");
        assert_eq!(file.items.len(), 1);
    }

    #[test]
    fn parses_list_as_negative_patterns_pipes_multiline_strings_and_sci_floats() {
        let src = r#"
Demo :: {}.{
    sci : F64
    sci = 1.5e-6 + 2e+3

    doc : Str
    doc = """
SELECT *
FROM trades
"""

    classify : List(I64) -> Str
    classify = |xs| match xs {
        [] => "empty"
        [-1] => "neg-one"
        [first, .. as rest] as whole => "head=${first.to_str()},len=${whole.len().to_str()},rest=${rest.len().to_str()}"
        [.. as init, last] => "last=${last.to_str()},init=${init.len().to_str()}"
    }

    piped : Str -> Str
    piped = |s|
        s
        |> Str.trim
        |> Str.concat("!")
}
"#;
        let file = parse_module(src).expect("should parse new Roc 0.1.0 syntax");
        assert_eq!(file.items.len(), 1);
    }

    #[test]
    fn lossy_parser_recovers_after_syntax_error_and_extracts_doc_comments_and_utf16_positions() {
        let src = "## Adds two numbers.\nadd = |a, b| a + b\n\nbad = ???\n\n## Multiplies emoji 🎉 length.\nmul = |x, y| x * y\n";
        let res = parse_module_lossy(src);
        assert!(!res.errors.is_empty(), "should capture syntax error on bad line");
        assert!(
            res.module.items.len() >= 2,
            "should recover valid declarations around bad line, got {}",
            res.module.items.len()
        );
        assert_eq!(res.doc_comments.len(), 2);
        assert!(res.doc_comments[0].text.contains("Adds two numbers."));

        // Emoji 🎉 takes 4 UTF-8 bytes and 2 UTF-16 code units.
        let emoji_line = src.find("length").expect("marker");
        let pos = res.line_index.position(src, BytePos(u32::try_from(emoji_line).expect("u32")));
        let roundtrip = res.line_index.byte_pos(src, pos);
        assert_eq!(roundtrip.0 as usize, emoji_line);
    }
}
