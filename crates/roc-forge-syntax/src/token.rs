use crate::span::Span;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NumSuffix {
    U8,
    U16,
    U32,
    U64,
    I8,
    I16,
    I32,
    I64,
    F32,
    F64,
    Dec,
}

impl NumSuffix {
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "U8" => Some(Self::U8),
            "U16" => Some(Self::U16),
            "U32" => Some(Self::U32),
            "U64" => Some(Self::U64),
            "I8" => Some(Self::I8),
            "I16" => Some(Self::I16),
            "I32" => Some(Self::I32),
            "I64" => Some(Self::I64),
            "F32" => Some(Self::F32),
            "F64" => Some(Self::F64),
            "Dec" => Some(Self::Dec),
            _ => None,
        }
    }
}

/// Piece of a Roc string literal, supporting `"hello ${expr}"` interpolation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RawStringPart {
    Literal(String),
    Interp(String, Span),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TokenKind {
    // Identifiers
    LowerIdent(String),
    UpperIdent(String),
    VarIdent(String), // `$name` (local mutable variable in Roc 0.1.0)

    // Literals
    Int {
        raw: String,
        suffix: Option<NumSuffix>,
    },
    Float {
        raw: String,
        suffix: Option<NumSuffix>,
    },
    StringLit(Vec<RawStringPart>),

    // Keywords
    KwImport,
    KwApp,
    KwPlatform,
    KwModule,
    KwIf,
    KwElse,
    KwMatch,
    KwVar,
    KwFor,
    KwIn,
    KwWhile,
    KwBreak,
    KwReturn,
    KwExpect,
    KwAnd,
    KwOr,
    KwAs,
    KwExposing,
    KwRequires,
    KwExposes,
    KwPackages,
    KwProvides,
    KwTargets,
    KwWhere,

    // Punctuation & Operators
    LParen,
    RParen,
    LBracket,
    RBracket,
    LBrace,
    RBrace,
    Comma,
    Colon,
    ColonColon, // ::
    ColonEq,    // :=
    Dot,
    DotDot,     // ..
    Pipe,       // |
    PipeGt,     // |>
    PipeTryGt,  // |?>
    Arrow,      // ->
    FatArrow,   // =>
    Eq,         // =
    EqEq,       // ==
    BangEq,     // !=
    Bang,       // !
    Lt,         // <
    LtEq,       // <=
    Gt,         // >
    GtEq,       // >=
    Plus,       // +
    Minus,      // -
    Star,       // *
    Slash,      // /
    SlashSlash, // //
    Percent,    // %
    Question,   // ?
    Underscore, // _

    Newline,
    Eof,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Token {
    pub kind: TokenKind,
    pub span: Span,
}

impl Token {
    pub const fn new(kind: TokenKind, span: Span) -> Self {
        Self { kind, span }
    }
}
