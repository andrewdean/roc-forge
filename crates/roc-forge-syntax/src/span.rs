use std::fmt;

/// Byte offset in a source file.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
pub struct BytePos(pub u32);

/// Half-open byte span `[start, end)` in a source file.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct Span {
    pub start: BytePos,
    pub end: BytePos,
}

impl Span {
    pub const fn new(start: u32, end: u32) -> Self {
        Self {
            start: BytePos(start),
            end: BytePos(end),
        }
    }

    #[must_use]
    pub const fn merge(self, other: Self) -> Self {
        let start = if self.start.0 < other.start.0 {
            self.start
        } else {
            other.start
        };
        let end = if self.end.0 > other.end.0 {
            self.end
        } else {
            other.end
        };
        Self { start, end }
    }

    /// Compute 1-based `(line, col)` for the start of this span.
    pub fn line_col(self, source: &str) -> (usize, usize) {
        let offset = (self.start.0 as usize).min(source.len());
        let prefix = &source[..offset];
        let line = prefix.bytes().filter(|&b| b == b'\n').count() + 1;
        let col = prefix
            .rfind('\n')
            .map_or(offset + 1, |nl| offset.saturating_sub(nl));
        (line, col)
    }

    /// Formats a Rust-style multi-line source diagnostic with numbered context lines and carets.
    pub fn format_diagnostic(
        self,
        filename: &str,
        source: &str,
        severity: &str,
        message: &str,
    ) -> String {
        use std::fmt::Write as _;

        let (line_num, col_num) = self.line_col(source);
        let lines: Vec<&str> = source.lines().collect();
        let line_idx = line_num.saturating_sub(1);
        let gutter_width = (line_num + 1).to_string().len().max(2);
        let pad = " ".repeat(gutter_width);

        let mut out = String::new();
        let _ = writeln!(out, "{severity}: {message}");
        let _ = writeln!(out, "{pad}--> {filename}:{line_num}:{col_num}");

        if let Some(src_line) = lines.get(line_idx) {
            let _ = writeln!(out, "{pad} |");
            if line_idx > 0
                && let Some(prev_line) = lines.get(line_idx - 1)
            {
                let _ = writeln!(out, "{:>gutter_width$} | {prev_line}", line_num - 1);
            }
            let _ = writeln!(out, "{line_num:>gutter_width$} | {src_line}");

            let span_len = usize::try_from(self.end.0.saturating_sub(self.start.0))
                .unwrap_or(1)
                .max(1);
            let max_underline = src_line
                .len()
                .saturating_sub(col_num.saturating_sub(1))
                .max(1);
            let carets = "^".repeat(span_len.min(max_underline).max(1));
            let caret_pad = " ".repeat(col_num.saturating_sub(1));
            let _ = writeln!(out, "{pad} | {caret_pad}{carets} {message}");

            if let Some(next_line) = lines.get(line_idx + 1) {
                let _ = writeln!(out, "{:>gutter_width$} | {next_line}", line_num + 1);
            }
            let _ = write!(out, "{pad} |");
        } else {
            let _ = write!(out, "{pad} | (end of file)");
        }
        out
    }
}

/// A syntax node paired with its source span.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Spanned<T> {
    pub node: T,
    pub span: Span,
}

impl<T> Spanned<T> {
    pub const fn new(node: T, span: Span) -> Self {
        Self { node, span }
    }

    pub fn map<U>(self, f: impl FnOnce(T) -> U) -> Spanned<U> {
        Spanned {
            node: f(self.node),
            span: self.span,
        }
    }
}

/// Syntax error with span and human-readable message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SyntaxError {
    pub message: String,
    pub span: Span,
}

impl SyntaxError {
    pub fn new(message: impl Into<String>, span: Span) -> Self {
        Self {
            message: message.into(),
            span,
        }
    }

    pub fn format_with_source(&self, filename: &str, source: &str) -> String {
        self.span
            .format_diagnostic(filename, source, "syntax error", &self.message)
    }
}

impl fmt::Display for SyntaxError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "syntax error at bytes {}..{}: {}",
            self.span.start.0, self.span.end.0, self.message
        )
    }
}

impl std::error::Error for SyntaxError {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn format_diagnostic_renders_multiline_rust_style_snippet_and_carets() {
        let src = "x = 1\nbad_token = ???\nz = 3\n";
        let start = u32::try_from(src.find("???").expect("marker")).expect("u32");
        let err = SyntaxError::new("unexpected token `???`", Span::new(start, start + 3));
        let rendered = err.format_with_source("Demo.roc", src);
        assert!(rendered.contains("syntax error: unexpected token `???`"), "{rendered}");
        assert!(rendered.contains("--> Demo.roc:2:13"), "{rendered}");
        assert!(rendered.contains("1 | x = 1"), "{rendered}");
        assert!(rendered.contains("2 | bad_token = ???"), "{rendered}");
        assert!(rendered.contains("^^^ unexpected token `???`"), "{rendered}");
        assert!(rendered.contains("3 | z = 3"), "{rendered}");
    }
}
