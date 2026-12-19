use crate::span::{Span, SyntaxError};
use crate::token::{NumSuffix, RawStringPart, Token, TokenKind};

/// Scan Roc 0.1.0 source code into a token stream (preserving newlines for statement separation).
pub fn lex(source: &str) -> Result<Vec<Token>, SyntaxError> {
    Scanner::new(source).scan_all()
}

struct Scanner<'a> {
    src: &'a str,
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> Scanner<'a> {
    const fn new(src: &'a str) -> Self {
        Self {
            src,
            bytes: src.as_bytes(),
            pos: 0,
        }
    }

    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.pos).copied()
    }

    fn peek_at(&self, offset: usize) -> Option<u8> {
        self.bytes.get(self.pos + offset).copied()
    }

    fn bump(&mut self) -> Option<u8> {
        let b = self.peek()?;
        self.pos += 1;
        Some(b)
    }

    fn span_from(&self, start: usize) -> Span {
        Span::new(
            u32::try_from(start).unwrap_or(u32::MAX),
            u32::try_from(self.pos).unwrap_or(u32::MAX),
        )
    }

    fn scan_all(&mut self) -> Result<Vec<Token>, SyntaxError> {
        let mut tokens = Vec::new();
        while let Some(b) = self.peek() {
            match b {
                b' ' | b'\t' | b'\r' => {
                    self.pos += 1;
                }
                b'\n' => {
                    let start = self.pos;
                    self.pos += 1;
                    // Coalesce consecutive newlines.
                    if !matches!(tokens.last().map(|t: &Token| &t.kind), Some(TokenKind::Newline)) {
                        tokens.push(Token::new(TokenKind::Newline, self.span_from(start)));
                    }
                }
                b'#' => {
                    // Line comment (including doc comments `##`).
                    while let Some(c) = self.peek() {
                        if c == b'\n' {
                            break;
                        }
                        self.pos += 1;
                    }
                }
                b'"' => {
                    tokens.push(self.scan_string()?);
                }
                b'$' => {
                    tokens.push(self.scan_var_ident()?);
                }
                b'0'..=b'9' => {
                    tokens.push(self.scan_number());
                }
                b'a'..=b'z' | b'_' => {
                    tokens.push(self.scan_lower_or_keyword());
                }
                b'A'..=b'Z' => {
                    tokens.push(self.scan_upper_ident());
                }
                _ => {
                    tokens.push(self.scan_punct()?);
                }
            }
        }
        let end = u32::try_from(self.pos).unwrap_or(u32::MAX);
        tokens.push(Token::new(TokenKind::Eof, Span::new(end, end)));
        Ok(tokens)
    }

    fn scan_var_ident(&mut self) -> Result<Token, SyntaxError> {
        let start = self.pos;
        self.pos += 1; // skip '$'
        let name_start = self.pos;
        while let Some(b) = self.peek() {
            if is_ident_continue(b) {
                self.pos += 1;
            } else {
                break;
            }
        }
        if self.pos == name_start {
            return Err(SyntaxError::new(
                "expected identifier after `$`",
                self.span_from(start),
            ));
        }
        let name = self.src[name_start..self.pos].to_string();
        Ok(Token::new(TokenKind::VarIdent(name), self.span_from(start)))
    }

    fn scan_lower_or_keyword(&mut self) -> Token {
        let start = self.pos;
        while let Some(b) = self.peek() {
            if is_ident_continue(b) {
                self.pos += 1;
            } else {
                break;
            }
        }
        let text = &self.src[start..self.pos];
        // Support Roc 0.1.0 effectful identifier suffix `!` (e.g. `main!`, `var!`, `read_utf8!`)
        // without colliding with `!=` or keywords like `var`.
        let kind = if text != "_" && self.peek() == Some(b'!') && self.peek_at(1) != Some(b'=') {
            self.pos += 1;
            TokenKind::LowerIdent(self.src[start..self.pos].to_string())
        } else {
            match text {
                "_" => TokenKind::Underscore,
                "import" => TokenKind::KwImport,
                "app" => TokenKind::KwApp,
                "platform" => TokenKind::KwPlatform,
                "module" => TokenKind::KwModule,
                "if" => TokenKind::KwIf,
                "else" => TokenKind::KwElse,
                "match" => TokenKind::KwMatch,
                "var" => TokenKind::KwVar,
                "for" => TokenKind::KwFor,
                "in" => TokenKind::KwIn,
                "while" => TokenKind::KwWhile,
                "break" => TokenKind::KwBreak,
                "return" => TokenKind::KwReturn,
                "expect" => TokenKind::KwExpect,
                "and" => TokenKind::KwAnd,
                "or" => TokenKind::KwOr,
                "as" => TokenKind::KwAs,
                "exposing" => TokenKind::KwExposing,
                "requires" => TokenKind::KwRequires,
                "exposes" => TokenKind::KwExposes,
                "packages" => TokenKind::KwPackages,
                "provides" => TokenKind::KwProvides,
                "targets" => TokenKind::KwTargets,
                "where" => TokenKind::KwWhere,
                _ => TokenKind::LowerIdent(text.to_string()),
            }
        };
        Token::new(kind, self.span_from(start))
    }

    fn scan_upper_ident(&mut self) -> Token {
        let start = self.pos;
        while let Some(b) = self.peek() {
            if is_ident_continue(b) {
                self.pos += 1;
            } else {
                break;
            }
        }
        let text = self.src[start..self.pos].to_string();
        Token::new(TokenKind::UpperIdent(text), self.span_from(start))
    }

    fn scan_number(&mut self) -> Token {
        let start = self.pos;
        if self.peek() == Some(b'0') && matches!(self.peek_at(1), Some(b'x' | b'X' | b'b' | b'B'))
        {
            self.pos += 2;
            while let Some(b) = self.peek() {
                if b.is_ascii_hexdigit() || b == b'_' {
                    self.pos += 1;
                } else {
                    break;
                }
            }
            let raw = self.src[start..self.pos].replace('_', "");
            let suffix = self.try_scan_num_suffix();
            return Token::new(TokenKind::Int { raw, suffix }, self.span_from(start));
        }

        while let Some(b) = self.peek() {
            if b.is_ascii_digit() || b == b'_' {
                self.pos += 1;
            } else {
                break;
            }
        }

        let mut is_float = false;
        if self.peek() == Some(b'.') && matches!(self.peek_at(1), Some(b'0'..=b'9')) {
            is_float = true;
            self.pos += 1;
            while let Some(b) = self.peek() {
                if b.is_ascii_digit() || b == b'_' {
                    self.pos += 1;
                } else {
                    break;
                }
            }
        }

        // Scientific notation exponent: `1e-6`, `1.5e+10`, `2E4`
        if matches!(self.peek(), Some(b'e' | b'E')) {
            let exp_offset = if matches!(self.peek_at(1), Some(b'+' | b'-')) {
                2
            } else {
                1
            };
            if matches!(self.peek_at(exp_offset), Some(b'0'..=b'9')) {
                is_float = true;
                self.pos += exp_offset;
                while let Some(b) = self.peek() {
                    if b.is_ascii_digit() || b == b'_' {
                        self.pos += 1;
                    } else {
                        break;
                    }
                }
            }
        }

        let raw = self.src[start..self.pos].replace('_', "");
        let suffix = self.try_scan_num_suffix();
        let kind = if is_float || matches!(suffix, Some(NumSuffix::F32 | NumSuffix::F64 | NumSuffix::Dec)) {
            TokenKind::Float { raw, suffix }
        } else {
            TokenKind::Int { raw, suffix }
        };
        Token::new(kind, self.span_from(start))
    }

    /// Parse Roc 0.1.0 dot-suffix on numeric literals, e.g. `0.U64`, `30.U8`, `1.5.F64`.
    fn try_scan_num_suffix(&mut self) -> Option<NumSuffix> {
        if self.peek() != Some(b'.') {
            return None;
        }
        let after_dot = self.pos + 1;
        let first = self.bytes.get(after_dot).copied()?;
        if !first.is_ascii_uppercase() {
            return None;
        }
        let mut end = after_dot + 1;
        while let Some(&b) = self.bytes.get(end) {
            if b.is_ascii_alphanumeric() {
                end += 1;
            } else {
                break;
            }
        }
        let candidate = &self.src[after_dot..end];
        let suffix = NumSuffix::parse(candidate)?;
        self.pos = end;
        Some(suffix)
    }

    fn scan_string(&mut self) -> Result<Token, SyntaxError> {
        if self.peek() == Some(b'"')
            && self.peek_at(1) == Some(b'"')
            && self.peek_at(2) == Some(b'"')
        {
            return self.scan_multiline_string();
        }
        let start = self.pos;
        self.pos += 1; // opening '"'

        let mut parts: Vec<RawStringPart> = Vec::new();
        let mut buf = String::new();

        while let Some(b) = self.peek() {
            match b {
                b'"' => {
                    self.pos += 1;
                    if !buf.is_empty() || parts.is_empty() {
                        parts.push(RawStringPart::Literal(buf));
                    }
                    return Ok(Token::new(TokenKind::StringLit(parts), self.span_from(start)));
                }
                b'\\' => {
                    self.pos += 1;
                    let esc = self.bump().ok_or_else(|| {
                        SyntaxError::new("unterminated escape sequence", self.span_from(start))
                    })?;
                    match esc {
                        b'n' => buf.push('\n'),
                        b'r' => buf.push('\r'),
                        b't' => buf.push('\t'),
                        b'\\' => buf.push('\\'),
                        b'"' => buf.push('"'),
                        b'\'' => buf.push('\''),
                        b'$' => buf.push('$'),
                        b'u' => {
                            let ch = self.scan_unicode_escape(start)?;
                            buf.push(ch);
                        }
                        other => {
                            return Err(SyntaxError::new(
                                format!("unsupported string escape `\\{}`", other as char),
                                self.span_from(start),
                            ));
                        }
                    }
                }
                b'$' if self.peek_at(1) == Some(b'{') => {
                    if !buf.is_empty() {
                        parts.push(RawStringPart::Literal(std::mem::take(&mut buf)));
                    }
                    self.pos += 2; // skip "${"
                    let expr_start = self.pos;
                    let mut depth = 1usize;
                    let mut in_str = false;
                    while let Some(c) = self.peek() {
                        if in_str {
                            if c == b'\\' {
                                self.pos += 2;
                                continue;
                            }
                            if c == b'"' {
                                in_str = false;
                            }
                            self.pos += 1;
                            continue;
                        }
                        match c {
                            b'"' => {
                                in_str = true;
                                self.pos += 1;
                            }
                            b'{' => {
                                depth += 1;
                                self.pos += 1;
                            }
                            b'}' => {
                                depth -= 1;
                                if depth == 0 {
                                    let expr_src = self.src[expr_start..self.pos].to_string();
                                    let expr_span = Span::new(
                                        u32::try_from(expr_start).unwrap_or(u32::MAX),
                                        u32::try_from(self.pos).unwrap_or(u32::MAX),
                                    );
                                    self.pos += 1; // skip '}'
                                    parts.push(RawStringPart::Interp(expr_src, expr_span));
                                    break;
                                }
                                self.pos += 1;
                            }
                            _ => {
                                self.pos += 1;
                            }
                        }
                    }
                    if depth != 0 {
                        return Err(SyntaxError::new(
                            "unterminated `${...}` string interpolation",
                            self.span_from(start),
                        ));
                    }
                }
                _ => {
                    let ch = self.src[self.pos..].chars().next().ok_or_else(|| {
                        SyntaxError::new("invalid UTF-8 in string", self.span_from(start))
                    })?;
                    buf.push(ch);
                    self.pos += ch.len_utf8();
                }
            }
        }

        Err(SyntaxError::new(
            "unterminated string literal",
            self.span_from(start),
        ))
    }

    fn scan_multiline_string(&mut self) -> Result<Token, SyntaxError> {
        let start = self.pos;
        self.pos += 3; // opening `"""`
        // Strip a single newline immediately after opening `"""`.
        if self.peek() == Some(b'\r') {
            self.pos += 1;
        }
        if self.peek() == Some(b'\n') {
            self.pos += 1;
        }

        let mut parts: Vec<RawStringPart> = Vec::new();
        let mut buf = String::new();

        while let Some(b) = self.peek() {
            if b == b'"' && self.peek_at(1) == Some(b'"') && self.peek_at(2) == Some(b'"') {
                self.pos += 3;
                if !buf.is_empty() || parts.is_empty() {
                    parts.push(RawStringPart::Literal(buf));
                }
                return Ok(Token::new(
                    TokenKind::StringLit(parts),
                    self.span_from(start),
                ));
            }
            match b {
                b'\\' => {
                    self.pos += 1;
                    let esc = self.bump().ok_or_else(|| {
                        SyntaxError::new("unterminated escape sequence", self.span_from(start))
                    })?;
                    match esc {
                        b'n' => buf.push('\n'),
                        b'r' => buf.push('\r'),
                        b't' => buf.push('\t'),
                        b'\\' => buf.push('\\'),
                        b'"' => buf.push('"'),
                        b'\'' => buf.push('\''),
                        b'$' => buf.push('$'),
                        b'u' => {
                            let ch = self.scan_unicode_escape(start)?;
                            buf.push(ch);
                        }
                        other => {
                            return Err(SyntaxError::new(
                                format!("unsupported string escape `\\{}`", other as char),
                                self.span_from(start),
                            ));
                        }
                    }
                }
                b'$' if self.peek_at(1) == Some(b'{') => {
                    if !buf.is_empty() {
                        parts.push(RawStringPart::Literal(std::mem::take(&mut buf)));
                    }
                    self.pos += 2;
                    let expr_start = self.pos;
                    let mut depth = 1usize;
                    let mut in_str = false;
                    while let Some(c) = self.peek() {
                        if in_str {
                            if c == b'\\' {
                                self.pos += 2;
                                continue;
                            }
                            if c == b'"' {
                                in_str = false;
                            }
                            self.pos += 1;
                            continue;
                        }
                        match c {
                            b'"' => {
                                in_str = true;
                                self.pos += 1;
                            }
                            b'{' => {
                                depth += 1;
                                self.pos += 1;
                            }
                            b'}' => {
                                depth -= 1;
                                if depth == 0 {
                                    let expr_src = self.src[expr_start..self.pos].to_string();
                                    let expr_span = Span::new(
                                        u32::try_from(expr_start).unwrap_or(u32::MAX),
                                        u32::try_from(self.pos).unwrap_or(u32::MAX),
                                    );
                                    self.pos += 1;
                                    parts.push(RawStringPart::Interp(expr_src, expr_span));
                                    break;
                                }
                                self.pos += 1;
                            }
                            _ => {
                                self.pos += 1;
                            }
                        }
                    }
                    if depth != 0 {
                        return Err(SyntaxError::new(
                            "unterminated `${...}` string interpolation",
                            self.span_from(start),
                        ));
                    }
                }
                _ => {
                    let ch = self.src[self.pos..].chars().next().ok_or_else(|| {
                        SyntaxError::new("invalid UTF-8 in string", self.span_from(start))
                    })?;
                    buf.push(ch);
                    self.pos += ch.len_utf8();
                }
            }
        }

        Err(SyntaxError::new(
            "unterminated multiline string literal",
            self.span_from(start),
        ))
    }

    fn scan_unicode_escape(&mut self, str_start: usize) -> Result<char, SyntaxError> {
        if self.bump() != Some(b'(') {
            return Err(SyntaxError::new(
                "expected `(` after `\\u` escape",
                self.span_from(str_start),
            ));
        }
        let hex_start = self.pos;
        while let Some(b) = self.peek() {
            if b == b')' {
                break;
            }
            self.pos += 1;
        }
        let hex = &self.src[hex_start..self.pos];
        if self.bump() != Some(b')') {
            return Err(SyntaxError::new(
                "unterminated `\\u(...)` escape",
                self.span_from(str_start),
            ));
        }
        let code = u32::from_str_radix(hex, 16).map_err(|_| {
            SyntaxError::new(
                format!("invalid unicode codepoint `{hex}`"),
                self.span_from(str_start),
            )
        })?;
        char::from_u32(code).ok_or_else(|| {
            SyntaxError::new(
                format!("invalid unicode scalar `{hex}`"),
                self.span_from(str_start),
            )
        })
    }

    fn scan_punct(&mut self) -> Result<Token, SyntaxError> {
        let start = self.pos;
        let b = self.bump().expect("checked in scan_all");
        let kind = match b {
            b'(' => TokenKind::LParen,
            b')' => TokenKind::RParen,
            b'[' => TokenKind::LBracket,
            b']' => TokenKind::RBracket,
            b'{' => TokenKind::LBrace,
            b'}' => TokenKind::RBrace,
            b',' => TokenKind::Comma,
            b'|' => {
                if self.peek() == Some(b'>') {
                    self.pos += 1;
                    TokenKind::PipeGt
                } else if self.peek() == Some(b'?') && self.peek_at(1) == Some(b'>') {
                    self.pos += 2;
                    TokenKind::PipeTryGt
                } else {
                    TokenKind::Pipe
                }
            }
            b'+' => TokenKind::Plus,
            b'*' => TokenKind::Star,
            b'%' => TokenKind::Percent,
            b'?' => TokenKind::Question,
            b':' => match self.peek() {
                Some(b':') => {
                    self.pos += 1;
                    TokenKind::ColonColon
                }
                Some(b'=') => {
                    self.pos += 1;
                    TokenKind::ColonEq
                }
                _ => TokenKind::Colon,
            },
            b'.' => {
                if self.peek() == Some(b'.') {
                    self.pos += 1;
                    TokenKind::DotDot
                } else {
                    TokenKind::Dot
                }
            }
            b'-' => {
                if self.peek() == Some(b'>') {
                    self.pos += 1;
                    TokenKind::Arrow
                } else {
                    TokenKind::Minus
                }
            }
            b'=' => match self.peek() {
                Some(b'=') => {
                    self.pos += 1;
                    TokenKind::EqEq
                }
                Some(b'>') => {
                    self.pos += 1;
                    TokenKind::FatArrow
                }
                _ => TokenKind::Eq,
            },
            b'!' => {
                if self.peek() == Some(b'=') {
                    self.pos += 1;
                    TokenKind::BangEq
                } else {
                    TokenKind::Bang
                }
            }
            b'<' => {
                if self.peek() == Some(b'=') {
                    self.pos += 1;
                    TokenKind::LtEq
                } else {
                    TokenKind::Lt
                }
            }
            b'>' => {
                if self.peek() == Some(b'=') {
                    self.pos += 1;
                    TokenKind::GtEq
                } else {
                    TokenKind::Gt
                }
            }
            b'/' => {
                if self.peek() == Some(b'/') {
                    self.pos += 1;
                    TokenKind::SlashSlash
                } else {
                    TokenKind::Slash
                }
            }
            other => {
                return Err(SyntaxError::new(
                    format!("unexpected character `{}`", other as char),
                    self.span_from(start),
                ));
            }
        };
        Ok(Token::new(kind, self.span_from(start)))
    }
}

const fn is_ident_continue(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}
