use crate::ast::{
    BinaryOp, Block, Expr, FileHeader, ImportDecl, ImportPath, ListRest, MatchArm, ModuleFile,
    NominalKind, Pattern, RecordFieldExpr, RecordPatternField, RecordTypeField, Stmt, StringPart,
    TagVariant, TopLevelItem, TypeAliasDecl, TypeExpr, TypeModuleDecl, UnaryOp,
};
use crate::lexer::lex;
use crate::span::{LineIndex, Span, Spanned, SyntaxError};
use crate::token::{RawStringPart, Token, TokenKind};

/// Extracted contiguous `#` / `##` documentation comment block preceding a declaration.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DocComment {
    pub span: Span,
    /// Zero-based line number of the final comment line in the block.
    pub end_line: u32,
    pub text: String,
}

/// Output of error-recovering parsing used by IDE/LSP tooling.
#[derive(Debug, Clone)]
pub struct LossyParseResult {
    pub module: ModuleFile,
    pub errors: Vec<SyntaxError>,
    pub doc_comments: Vec<DocComment>,
    pub line_index: LineIndex,
}

/// Extracts contiguous `#` / `##` comment blocks from `source` for LSP hover docs.
#[must_use]
pub fn extract_doc_comments(source: &str) -> Vec<DocComment> {
    let mut out = Vec::new();
    let mut block_start: Option<u32> = None;
    let mut block_end: u32 = 0;
    let mut block_end_line: u32 = 0;
    let mut lines_buf: Vec<String> = Vec::new();

    let mut offset = 0usize;
    for (line_idx, raw_line) in source.split_inclusive('\n').enumerate() {
        let trimmed = raw_line.trim_start();
        if let Some(after_hash) = trimmed.strip_prefix('#') {
            let cleaned = after_hash
                .strip_prefix('#')
                .unwrap_or(after_hash)
                .trim_end_matches(['\r', '\n'])
                .strip_prefix(' ')
                .unwrap_or_else(|| {
                    after_hash
                        .strip_prefix('#')
                        .unwrap_or(after_hash)
                        .trim_end_matches(['\r', '\n'])
                });
            if block_start.is_none() {
                block_start = Some(u32::try_from(offset).unwrap_or(u32::MAX));
            }
            block_end = u32::try_from(offset + raw_line.len()).unwrap_or(u32::MAX);
            block_end_line = u32::try_from(line_idx).unwrap_or(u32::MAX);
            lines_buf.push(cleaned.to_owned());
        } else if let Some(start) = block_start.take() {
            out.push(DocComment {
                span: Span::new(start, block_end),
                end_line: block_end_line,
                text: lines_buf.join("\n"),
            });
            lines_buf.clear();
        }
        offset += raw_line.len();
    }
    if let Some(start) = block_start {
        out.push(DocComment {
            span: Span::new(start, block_end),
            end_line: block_end_line,
            text: lines_buf.join("\n"),
        });
    }
    out
}

/// Error-recovering Roc 0.1.0 parser returning a best-effort [`ModuleFile`], all collected
/// [`SyntaxError`]s, extracted [`DocComment`]s, and a UTF-16 [`LineIndex`].
#[must_use]
pub fn parse_module_lossy(source: &str) -> LossyParseResult {
    let line_index = LineIndex::new(source);
    let doc_comments = extract_doc_comments(source);

    let (tokens, mut errors) = match lex(source) {
        Ok(toks) => (toks, Vec::new()),
        Err(lex_err) => {
            // Recover prefix up to the failing line so earlier declarations remain hoverable.
            let err_pos = (lex_err.span.start.0 as usize).min(source.len());
            let prefix_end = source[..err_pos].rfind('\n').unwrap_or(0);
            let prefix_toks = if prefix_end > 0 {
                lex(&source[..prefix_end]).unwrap_or_else(|_| {
                    vec![Token {
                        kind: TokenKind::Eof,
                        span: Span::new(0, 0),
                    }]
                })
            } else {
                vec![Token {
                    kind: TokenKind::Eof,
                    span: Span::new(0, 0),
                }]
            };
            (prefix_toks, vec![lex_err])
        }
    };

    let mut parser = Parser::new(tokens);
    let module = parser.parse_module_file_lossy(&mut errors);

    LossyParseResult {
        module,
        errors,
        doc_comments,
        line_index,
    }
}

/// Parse a Roc 0.1.0 source file into a syntax tree.
pub fn parse_module(source: &str) -> Result<ModuleFile, SyntaxError> {
    let tokens = lex(source)?;
    Parser::new(tokens).parse_module_file()
}

/// Parse a standalone Roc 0.1.0 expression (used for string interpolations and tests).
pub fn parse_expr_str(source: &str) -> Result<Spanned<Expr>, SyntaxError> {
    let tokens = lex(source)?;
    let mut parser = Parser::new(tokens);
    parser.skip_newlines();
    let expr = parser.parse_expr()?;
    parser.skip_newlines();
    if !parser.is_eof() {
        return Err(parser.error_here("unexpected trailing tokens in expression"));
    }
    Ok(expr)
}

struct Parser {
    tokens: Vec<Token>,
    pos: usize,
}

impl Parser {
    const fn new(tokens: Vec<Token>) -> Self {
        Self { tokens, pos: 0 }
    }

    fn peek(&self) -> &Token {
        self.tokens
            .get(self.pos)
            .unwrap_or_else(|| self.tokens.last().expect("token stream ends with Eof"))
    }

    fn peek_kind(&self) -> &TokenKind {
        &self.peek().kind
    }

    fn peek_non_nl(&self, mut n: usize) -> &Token {
        let mut idx = self.pos;
        while idx < self.tokens.len() {
            if matches!(self.tokens[idx].kind, TokenKind::Newline) {
                idx += 1;
                continue;
            }
            if n == 0 {
                return &self.tokens[idx];
            }
            n -= 1;
            idx += 1;
        }
        self.tokens.last().expect("token stream ends with Eof")
    }

    fn peek_at(&self, offset: usize) -> &Token {
        self.tokens
            .get(self.pos + offset)
            .unwrap_or_else(|| self.tokens.last().expect("token stream ends with Eof"))
    }

    fn is_eof(&self) -> bool {
        matches!(self.peek_kind(), TokenKind::Eof)
    }

    fn bump(&mut self) -> Token {
        let tok = self.peek().clone();
        if !matches!(tok.kind, TokenKind::Eof) {
            self.pos += 1;
        }
        tok
    }

    fn skip_newlines(&mut self) {
        while matches!(self.peek_kind(), TokenKind::Newline) {
            self.pos += 1;
        }
    }

    fn error_here(&self, message: impl Into<String>) -> SyntaxError {
        SyntaxError::new(message, self.peek().span)
    }

    fn expect(&mut self, expected: &TokenKind, label: &str) -> Result<Span, SyntaxError> {
        if self.peek_kind() == expected {
            Ok(self.bump().span)
        } else {
            Err(self.error_here(format!("expected {label}, found {:?}", self.peek_kind())))
        }
    }

    fn parse_module_file(&mut self) -> Result<ModuleFile, SyntaxError> {
        self.skip_newlines();
        let header = match self.peek_kind() {
            TokenKind::KwApp => Some(self.parse_app_header()?),
            TokenKind::KwPlatform => Some(self.parse_platform_header()?),
            TokenKind::KwModule => Some(self.parse_module_header()?),
            _ => None,
        };

        let mut imports = Vec::new();
        let mut items = Vec::new();

        loop {
            self.skip_newlines();
            if self.is_eof() {
                break;
            }
            if matches!(self.peek_kind(), TokenKind::KwImport) {
                imports.push(self.parse_import()?);
            } else {
                items.push(self.parse_top_level_item()?);
            }
        }

        Ok(ModuleFile {
            header,
            imports,
            items,
        })
    }

    fn synchronize_top_level(&mut self) {
        let mut depth: usize = 0;
        if !self.is_eof() {
            self.bump();
        }
        while !self.is_eof() {
            match self.peek_kind() {
                TokenKind::LBrace | TokenKind::LParen | TokenKind::LBracket => {
                    depth += 1;
                    self.bump();
                }
                TokenKind::RBrace | TokenKind::RParen | TokenKind::RBracket => {
                    depth = depth.saturating_sub(1);
                    self.bump();
                }
                TokenKind::Newline if depth == 0 => {
                    self.skip_newlines();
                    break;
                }
                _ => {
                    self.bump();
                }
            }
        }
    }

    fn parse_module_file_lossy(&mut self, errors: &mut Vec<SyntaxError>) -> ModuleFile {
        self.skip_newlines();
        let header = match self.peek_kind() {
            TokenKind::KwApp => match self.parse_app_header() {
                Ok(h) => Some(h),
                Err(e) => {
                    errors.push(e);
                    self.synchronize_top_level();
                    None
                }
            },
            TokenKind::KwPlatform => match self.parse_platform_header() {
                Ok(h) => Some(h),
                Err(e) => {
                    errors.push(e);
                    self.synchronize_top_level();
                    None
                }
            },
            TokenKind::KwModule => match self.parse_module_header() {
                Ok(h) => Some(h),
                Err(e) => {
                    errors.push(e);
                    self.synchronize_top_level();
                    None
                }
            },
            _ => None,
        };

        let mut imports = Vec::new();
        let mut items = Vec::new();
        let mut guard = 0usize;

        loop {
            self.skip_newlines();
            if self.is_eof() || guard > 10_000 {
                break;
            }
            guard += 1;
            let before_pos = self.pos;
            if matches!(self.peek_kind(), TokenKind::KwImport) {
                match self.parse_import() {
                    Ok(imp) => imports.push(imp),
                    Err(e) => {
                        errors.push(e);
                        self.synchronize_top_level();
                    }
                }
            } else {
                match self.parse_top_level_item() {
                    Ok(item) => items.push(item),
                    Err(e) => {
                        errors.push(e);
                        self.synchronize_top_level();
                    }
                }
            }
            if self.pos == before_pos {
                self.bump();
            }
        }

        ModuleFile {
            header,
            imports,
            items,
        }
    }

    fn parse_app_header(&mut self) -> Result<FileHeader, SyntaxError> {
        self.bump(); // `app`
        self.skip_newlines();
        let provides = self.parse_ident_bracket_list()?;
        self.skip_newlines();
        if matches!(self.peek_kind(), TokenKind::LBrace) {
            self.skip_balanced(&TokenKind::LBrace, &TokenKind::RBrace)?;
        }
        Ok(FileHeader::App { provides })
    }

    fn parse_module_header(&mut self) -> Result<FileHeader, SyntaxError> {
        self.bump(); // `module`
        self.skip_newlines();
        let exposes = self.parse_ident_bracket_list()?;
        Ok(FileHeader::Module { exposes })
    }

    fn parse_platform_header(&mut self) -> Result<FileHeader, SyntaxError> {
        self.bump(); // `platform`
        self.skip_newlines();
        let name = match self.bump().kind {
            TokenKind::StringLit(parts) => parts
                .into_iter()
                .filter_map(|p| match p {
                    RawStringPart::Literal(s) => Some(s),
                    RawStringPart::Interp(..) => None,
                })
                .collect(),
            other => {
                return Err(self.error_here(format!(
                    "expected platform name string, found {other:?}"
                )));
            }
        };
        let mut exposes = Vec::new();
        loop {
            self.skip_newlines();
            match self.peek_kind() {
                TokenKind::KwRequires | TokenKind::KwPackages | TokenKind::KwProvides => {
                    self.bump();
                    self.skip_newlines();
                    if matches!(self.peek_kind(), TokenKind::LBrace) {
                        self.skip_balanced(&TokenKind::LBrace, &TokenKind::RBrace)?;
                    }
                }
                TokenKind::KwExposes => {
                    self.bump();
                    self.skip_newlines();
                    exposes = self.parse_ident_bracket_list()?;
                }
                TokenKind::KwTargets => {
                    self.bump();
                    self.skip_newlines();
                    if matches!(self.peek_kind(), TokenKind::Colon) {
                        self.bump();
                        self.skip_newlines();
                    }
                    if matches!(self.peek_kind(), TokenKind::LBrace) {
                        self.skip_balanced(&TokenKind::LBrace, &TokenKind::RBrace)?;
                    }
                }
                _ => break,
            }
        }
        Ok(FileHeader::Platform { name, exposes })
    }

    fn skip_balanced(&mut self, open: &TokenKind, close: &TokenKind) -> Result<(), SyntaxError> {
        self.expect(open, "opening delimiter")?;
        let mut depth = 1usize;
        while depth > 0 {
            if self.is_eof() {
                return Err(self.error_here("unterminated delimited block"));
            }
            let tok = self.bump();
            if &tok.kind == open {
                depth += 1;
            } else if &tok.kind == close {
                depth -= 1;
            }
        }
        Ok(())
    }

    fn parse_ident_bracket_list(&mut self) -> Result<Vec<String>, SyntaxError> {
        self.expect(&TokenKind::LBracket, "`[`")?;
        let mut names = Vec::new();
        loop {
            self.skip_newlines();
            if matches!(self.peek_kind(), TokenKind::RBracket) {
                self.bump();
                break;
            }
            let tok = self.bump();
            let name = match tok.kind {
                TokenKind::LowerIdent(s) | TokenKind::UpperIdent(s) => s,
                other => {
                    return Err(SyntaxError::new(
                        format!("expected identifier in list, found {other:?}"),
                        tok.span,
                    ));
                }
            };
            names.push(name);
            self.skip_newlines();
            if matches!(self.peek_kind(), TokenKind::Comma) {
                self.bump();
            }
        }
        Ok(names)
    }

    fn parse_import(&mut self) -> Result<Spanned<ImportDecl>, SyntaxError> {
        let start = self.bump().span; // `import`
        let first = self.bump();
        let (path, mut end) = match first.kind {
            TokenKind::LowerIdent(package) => {
                self.expect(&TokenKind::Dot, "`.` after package alias")?;
                let mod_tok = self.bump();
                let TokenKind::UpperIdent(module) = mod_tok.kind else {
                    return Err(SyntaxError::new(
                        "expected module name after package `.`",
                        mod_tok.span,
                    ));
                };
                (ImportPath::Package { package, module }, mod_tok.span)
            }
            TokenKind::UpperIdent(head) => {
                let mut segments = vec![head];
                let mut last_span = first.span;
                while matches!(self.peek_kind(), TokenKind::Slash | TokenKind::Dot) {
                    self.bump();
                    let seg_tok = self.bump();
                    let TokenKind::UpperIdent(seg) = seg_tok.kind else {
                        return Err(SyntaxError::new(
                            "expected module segment name",
                            seg_tok.span,
                        ));
                    };
                    last_span = seg_tok.span;
                    segments.push(seg);
                }
                (ImportPath::Local { segments }, last_span)
            }
            other => {
                return Err(SyntaxError::new(
                    format!("expected import path, found {other:?}"),
                    first.span,
                ));
            }
        };

        let alias = if matches!(self.peek_kind(), TokenKind::KwAs) {
            self.bump();
            let alias_tok = self.bump();
            let TokenKind::UpperIdent(name) = alias_tok.kind else {
                return Err(SyntaxError::new(
                    "expected uppercase module alias after `as`",
                    alias_tok.span,
                ));
            };
            end = alias_tok.span;
            Some(name)
        } else {
            None
        };

        let exposing = if matches!(self.peek_kind(), TokenKind::KwExposing) {
            self.bump();
            let list = self.parse_ident_bracket_list()?;
            end = self.tokens[self.pos.saturating_sub(1)].span;
            list
        } else {
            Vec::new()
        };

        Ok(Spanned::new(
            ImportDecl {
                path,
                alias,
                exposing,
            },
            start.merge(end),
        ))
    }

    fn parse_top_level_item(&mut self) -> Result<Spanned<TopLevelItem>, SyntaxError> {
        self.skip_newlines();
        let start = self.peek().span;
        match self.peek_kind().clone() {
            TokenKind::KwExpect => {
                self.bump();
                self.skip_newlines();
                let expr = self.parse_expr()?;
                let span = start.merge(expr.span);
                Ok(Spanned::new(TopLevelItem::Expect(expr), span))
            }
            TokenKind::UpperIdent(name) => {
                self.bump();
                let type_params = self.parse_optional_type_params();
                match self.peek_kind() {
                    TokenKind::ColonColon | TokenKind::ColonEq => {
                        let kind = if matches!(self.bump().kind, TokenKind::ColonColon) {
                            NominalKind::Nominal
                        } else {
                            NominalKind::Opaque
                        };
                        self.skip_newlines();
                        let backing = self.parse_type_expr()?;
                        let mut end = backing.span;
                        let mut members = Vec::new();
                        if matches!(self.peek_kind(), TokenKind::Dot)
                            && matches!(self.peek_at(1).kind, TokenKind::LBrace)
                        {
                            self.bump(); // `.`
                            self.bump(); // `{`
                            loop {
                                self.skip_newlines();
                                if matches!(self.peek_kind(), TokenKind::RBrace) {
                                    end = self.bump().span;
                                    break;
                                }
                                if self.is_eof() {
                                    return Err(self.error_here(
                                        "unterminated `.{ ... }` associated items block",
                                    ));
                                }
                                members.push(self.parse_top_level_item()?);
                            }
                        }
                        Ok(Spanned::new(
                            TopLevelItem::TypeModule(TypeModuleDecl {
                                name,
                                type_params,
                                kind,
                                backing,
                                members,
                            }),
                            start.merge(end),
                        ))
                    }
                    TokenKind::Colon => {
                        self.bump();
                        self.skip_newlines();
                        let ty = self.parse_type_expr()?;
                        let span = start.merge(ty.span);
                        Ok(Spanned::new(
                            TopLevelItem::TypeAlias(TypeAliasDecl {
                                name,
                                type_params,
                                ty,
                            }),
                            span,
                        ))
                    }
                    other => Err(self.error_here(format!(
                        "expected `:`, `::`, or `:=` after type name `{name}`, found {other:?}"
                    ))),
                }
            }
            TokenKind::LowerIdent(name) => {
                self.bump();
                match self.peek_kind() {
                    TokenKind::Colon => {
                        self.bump();
                        self.skip_newlines();
                        let ty = self.parse_type_expr()?;
                        // Skip optional `where [...]` clause on annotations.
                        if matches!(self.peek_non_nl(0).kind, TokenKind::KwWhere) {
                            self.skip_newlines();
                            self.bump();
                            self.skip_newlines();
                            if matches!(self.peek_kind(), TokenKind::LBracket) {
                                self.skip_balanced(&TokenKind::LBracket, &TokenKind::RBracket)?;
                            }
                        }
                        let span = start.merge(ty.span);
                        Ok(Spanned::new(TopLevelItem::TypeAnnotation { name, ty }, span))
                    }
                    TokenKind::Eq => {
                        self.bump();
                        self.skip_newlines();
                        let value = self.parse_expr()?;
                        let span = start.merge(value.span);
                        Ok(Spanned::new(TopLevelItem::ValueDef { name, value }, span))
                    }
                    other => Err(self.error_here(format!(
                        "expected `:` or `=` after `{name}`, found {other:?}"
                    ))),
                }
            }
            other => Err(self.error_here(format!("unexpected top-level token {other:?}"))),
        }
    }

    fn parse_optional_type_params(&mut self) -> Vec<String> {
        let mut params = Vec::new();
        if matches!(self.peek_kind(), TokenKind::LParen) {
            let saved = self.pos;
            self.bump();
            let mut ok = true;
            loop {
                self.skip_newlines();
                if matches!(self.peek_kind(), TokenKind::RParen) {
                    self.bump();
                    break;
                }
                if let TokenKind::LowerIdent(p) = self.peek_kind().clone() {
                    self.bump();
                    params.push(p);
                    self.skip_newlines();
                    if matches!(self.peek_kind(), TokenKind::Comma) {
                        self.bump();
                    }
                } else {
                    ok = false;
                    break;
                }
            }
            if !ok {
                self.pos = saved;
                params.clear();
            }
        }
        params
    }

    // --- Type Expressions ---

    fn parse_type_expr(&mut self) -> Result<Spanned<TypeExpr>, SyntaxError> {
        let first = self.parse_type_atom()?;
        if matches!(
            self.peek_kind(),
            TokenKind::Arrow | TokenKind::FatArrow | TokenKind::Comma
        ) {
            // Could be a multi-arg function type `A, B -> C`, effectful `A, B => C`, or single-arg `A -> B` / `A => B`.
            let saved = self.pos;
            let mut params = vec![first.clone()];
            while matches!(self.peek_kind(), TokenKind::Comma) {
                // Only treat `,` as function parameter separator if followed eventually by `->` or `=>`
                // before a closing delimiter.
                self.bump();
                self.skip_newlines();
                if let Ok(next) = self.parse_type_atom() {
                    params.push(next);
                } else {
                    self.pos = saved;
                    return Ok(first);
                }
            }
            if matches!(self.peek_kind(), TokenKind::Arrow | TokenKind::FatArrow) {
                self.bump();
                self.skip_newlines();
                let ret = self.parse_type_expr()?;
                let span = first.span.merge(ret.span);
                return Ok(Spanned::new(
                    TypeExpr::Function {
                        params,
                        ret: Box::new(ret),
                    },
                    span,
                ));
            }
            self.pos = saved;
        }
        Ok(first)
    }

    fn parse_type_atom(&mut self) -> Result<Spanned<TypeExpr>, SyntaxError> {
        let start = self.peek().span;
        match self.peek_kind().clone() {
            TokenKind::Underscore => {
                self.bump();
                Ok(Spanned::new(TypeExpr::Wildcard, start))
            }
            TokenKind::LowerIdent(name) => {
                self.bump();
                Ok(Spanned::new(TypeExpr::TypeVar(name), start))
            }
            TokenKind::UpperIdent(first) => {
                self.bump();
                let mut parts = vec![first];
                let mut end = start;
                while matches!(self.peek_kind(), TokenKind::Dot)
                    && matches!(self.peek_at(1).kind, TokenKind::UpperIdent(_))
                {
                    self.bump();
                    let tok = self.bump();
                    end = tok.span;
                    if let TokenKind::UpperIdent(seg) = tok.kind {
                        parts.push(seg);
                    }
                }
                let name = parts.pop().expect("non-empty");
                let qualifier = parts;
                let mut args = Vec::new();
                if matches!(self.peek_kind(), TokenKind::LParen) {
                    self.bump();
                    loop {
                        self.skip_newlines();
                        if matches!(self.peek_kind(), TokenKind::RParen) {
                            end = self.bump().span;
                            break;
                        }
                        args.push(self.parse_type_expr()?);
                        self.skip_newlines();
                        if matches!(self.peek_kind(), TokenKind::Comma) {
                            self.bump();
                        }
                    }
                }
                Ok(Spanned::new(
                    TypeExpr::Named {
                        qualifier,
                        name,
                        args,
                    },
                    start.merge(end),
                ))
            }
            TokenKind::LBrace => {
                self.bump();
                let mut fields = Vec::new();
                let end = loop {
                    self.skip_newlines();
                    if matches!(self.peek_kind(), TokenKind::RBrace) {
                        break self.bump().span;
                    }
                    if matches!(self.peek_kind(), TokenKind::DotDot) {
                        self.bump();
                        if matches!(self.peek_kind(), TokenKind::LowerIdent(_)) {
                            self.bump();
                        }
                        self.skip_newlines();
                        if matches!(self.peek_kind(), TokenKind::Comma) {
                            self.bump();
                        }
                        continue;
                    }
                    let field_tok = self.bump();
                    let TokenKind::LowerIdent(fname) = field_tok.kind else {
                        return Err(SyntaxError::new(
                            "expected record field name in type",
                            field_tok.span,
                        ));
                    };
                    self.expect(&TokenKind::Colon, "`:` in record type")?;
                    self.skip_newlines();
                    let ty = self.parse_type_expr()?;
                    fields.push(RecordTypeField { name: fname, ty });
                    self.skip_newlines();
                    if matches!(self.peek_kind(), TokenKind::Comma) {
                        self.bump();
                    }
                };
                Ok(Spanned::new(TypeExpr::Record(fields), start.merge(end)))
            }
            TokenKind::LParen => {
                self.bump();
                let mut elems = Vec::new();
                let end = loop {
                    self.skip_newlines();
                    if matches!(self.peek_kind(), TokenKind::RParen) {
                        break self.bump().span;
                    }
                    elems.push(self.parse_type_expr()?);
                    self.skip_newlines();
                    if matches!(self.peek_kind(), TokenKind::Comma) {
                        self.bump();
                    }
                };
                if elems.len() == 1 {
                    Ok(elems.into_iter().next().expect("checked len == 1"))
                } else {
                    Ok(Spanned::new(TypeExpr::Tuple(elems), start.merge(end)))
                }
            }
            TokenKind::LBracket => {
                self.bump();
                let mut tags = Vec::new();
                let mut open = false;
                let end = loop {
                    self.skip_newlines();
                    if matches!(self.peek_kind(), TokenKind::RBracket) {
                        break self.bump().span;
                    }
                    if matches!(self.peek_kind(), TokenKind::DotDot) {
                        self.bump();
                        open = true;
                        if matches!(self.peek_kind(), TokenKind::LowerIdent(_)) {
                            self.bump();
                        }
                        self.skip_newlines();
                        if matches!(self.peek_kind(), TokenKind::Comma) {
                            self.bump();
                        }
                        continue;
                    }
                    let tag_tok = self.bump();
                    let TokenKind::UpperIdent(tag_name) = tag_tok.kind else {
                        return Err(SyntaxError::new(
                            format!("expected tag name in union type, found {:?}", tag_tok.kind),
                            tag_tok.span,
                        ));
                    };
                    let mut payload = Vec::new();
                    if matches!(self.peek_kind(), TokenKind::LParen) {
                        self.bump();
                        loop {
                            self.skip_newlines();
                            if matches!(self.peek_kind(), TokenKind::RParen) {
                                self.bump();
                                break;
                            }
                            payload.push(self.parse_type_expr()?);
                            self.skip_newlines();
                            if matches!(self.peek_kind(), TokenKind::Comma) {
                                self.bump();
                            }
                        }
                    }
                    tags.push(TagVariant {
                        name: tag_name,
                        payload,
                    });
                    self.skip_newlines();
                    if matches!(self.peek_kind(), TokenKind::Comma) {
                        self.bump();
                    }
                };
                Ok(Spanned::new(
                    TypeExpr::TagUnion { tags, open },
                    start.merge(end),
                ))
            }
            other => Err(self.error_here(format!("expected type expression, found {other:?}"))),
        }
    }

    // --- Expressions ---

    fn parse_expr(&mut self) -> Result<Spanned<Expr>, SyntaxError> {
        self.parse_binary(1)
    }

    fn parse_binary(&mut self, min_prec: u8) -> Result<Spanned<Expr>, SyntaxError> {
        let mut lhs = self.parse_unary()?;

        loop {
            let (op_kind, prec, has_leading_nl) = match self.peek_kind() {
                TokenKind::Newline => {
                    // Allow line-continuing binary operators (`and`, `or`, `==`, `!=`, `+`, `|>`, `|?>`, `->`, etc.).
                    // Exclude `-` to avoid ambiguity with unary negation starting a new statement.
                    let next = self.peek_non_nl(0);
                    if matches!(next.kind, TokenKind::PipeGt | TokenKind::Arrow) {
                        (InfixKind::Pipe, 5, true)
                    } else if matches!(next.kind, TokenKind::PipeTryGt) {
                        (InfixKind::PipeTry, 5, true)
                    } else {
                        match binary_op(&next.kind) {
                            Some((op, prec)) if op != BinaryOp::Sub => {
                                (InfixKind::Binary(op), prec, true)
                            }
                            _ => break,
                        }
                    }
                }
                TokenKind::PipeGt | TokenKind::Arrow => (InfixKind::Pipe, 5, false),
                TokenKind::PipeTryGt => (InfixKind::PipeTry, 5, false),
                kind => match binary_op(kind) {
                    Some((op, prec)) => (InfixKind::Binary(op), prec, false),
                    None => break,
                },
            };

            if prec < min_prec {
                break;
            }
            if has_leading_nl {
                self.skip_newlines();
            }
            self.bump();
            self.skip_newlines();
            let rhs = self.parse_binary(prec + 1)?;
            let span = lhs.span.merge(rhs.span);
            lhs = match op_kind {
                InfixKind::Binary(op) => Spanned::new(
                    Expr::Binary {
                        op,
                        lhs: Box::new(lhs),
                        rhs: Box::new(rhs),
                    },
                    span,
                ),
                InfixKind::Pipe => desugar_pipe(lhs, rhs, span),
                InfixKind::PipeTry => desugar_pipe_try(lhs, rhs, span),
            };
        }

        Ok(lhs)
    }

    fn parse_unary(&mut self) -> Result<Spanned<Expr>, SyntaxError> {
        let start = self.peek().span;
        match self.peek_kind() {
            TokenKind::Bang => {
                self.bump();
                let expr = self.parse_unary()?;
                let span = start.merge(expr.span);
                Ok(Spanned::new(
                    Expr::Unary {
                        op: UnaryOp::Not,
                        expr: Box::new(expr),
                    },
                    span,
                ))
            }
            TokenKind::Minus => {
                self.bump();
                let expr = self.parse_unary()?;
                let span = start.merge(expr.span);
                Ok(Spanned::new(
                    Expr::Unary {
                        op: UnaryOp::Neg,
                        expr: Box::new(expr),
                    },
                    span,
                ))
            }
            _ => self.parse_postfix(),
        }
    }

    fn parse_postfix(&mut self) -> Result<Spanned<Expr>, SyntaxError> {
        let mut expr = self.parse_primary()?;

        loop {
            match self.peek_kind() {
                TokenKind::LParen => {
                    let (args, end) = self.parse_arg_list()?;
                    let span = expr.span.merge(end);
                    expr = Spanned::new(
                        Expr::Call {
                            callee: Box::new(expr),
                            args,
                        },
                        span,
                    );
                }
                TokenKind::Question => {
                    let q_span = self.bump().span;
                    let span = expr.span.merge(q_span);
                    expr = Spanned::new(Expr::Try(Box::new(expr)), span);
                }
                TokenKind::Dot => {
                    expr = self.parse_dot_postfix(expr)?;
                }
                TokenKind::Newline if matches!(self.peek_non_nl(0).kind, TokenKind::Dot) => {
                    // Multiline method chain:
                    // `raw\n .replace_each(...)\n .replace_each(...)`
                    self.skip_newlines();
                    expr = self.parse_dot_postfix(expr)?;
                }
                _ => break,
            }
        }

        Ok(expr)
    }

    fn parse_dot_postfix(&mut self, receiver: Spanned<Expr>) -> Result<Spanned<Expr>, SyntaxError> {
        self.bump(); // `.`
        match self.peek_kind().clone() {
            // Nominal/opaque wrap: `Writer.(buf)`
            TokenKind::LParen => {
                let path = expr_as_upper_path(&receiver).ok_or_else(|| {
                    self.error_here("`.(...)` nominal wrap requires an uppercase type path")
                })?;
                self.bump(); // `(`
                self.skip_newlines();
                let inner = self.parse_expr()?;
                self.skip_newlines();
                let end = self.expect(&TokenKind::RParen, "`)` after nominal wrap")?;
                let span = receiver.span.merge(end);
                Ok(Spanned::new(
                    Expr::NominalWrap {
                        path,
                        inner: Box::new(inner),
                    },
                    span,
                ))
            }
            TokenKind::LowerIdent(name) => {
                let name_span = self.bump().span;
                // If the receiver is a module path (`Str`, `List`, `Query`, `Trade`, `Grid.RowId`),
                // treat `Path.member` as a qualified module reference rather than a method call!
                if let Some(path) = expr_as_upper_path(&receiver) {
                    let qualified = Spanned::new(
                        Expr::Qualified {
                            path,
                            member: name,
                        },
                        receiver.span.merge(name_span),
                    );
                    if matches!(self.peek_kind(), TokenKind::LParen) {
                        let (args, end) = self.parse_arg_list()?;
                        let span = qualified.span.merge(end);
                        return Ok(Spanned::new(
                            Expr::Call {
                                callee: Box::new(qualified),
                                args,
                            },
                            span,
                        ));
                    }
                    return Ok(qualified);
                }

                if matches!(self.peek_kind(), TokenKind::LParen) {
                    let (args, end) = self.parse_arg_list()?;
                    let span = receiver.span.merge(end);
                    Ok(Spanned::new(
                        Expr::MethodCall {
                            receiver: Box::new(receiver),
                            method: name,
                            args,
                        },
                        span,
                    ))
                } else {
                    let span = receiver.span.merge(name_span);
                    Ok(Spanned::new(
                        Expr::FieldAccess {
                            target: Box::new(receiver),
                            field: name,
                        },
                        span,
                    ))
                }
            }
            TokenKind::UpperIdent(member) => {
                let mem_span = self.bump().span;
                let mut path = expr_as_upper_path(&receiver).ok_or_else(|| {
                    SyntaxError::new(
                        format!("unexpected `.{member}` on non-module expression"),
                        mem_span,
                    )
                })?;
                let span = receiver.span.merge(mem_span);
                // Keep building uppercase qualified path (e.g. `Event.HttpAction`, `Grid.RowId`).
                if matches!(self.peek_kind(), TokenKind::Dot) {
                    path.push(member);
                    // Wait: represent intermediate path via Qualified with last as member.
                    let last = path.pop().expect("pushed");
                    Ok(Spanned::new(
                        Expr::Qualified { path, member: last },
                        span,
                    ))
                } else {
                    Ok(Spanned::new(Expr::Qualified { path, member }, span))
                }
            }
            TokenKind::Int { raw, suffix: None } => {
                let idx_span = self.bump().span;
                let index = raw.parse::<usize>().map_err(|_| {
                    SyntaxError::new(format!("invalid tuple index `{raw}`"), idx_span)
                })?;
                let span = receiver.span.merge(idx_span);
                Ok(Spanned::new(
                    Expr::TupleIndex {
                        target: Box::new(receiver),
                        index,
                    },
                    span,
                ))
            }
            TokenKind::KwPlatform
            | TokenKind::KwPackages
            | TokenKind::KwModule
            | TokenKind::KwApp
            | TokenKind::KwAs
            | TokenKind::KwExposing
            | TokenKind::KwImport
            | TokenKind::KwExpect => {
                let tok = self.bump();
                let name = match tok.kind {
                    TokenKind::KwPlatform => "platform",
                    TokenKind::KwPackages => "packages",
                    TokenKind::KwModule => "module",
                    TokenKind::KwApp => "app",
                    TokenKind::KwAs => "as",
                    TokenKind::KwExposing => "exposing",
                    TokenKind::KwImport => "import",
                    TokenKind::KwExpect => "expect",
                    _ => unreachable!(),
                }
                .to_string();
                let span = receiver.span.merge(tok.span);
                Ok(Spanned::new(
                    Expr::FieldAccess {
                        target: Box::new(receiver),
                        field: name,
                    },
                    span,
                ))
            }
            other => Err(self.error_here(format!("expected member after `.`, found {other:?}"))),
        }
    }

    fn parse_arg_list(&mut self) -> Result<(Vec<Spanned<Expr>>, Span), SyntaxError> {
        self.expect(&TokenKind::LParen, "`(`")?;
        let mut args = Vec::new();
        let end = loop {
            self.skip_newlines();
            if matches!(self.peek_kind(), TokenKind::RParen) {
                break self.bump().span;
            }
            args.push(self.parse_expr()?);
            self.skip_newlines();
            if matches!(self.peek_kind(), TokenKind::Comma) {
                self.bump();
            }
        };
        Ok((args, end))
    }

    fn parse_primary(&mut self) -> Result<Spanned<Expr>, SyntaxError> {
        let tok = self.peek().clone();
        match tok.kind {
            TokenKind::Int { raw, suffix } => {
                self.bump();
                Ok(Spanned::new(Expr::Int { raw, suffix }, tok.span))
            }
            TokenKind::Float { raw, suffix } => {
                self.bump();
                Ok(Spanned::new(Expr::Float { raw, suffix }, tok.span))
            }
            TokenKind::StringLit(raw_parts) => {
                self.bump();
                let parts = raw_parts
                    .into_iter()
                    .map(|part| match part {
                        RawStringPart::Literal(s) => Ok(StringPart::Literal(s)),
                        RawStringPart::Interp(expr_src, _span) => {
                            parse_expr_str(&expr_src).map(StringPart::Interp)
                        }
                    })
                    .collect::<Result<Vec<_>, _>>()?;
                Ok(Spanned::new(Expr::String(parts), tok.span))
            }
            TokenKind::LowerIdent(name) => {
                self.bump();
                Ok(Spanned::new(Expr::Ident(name), tok.span))
            }
            TokenKind::VarIdent(name) => {
                self.bump();
                Ok(Spanned::new(Expr::VarIdent(name), tok.span))
            }
            TokenKind::UpperIdent(name) => {
                self.bump();
                let node = match name.as_str() {
                    "True" => Expr::Bool(true),
                    "False" => Expr::Bool(false),
                    _ => Expr::Tag(name),
                };
                Ok(Spanned::new(node, tok.span))
            }
            TokenKind::Pipe => self.parse_lambda(),
            TokenKind::KwIf => self.parse_if(),
            TokenKind::KwMatch => self.parse_match(),
            TokenKind::LBracket => self.parse_list(),
            TokenKind::LParen => self.parse_paren_or_tuple(),
            TokenKind::LBrace => self.parse_brace_record_or_block(),
            TokenKind::KwReturn => {
                self.bump();
                self.skip_newlines();
                let val = self.parse_expr()?;
                let span = tok.span.merge(val.span);
                Ok(Spanned::new(Expr::Return(Box::new(val)), span))
            }
            TokenKind::KwBreak => {
                self.bump();
                Ok(Spanned::new(Expr::Break, tok.span))
            }
            other => Err(SyntaxError::new(
                format!("expected expression, found {other:?}"),
                tok.span,
            )),
        }
    }

    fn parse_lambda(&mut self) -> Result<Spanned<Expr>, SyntaxError> {
        let start = self.bump().span; // opening `|`
        let mut params = Vec::new();
        loop {
            self.skip_newlines();
            if matches!(self.peek_kind(), TokenKind::Pipe) {
                self.bump();
                break;
            }
            params.push(self.parse_pattern()?);
            self.skip_newlines();
            if matches!(self.peek_kind(), TokenKind::Comma) {
                self.bump();
            }
        }
        self.skip_newlines();
        let body = self.parse_expr()?;
        let span = start.merge(body.span);
        Ok(Spanned::new(
            Expr::Lambda {
                params,
                body: Box::new(body),
            },
            span,
        ))
    }

    fn parse_if(&mut self) -> Result<Spanned<Expr>, SyntaxError> {
        let start = self.bump().span; // `if`
        self.skip_newlines();
        let cond = self.parse_expr()?;
        self.skip_newlines();
        let then_block = self.parse_block_expr()?;
        let mut end = then_block.span;

        let else_branch = if matches!(self.peek_kind(), TokenKind::KwElse)
            || (matches!(self.peek_kind(), TokenKind::Newline)
                && matches!(self.peek_non_nl(0).kind, TokenKind::KwElse))
        {
            self.skip_newlines();
            self.bump(); // `else`
            self.skip_newlines();
            let eb = if matches!(self.peek_kind(), TokenKind::KwIf) {
                self.parse_if()?
            } else {
                self.parse_block_expr()?
            };
            end = eb.span;
            Some(Box::new(eb))
        } else {
            None
        };

        Ok(Spanned::new(
            Expr::If {
                cond: Box::new(cond),
                then_branch: Box::new(then_block),
                else_branch,
            },
            start.merge(end),
        ))
    }

    fn parse_match(&mut self) -> Result<Spanned<Expr>, SyntaxError> {
        let start = self.bump().span; // `match`
        self.skip_newlines();
        let scrutinee = self.parse_expr()?;
        self.skip_newlines();
        self.expect(&TokenKind::LBrace, "`{` after match scrutinee")?;
        let mut arms = Vec::new();
        let end = loop {
            self.skip_newlines();
            if matches!(self.peek_kind(), TokenKind::RBrace) {
                break self.bump().span;
            }
            if self.is_eof() {
                return Err(self.error_here("unterminated `match { ... }`"));
            }
            let pattern = self.parse_match_pattern()?;
            self.skip_newlines();
            self.expect(&TokenKind::FatArrow, "`=>` in match arm")?;
            self.skip_newlines();
            let body = self.parse_expr()?;
            arms.push(MatchArm { pattern, body });
            if matches!(self.peek_kind(), TokenKind::Comma) {
                self.bump();
            }
        };
        Ok(Spanned::new(
            Expr::Match {
                scrutinee: Box::new(scrutinee),
                arms,
            },
            start.merge(end),
        ))
    }

    fn parse_list(&mut self) -> Result<Spanned<Expr>, SyntaxError> {
        let start = self.bump().span; // `[`
        let mut items = Vec::new();
        let end = loop {
            self.skip_newlines();
            if matches!(self.peek_kind(), TokenKind::RBracket) {
                break self.bump().span;
            }
            items.push(self.parse_expr()?);
            self.skip_newlines();
            if matches!(self.peek_kind(), TokenKind::Comma) {
                self.bump();
            }
        };
        Ok(Spanned::new(Expr::List(items), start.merge(end)))
    }

    fn parse_paren_or_tuple(&mut self) -> Result<Spanned<Expr>, SyntaxError> {
        let start = self.bump().span; // `(`
        self.skip_newlines();
        if matches!(self.peek_kind(), TokenKind::RParen) {
            let end = self.bump().span;
            return Ok(Spanned::new(Expr::Tuple(Vec::new()), start.merge(end)));
        }
        let first = self.parse_expr()?;
        self.skip_newlines();
        if matches!(self.peek_kind(), TokenKind::Comma) {
            let mut elems = vec![first];
            while matches!(self.peek_kind(), TokenKind::Comma) {
                self.bump();
                self.skip_newlines();
                if matches!(self.peek_kind(), TokenKind::RParen) {
                    break;
                }
                elems.push(self.parse_expr()?);
                self.skip_newlines();
            }
            let end = self.expect(&TokenKind::RParen, "`)` in tuple")?;
            Ok(Spanned::new(Expr::Tuple(elems), start.merge(end)))
        } else {
            let end = self.expect(&TokenKind::RParen, "`)`")?;
            Ok(Spanned::new(first.node, start.merge(end)))
        }
    }

    /// Disambiguate `{}` / `{ ..r, k: v }` / `{ a, b: 1 }` (record literal) vs `{ stmts; expr }` (block).
    fn parse_brace_record_or_block(&mut self) -> Result<Spanned<Expr>, SyntaxError> {
        if self.looks_like_record_literal() {
            self.parse_record_literal()
        } else {
            self.parse_block_expr()
        }
    }

    fn looks_like_record_literal(&self) -> bool {
        let mut i = self.pos + 1; // after `{`
        while matches!(self.tokens.get(i).map(|t| &t.kind), Some(TokenKind::Newline)) {
            i += 1;
        }
        match self.tokens.get(i).map(|t| &t.kind) {
            Some(TokenKind::RBrace | TokenKind::DotDot) => true,
            Some(TokenKind::LowerIdent(_)) => {
                // `{ field: ... }` or `{ field, ... }` (shorthand)
                let next = self.tokens.get(i + 1).map(|t| &t.kind);
                matches!(next, Some(TokenKind::Colon | TokenKind::Comma))
            }
            _ => false,
        }
    }

    fn parse_record_literal(&mut self) -> Result<Spanned<Expr>, SyntaxError> {
        let start = self.expect(&TokenKind::LBrace, "`{`")?;
        let mut spread = None;
        let mut fields = Vec::new();
        let end = loop {
            self.skip_newlines();
            if matches!(self.peek_kind(), TokenKind::RBrace) {
                break self.bump().span;
            }
            if matches!(self.peek_kind(), TokenKind::DotDot) {
                self.bump();
                let base = self.parse_expr()?;
                spread = Some(Box::new(base));
                self.skip_newlines();
                if matches!(self.peek_kind(), TokenKind::Comma) {
                    self.bump();
                }
                continue;
            }
            let key_tok = self.bump();
            let TokenKind::LowerIdent(name) = key_tok.kind else {
                return Err(SyntaxError::new(
                    format!("expected record field name, found {:?}", key_tok.kind),
                    key_tok.span,
                ));
            };
            let value = if matches!(self.peek_kind(), TokenKind::Colon) {
                self.bump();
                self.skip_newlines();
                self.parse_expr()?
            } else {
                Spanned::new(Expr::Ident(name.clone()), key_tok.span)
            };
            fields.push(RecordFieldExpr { name, value });
            self.skip_newlines();
            if matches!(self.peek_kind(), TokenKind::Comma) {
                self.bump();
            }
        };
        Ok(Spanned::new(
            Expr::Record { spread, fields },
            start.merge(end),
        ))
    }

    fn parse_block_expr(&mut self) -> Result<Spanned<Expr>, SyntaxError> {
        let (block, span) = self.parse_block()?;
        Ok(Spanned::new(Expr::Block(block), span))
    }

    fn parse_block(&mut self) -> Result<(Block, Span), SyntaxError> {
        let start = self.expect(&TokenKind::LBrace, "`{`")?;
        let mut stmts: Vec<Spanned<Stmt>> = Vec::new();
        let mut tail: Option<Box<Spanned<Expr>>> = None;

        let end = loop {
            self.skip_newlines();
            if matches!(self.peek_kind(), TokenKind::RBrace) {
                break self.bump().span;
            }
            if self.is_eof() {
                return Err(self.error_here("unterminated `{ ... }` block"));
            }
            let stmt = self.parse_stmt()?;
            self.skip_newlines();
            if matches!(self.peek_kind(), TokenKind::RBrace) {
                match stmt.node {
                    Stmt::Expr(expr) => {
                        tail = Some(Box::new(expr));
                    }
                    other => {
                        stmts.push(Spanned::new(other, stmt.span));
                    }
                }
                break self.bump().span;
            }
            stmts.push(stmt);
        };

        Ok((Block { stmts, tail }, start.merge(end)))
    }

    fn parse_stmt(&mut self) -> Result<Spanned<Stmt>, SyntaxError> {
        let start = self.peek().span;
        match self.peek_kind().clone() {
            TokenKind::KwVar => {
                self.bump();
                let name_tok = self.bump();
                let TokenKind::VarIdent(name) = name_tok.kind else {
                    return Err(SyntaxError::new(
                        "expected `$name` after `var`",
                        name_tok.span,
                    ));
                };
                self.expect(&TokenKind::Eq, "`=` in `var` declaration")?;
                self.skip_newlines();
                let value = self.parse_expr()?;
                let span = start.merge(value.span);
                Ok(Spanned::new(Stmt::VarDecl { name, value }, span))
            }
            TokenKind::VarIdent(name) if matches!(self.peek_at(1).kind, TokenKind::Eq) => {
                self.bump();
                self.bump(); // `=`
                self.skip_newlines();
                let value = self.parse_expr()?;
                let span = start.merge(value.span);
                Ok(Spanned::new(Stmt::VarAssign { name, value }, span))
            }
            TokenKind::KwFor => {
                self.bump();
                self.skip_newlines();
                let pattern = self.parse_pattern()?;
                self.skip_newlines();
                self.expect(&TokenKind::KwIn, "`in` in `for` loop")?;
                self.skip_newlines();
                let iter = self.parse_expr()?;
                self.skip_newlines();
                let (body, end) = self.parse_block()?;
                Ok(Spanned::new(
                    Stmt::For {
                        pattern,
                        iter,
                        body,
                    },
                    start.merge(end),
                ))
            }
            TokenKind::KwWhile => {
                self.bump();
                self.skip_newlines();
                let cond = self.parse_expr()?;
                self.skip_newlines();
                let (body, end) = self.parse_block()?;
                Ok(Spanned::new(Stmt::While { cond, body }, start.merge(end)))
            }
            TokenKind::KwBreak => {
                self.bump();
                Ok(Spanned::new(Stmt::Break, start))
            }
            TokenKind::KwReturn => {
                self.bump();
                self.skip_newlines();
                let expr = self.parse_expr()?;
                let span = start.merge(expr.span);
                Ok(Spanned::new(Stmt::Return(expr), span))
            }
            _ => {
                // Speculatively try destructuring or identifier `pattern = expr` binding.
                let saved = self.pos;
                if let Ok(pattern) = self.parse_pattern()
                    && matches!(self.peek_kind(), TokenKind::Eq)
                {
                    self.bump(); // `=`
                    self.skip_newlines();
                    let value = self.parse_expr()?;
                    let span = start.merge(value.span);
                    return Ok(Spanned::new(Stmt::Let { pattern, value }, span));
                }
                self.pos = saved;
                let expr = self.parse_expr()?;
                let span = expr.span;
                Ok(Spanned::new(Stmt::Expr(expr), span))
            }
        }
    }

    // --- Patterns ---

    fn parse_match_pattern(&mut self) -> Result<Spanned<Pattern>, SyntaxError> {
        let first = self.parse_pattern()?;
        let pat = if matches!(self.peek_non_nl(0).kind, TokenKind::Pipe) {
            let mut alts = vec![first];
            while matches!(self.peek_non_nl(0).kind, TokenKind::Pipe) {
                self.skip_newlines();
                self.bump();
                self.skip_newlines();
                alts.push(self.parse_pattern()?);
            }
            let span = alts
                .first()
                .expect("non-empty")
                .span
                .merge(alts.last().expect("non-empty").span);
            Spanned::new(Pattern::Or(alts), span)
        } else {
            first
        };
        self.maybe_parse_as_pattern(pat)
    }

    fn parse_pattern(&mut self) -> Result<Spanned<Pattern>, SyntaxError> {
        let pat = self.parse_pattern_atom()?;
        self.maybe_parse_as_pattern(pat)
    }

    fn maybe_parse_as_pattern(&mut self, pat: Spanned<Pattern>) -> Result<Spanned<Pattern>, SyntaxError> {
        if matches!(self.peek_kind(), TokenKind::KwAs) {
            self.bump();
            let name_tok = self.bump();
            let TokenKind::LowerIdent(name) = name_tok.kind else {
                return Err(SyntaxError::new(
                    "expected identifier after `as` in pattern",
                    name_tok.span,
                ));
            };
            let span = pat.span.merge(name_tok.span);
            Ok(Spanned::new(
                Pattern::As {
                    pattern: Box::new(pat),
                    name,
                },
                span,
            ))
        } else {
            Ok(pat)
        }
    }

    fn parse_pattern_atom(&mut self) -> Result<Spanned<Pattern>, SyntaxError> {
        let tok = self.peek().clone();
        match tok.kind {
            TokenKind::Underscore => {
                self.bump();
                Ok(Spanned::new(Pattern::Wildcard, tok.span))
            }
            TokenKind::LowerIdent(name) => {
                self.bump();
                Ok(Spanned::new(Pattern::Ident(name), tok.span))
            }
            TokenKind::Minus => {
                self.bump();
                let num_tok = self.bump();
                let TokenKind::Int { raw, .. } = num_tok.kind else {
                    return Err(SyntaxError::new(
                        "expected integer literal after `-` in pattern",
                        num_tok.span,
                    ));
                };
                Ok(Spanned::new(
                    Pattern::Int(format!("-{raw}")),
                    tok.span.merge(num_tok.span),
                ))
            }
            TokenKind::Int { raw, .. } => {
                self.bump();
                Ok(Spanned::new(Pattern::Int(raw), tok.span))
            }
            TokenKind::LBracket => {
                self.bump();
                let mut before = Vec::new();
                let mut rest = None;
                let mut after = Vec::new();
                let end = loop {
                    self.skip_newlines();
                    if matches!(self.peek_kind(), TokenKind::RBracket) {
                        break self.bump().span;
                    }
                    if matches!(self.peek_kind(), TokenKind::DotDot) {
                        if rest.is_some() {
                            return Err(self.error_here("duplicate `..` in list pattern"));
                        }
                        self.bump();
                        if matches!(self.peek_kind(), TokenKind::KwAs) {
                            self.bump();
                            let name_tok = self.bump();
                            let TokenKind::LowerIdent(name) = name_tok.kind else {
                                return Err(SyntaxError::new(
                                    "expected identifier after `.. as` in list pattern",
                                    name_tok.span,
                                ));
                            };
                            rest = Some(ListRest::Named(name));
                        } else {
                            rest = Some(ListRest::Unnamed);
                        }
                    } else {
                        let elem = self.parse_match_pattern()?;
                        if rest.is_some() {
                            after.push(elem);
                        } else {
                            before.push(elem);
                        }
                    }
                    self.skip_newlines();
                    if matches!(self.peek_kind(), TokenKind::Comma) {
                        self.bump();
                    }
                };
                Ok(Spanned::new(
                    Pattern::List {
                        before,
                        rest,
                        after,
                    },
                    tok.span.merge(end),
                ))
            }
            TokenKind::StringLit(parts) => {
                self.bump();
                let literal = parts
                    .into_iter()
                    .map(|p| match p {
                        RawStringPart::Literal(s) => Ok(s),
                        RawStringPart::Interp(_, span) => Err(SyntaxError::new(
                            "string interpolation is not allowed in patterns",
                            span,
                        )),
                    })
                    .collect::<Result<String, _>>()?;
                Ok(Spanned::new(Pattern::String(literal), tok.span))
            }
            TokenKind::UpperIdent(first) => {
                self.bump();
                if first == "True" {
                    return Ok(Spanned::new(Pattern::Bool(true), tok.span));
                }
                if first == "False" {
                    return Ok(Spanned::new(Pattern::Bool(false), tok.span));
                }

                let mut path = vec![first];
                let mut end = tok.span;
                while matches!(self.peek_kind(), TokenKind::Dot) {
                    if matches!(self.peek_at(1).kind, TokenKind::LParen) {
                        // Nominal unwrap pattern: `Writer.(buf)` or `Reader.({ bytes, at, read })`
                        self.bump(); // `.`
                        self.bump(); // `(`
                        self.skip_newlines();
                        let inner = self.parse_pattern()?;
                        self.skip_newlines();
                        end = self.expect(&TokenKind::RParen, "`)` in nominal unwrap pattern")?;
                        return Ok(Spanned::new(
                            Pattern::NominalUnwrap {
                                path,
                                inner: Box::new(inner),
                            },
                            tok.span.merge(end),
                        ));
                    }
                    if matches!(self.peek_at(1).kind, TokenKind::UpperIdent(_)) {
                        self.bump(); // `.`
                        let seg = self.bump();
                        end = seg.span;
                        if let TokenKind::UpperIdent(s) = seg.kind {
                            path.push(s);
                        }
                    } else {
                        break;
                    }
                }

                let name = path.pop().expect("non-empty");
                let mut args = Vec::new();
                if matches!(self.peek_kind(), TokenKind::LParen) {
                    self.bump();
                    loop {
                        self.skip_newlines();
                        if matches!(self.peek_kind(), TokenKind::RParen) {
                            end = self.bump().span;
                            break;
                        }
                        args.push(self.parse_match_pattern()?);
                        self.skip_newlines();
                        if matches!(self.peek_kind(), TokenKind::Comma) {
                            self.bump();
                        }
                    }
                }
                Ok(Spanned::new(
                    Pattern::Tag {
                        qualifier: path,
                        name,
                        args,
                    },
                    tok.span.merge(end),
                ))
            }
            TokenKind::LParen => {
                self.bump();
                let mut elems = Vec::new();
                let end = loop {
                    self.skip_newlines();
                    if matches!(self.peek_kind(), TokenKind::RParen) {
                        break self.bump().span;
                    }
                    elems.push(self.parse_pattern()?);
                    self.skip_newlines();
                    if matches!(self.peek_kind(), TokenKind::Comma) {
                        self.bump();
                    }
                };
                if elems.len() == 1 {
                    Ok(elems.into_iter().next().expect("checked len == 1"))
                } else {
                    Ok(Spanned::new(Pattern::Tuple(elems), tok.span.merge(end)))
                }
            }
            TokenKind::LBrace => {
                self.bump();
                self.skip_newlines();
                if matches!(self.peek_kind(), TokenKind::RBrace) {
                    let end = self.bump().span;
                    return Ok(Spanned::new(Pattern::Unit, tok.span.merge(end)));
                }
                let mut fields = Vec::new();
                let end = loop {
                    self.skip_newlines();
                    if matches!(self.peek_kind(), TokenKind::RBrace) {
                        break self.bump().span;
                    }
                    if matches!(self.peek_kind(), TokenKind::DotDot) {
                        self.bump();
                        if matches!(self.peek_kind(), TokenKind::LowerIdent(_)) {
                            self.bump();
                        }
                        self.skip_newlines();
                        if matches!(self.peek_kind(), TokenKind::Comma) {
                            self.bump();
                        }
                        continue;
                    }
                    let field_tok = self.bump();
                    let TokenKind::LowerIdent(name) = field_tok.kind else {
                        return Err(SyntaxError::new(
                            "expected field name in record pattern",
                            field_tok.span,
                        ));
                    };
                    let pattern = if matches!(self.peek_kind(), TokenKind::Colon) {
                        self.bump();
                        self.skip_newlines();
                        Some(self.parse_pattern()?)
                    } else {
                        None
                    };
                    fields.push(RecordPatternField { name, pattern });
                    self.skip_newlines();
                    if matches!(self.peek_kind(), TokenKind::Comma) {
                        self.bump();
                    }
                };
                Ok(Spanned::new(Pattern::Record(fields), tok.span.merge(end)))
            }
            other => Err(SyntaxError::new(
                format!("expected pattern, found {other:?}"),
                tok.span,
            )),
        }
    }
}

fn expr_as_upper_path(expr: &Spanned<Expr>) -> Option<Vec<String>> {
    match &expr.node {
        Expr::Tag(name) => Some(vec![name.clone()]),
        Expr::Qualified { path, member }
            if member.chars().next().is_some_and(char::is_uppercase) =>
        {
            let mut full = path.clone();
            full.push(member.clone());
            Some(full)
        }
        _ => None,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum InfixKind {
    Binary(BinaryOp),
    Pipe,
    PipeTry,
}

fn desugar_pipe(lhs: Spanned<Expr>, rhs: Spanned<Expr>, span: Span) -> Spanned<Expr> {
    match rhs.node {
        Expr::Try(inner) => Spanned::new(
            Expr::Try(Box::new(desugar_pipe(lhs, *inner, span))),
            span,
        ),
        Expr::Call { callee, mut args } => {
            args.insert(0, lhs);
            Spanned::new(Expr::Call { callee, args }, span)
        }
        _ => Spanned::new(
            Expr::Call {
                callee: Box::new(rhs),
                args: vec![lhs],
            },
            span,
        ),
    }
}

/// Desugars railway bind sugar `lhs |?> rhs` into `Result.and_then(lhs, ...)`:
/// - `x |?> f`        -> `Result.and_then(x, f)`
/// - `x |?> f(a, b)`  -> `Result.and_then(x, |__rop_v| f(__rop_v, a, b))`
fn desugar_pipe_try(lhs: Spanned<Expr>, rhs: Spanned<Expr>, span: Span) -> Spanned<Expr> {
    let rhs_span = rhs.span;
    let continuation = match rhs.node {
        Expr::Try(inner) => {
            return Spanned::new(
                Expr::Try(Box::new(desugar_pipe_try(lhs, *inner, span))),
                span,
            );
        }
        Expr::Call { callee, mut args } => {
            let param_name = "__rop_v".to_owned();
            args.insert(0, Spanned::new(Expr::Ident(param_name.clone()), rhs_span));
            Spanned::new(
                Expr::Lambda {
                    params: vec![Spanned::new(Pattern::Ident(param_name), rhs_span)],
                    body: Box::new(Spanned::new(Expr::Call { callee, args }, rhs_span)),
                },
                rhs_span,
            )
        }
        _ => rhs,
    };
    Spanned::new(
        Expr::Call {
            callee: Box::new(Spanned::new(
                Expr::Qualified {
                    path: vec!["Result".to_owned()],
                    member: "and_then".to_owned(),
                },
                span,
            )),
            args: vec![lhs, continuation],
        },
        span,
    )
}

const fn binary_op(kind: &TokenKind) -> Option<(BinaryOp, u8)> {
    match kind {
        TokenKind::KwOr => Some((BinaryOp::Or, 1)),
        TokenKind::KwAnd => Some((BinaryOp::And, 2)),
        TokenKind::EqEq => Some((BinaryOp::Eq, 3)),
        TokenKind::BangEq => Some((BinaryOp::Neq, 3)),
        TokenKind::Lt => Some((BinaryOp::Lt, 4)),
        TokenKind::LtEq => Some((BinaryOp::LtEq, 4)),
        TokenKind::Gt => Some((BinaryOp::Gt, 4)),
        TokenKind::GtEq => Some((BinaryOp::GtEq, 4)),
        // Pipe `|>` has precedence 5
        TokenKind::Plus => Some((BinaryOp::Add, 6)),
        TokenKind::Minus => Some((BinaryOp::Sub, 6)),
        TokenKind::Star => Some((BinaryOp::Mul, 7)),
        TokenKind::Slash => Some((BinaryOp::Div, 7)),
        TokenKind::SlashSlash => Some((BinaryOp::IntDiv, 7)),
        TokenKind::Percent => Some((BinaryOp::Rem, 7)),
        _ => None,
    }
}
