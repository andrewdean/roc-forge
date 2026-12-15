use crate::span::Spanned;
use crate::token::NumSuffix;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModuleFile {
    pub header: Option<FileHeader>,
    pub imports: Vec<Spanned<ImportDecl>>,
    pub items: Vec<Spanned<TopLevelItem>>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FileHeader {
    App {
        provides: Vec<String>,
    },
    Platform {
        name: String,
        exposes: Vec<String>,
    },
    Module {
        exposes: Vec<String>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ImportPath {
    /// `import pf.Query`
    Package { package: String, module: String },
    /// `import Domain/Grid` or `import Event`
    Local { segments: Vec<String> },
}

impl ImportPath {
    /// Canonical module name as referenced inside the importing file (e.g. `"Query"`, `"Grid"`, `"Event"`).
    pub fn default_alias(&self) -> &str {
        match self {
            Self::Package { module, .. } => module.as_str(),
            Self::Local { segments } => segments.last().map_or("", String::as_str),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImportDecl {
    pub path: ImportPath,
    pub alias: Option<String>,
    pub exposing: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NominalKind {
    /// `Name :: Backing.{ ... }`
    Nominal,
    /// `Name := Backing.{ ... }`
    Opaque,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TopLevelItem {
    TypeModule(TypeModuleDecl),
    TypeAlias(TypeAliasDecl),
    TypeAnnotation {
        name: String,
        ty: Spanned<TypeExpr>,
    },
    ValueDef {
        name: String,
        value: Spanned<Expr>,
    },
    Expect(Spanned<Expr>),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TypeModuleDecl {
    pub name: String,
    pub type_params: Vec<String>,
    pub kind: NominalKind,
    pub backing: Spanned<TypeExpr>,
    pub members: Vec<Spanned<TopLevelItem>>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TypeAliasDecl {
    pub name: String,
    pub type_params: Vec<String>,
    pub ty: Spanned<TypeExpr>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecordTypeField {
    pub name: String,
    pub ty: Spanned<TypeExpr>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TagVariant {
    pub name: String,
    pub payload: Vec<Spanned<TypeExpr>>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TypeExpr {
    Named {
        qualifier: Vec<String>,
        name: String,
        args: Vec<Spanned<TypeExpr>>,
    },
    TypeVar(String),
    Record(Vec<RecordTypeField>),
    Tuple(Vec<Spanned<TypeExpr>>),
    TagUnion {
        tags: Vec<TagVariant>,
        open: bool,
    },
    Function {
        params: Vec<Spanned<TypeExpr>>,
        ret: Box<Spanned<TypeExpr>>,
    },
    Wildcard,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StringPart {
    Literal(String),
    Interp(Spanned<Expr>),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UnaryOp {
    Not,
    Neg,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BinaryOp {
    Or,
    And,
    Eq,
    Neq,
    Lt,
    LtEq,
    Gt,
    GtEq,
    Add,
    Sub,
    Mul,
    Div,
    IntDiv,
    Rem,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecordFieldExpr {
    pub name: String,
    pub value: Spanned<Expr>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MatchArm {
    pub pattern: Spanned<Pattern>,
    pub body: Spanned<Expr>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Block {
    pub stmts: Vec<Spanned<Stmt>>,
    pub tail: Option<Box<Spanned<Expr>>>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Stmt {
    Let {
        pattern: Spanned<Pattern>,
        value: Spanned<Expr>,
    },
    VarDecl {
        name: String,
        value: Spanned<Expr>,
    },
    VarAssign {
        name: String,
        value: Spanned<Expr>,
    },
    For {
        pattern: Spanned<Pattern>,
        iter: Spanned<Expr>,
        body: Block,
    },
    While {
        cond: Spanned<Expr>,
        body: Block,
    },
    Break,
    Return(Spanned<Expr>),
    Expr(Spanned<Expr>),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Expr {
    Int {
        raw: String,
        suffix: Option<NumSuffix>,
    },
    Float {
        raw: String,
        suffix: Option<NumSuffix>,
    },
    Bool(bool),
    String(Vec<StringPart>),
    Ident(String),
    VarIdent(String),
    Tag(String),
    Qualified {
        path: Vec<String>,
        member: String,
    },
    NominalWrap {
        path: Vec<String>,
        inner: Box<Spanned<Expr>>,
    },
    List(Vec<Spanned<Expr>>),
    Tuple(Vec<Spanned<Expr>>),
    Record {
        spread: Option<Box<Spanned<Expr>>>,
        fields: Vec<RecordFieldExpr>,
    },
    Lambda {
        params: Vec<Spanned<Pattern>>,
        body: Box<Spanned<Expr>>,
    },
    Call {
        callee: Box<Spanned<Expr>>,
        args: Vec<Spanned<Expr>>,
    },
    FieldAccess {
        target: Box<Spanned<Expr>>,
        field: String,
    },
    TupleIndex {
        target: Box<Spanned<Expr>>,
        index: usize,
    },
    MethodCall {
        receiver: Box<Spanned<Expr>>,
        method: String,
        args: Vec<Spanned<Expr>>,
    },
    Unary {
        op: UnaryOp,
        expr: Box<Spanned<Expr>>,
    },
    Binary {
        op: BinaryOp,
        lhs: Box<Spanned<Expr>>,
        rhs: Box<Spanned<Expr>>,
    },
    Try(Box<Spanned<Expr>>),
    If {
        cond: Box<Spanned<Expr>>,
        then_branch: Box<Spanned<Expr>>,
        else_branch: Option<Box<Spanned<Expr>>>,
    },
    Match {
        scrutinee: Box<Spanned<Expr>>,
        arms: Vec<MatchArm>,
    },
    Block(Block),
    Return(Box<Spanned<Expr>>),
    Break,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecordPatternField {
    pub name: String,
    pub pattern: Option<Spanned<Pattern>>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ListRest {
    Unnamed,
    Named(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Pattern {
    Wildcard,
    Ident(String),
    Unit,
    Int(String),
    String(String),
    Bool(bool),
    Tag {
        qualifier: Vec<String>,
        name: String,
        args: Vec<Spanned<Pattern>>,
    },
    NominalUnwrap {
        path: Vec<String>,
        inner: Box<Spanned<Pattern>>,
    },
    Tuple(Vec<Spanned<Pattern>>),
    Record(Vec<RecordPatternField>),
    List {
        before: Vec<Spanned<Pattern>>,
        rest: Option<ListRest>,
        after: Vec<Spanned<Pattern>>,
    },
    As {
        pattern: Box<Spanned<Pattern>>,
        name: String,
    },
    Or(Vec<Spanned<Pattern>>),
}
