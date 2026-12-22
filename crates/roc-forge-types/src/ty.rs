use std::collections::BTreeMap;

use roc_forge_syntax::ast::{NominalKind, TypeExpr};
use roc_forge_syntax::token::NumSuffix;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PrimTy {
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

impl PrimTy {
    pub fn from_name(name: &str) -> Option<Self> {
        match name {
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

    pub const fn from_suffix(suffix: &NumSuffix) -> Self {
        match suffix {
            NumSuffix::U8 => Self::U8,
            NumSuffix::U16 => Self::U16,
            NumSuffix::U32 => Self::U32,
            NumSuffix::U64 => Self::U64,
            NumSuffix::I8 => Self::I8,
            NumSuffix::I16 => Self::I16,
            NumSuffix::I32 => Self::I32,
            NumSuffix::I64 => Self::I64,
            NumSuffix::F32 => Self::F32,
            NumSuffix::F64 => Self::F64,
            NumSuffix::Dec => Self::Dec,
        }
    }

    pub const fn is_int64(self) -> bool {
        matches!(self, Self::U64 | Self::I64)
    }

    pub const fn is_int(self) -> bool {
        !matches!(self, Self::F32 | Self::F64 | Self::Dec)
    }

    pub const fn is_float(self) -> bool {
        matches!(self, Self::F32 | Self::F64 | Self::Dec)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Ty {
    Prim(PrimTy),
    Str,
    Bool,
    Unit,
    Bytes,
    JsBigInt,
    List(Box<Ty>),
    Tuple(Vec<Ty>),
    Record(Vec<(String, Ty)>),
    TagUnion(Vec<(String, Vec<Ty>)>),
    OpenTagUnion(Vec<(String, Vec<Ty>)>),
    Try {
        ok: Box<Ty>,
        err: Box<Ty>,
    },
    Named {
        qualifier: Vec<String>,
        name: String,
        args: Vec<Ty>,
    },
    Fn {
        params: Vec<Ty>,
        ret: Box<Ty>,
    },
    TypeVar(String),
    Unknown,
}

impl Ty {
    /// Convert a syntactic `TypeExpr` into a semantic `Ty`.
    pub fn from_ast(expr: &TypeExpr) -> Self {
        match expr {
            TypeExpr::Wildcard => Self::Unknown,
            TypeExpr::TypeVar(v) => Self::TypeVar(v.clone()),
            TypeExpr::Record(fields) if fields.is_empty() => Self::Unit,
            TypeExpr::Record(fields) => Self::Record(
                fields
                    .iter()
                    .map(|f| (f.name.clone(), Self::from_ast(&f.ty.node)))
                    .collect(),
            ),
            TypeExpr::Tuple(elems) => Self::Tuple(
                elems.iter().map(|e| Self::from_ast(&e.node)).collect(),
            ),
            TypeExpr::TagUnion { tags, open } => {
                let parsed: Vec<(String, Vec<Ty>)> = tags
                    .iter()
                    .map(|t| {
                        (
                            t.name.clone(),
                            t.payload.iter().map(|p| Self::from_ast(&p.node)).collect(),
                        )
                    })
                    .collect();
                if *open {
                    Self::OpenTagUnion(parsed)
                } else {
                    Self::TagUnion(parsed)
                }
            }
            TypeExpr::Function { params, ret } => Self::Fn {
                params: params.iter().map(|p| Self::from_ast(&p.node)).collect(),
                ret: Box::new(Self::from_ast(&ret.node)),
            },
            TypeExpr::Named {
                qualifier,
                name,
                args,
            } => {
                if qualifier.is_empty() {
                    if let Some(prim) = PrimTy::from_name(name) {
                        return Self::Prim(prim);
                    }
                    match name.as_str() {
                        "Str" => return Self::Str,
                        "Bool" => return Self::Bool,
                        "Bytes" => return Self::Bytes,
                        "JsBigInt" => return Self::JsBigInt,
                        "List" => {
                            let elem = args
                                .first()
                                .map_or(Self::Unknown, |a| Self::from_ast(&a.node));
                            return Self::List(Box::new(elem));
                        }
                        "Try" | "Result" => {
                            let ok = args
                                .first()
                                .map_or(Self::Unknown, |a| Self::from_ast(&a.node));
                            let err = args
                                .get(1)
                                .map_or(Self::Unknown, |a| Self::from_ast(&a.node));
                            return Self::Try {
                                ok: Box::new(ok),
                                err: Box::new(err),
                            };
                        }
                        "Box" => {
                            return args
                                .first()
                                .map_or(Self::Unknown, |a| Self::from_ast(&a.node));
                        }
                        _ => {}
                    }
                }
                Self::Named {
                    qualifier: qualifier.clone(),
                    name: name.clone(),
                    args: args.iter().map(|a| Self::from_ast(&a.node)).collect(),
                }
            }
        }
    }

    /// True if equality can be lowered to JS `===` rather than structural `_roc.eq`.
    pub const fn supports_strict_eq(&self) -> bool {
        matches!(
            self,
            Self::Prim(_) | Self::Str | Self::Bool | Self::JsBigInt
        )
    }

    /// True when the type is a `Str`, `List`, `Bytes`, or numeric type for method dispatch.
    pub const fn method_domain(&self) -> MethodDomain {
        match self {
            Self::Str => MethodDomain::Str,
            Self::List(_) => MethodDomain::List,
            Self::Bytes => MethodDomain::Bytes,
            Self::Try { .. } => MethodDomain::Try,
            Self::Prim(_) | Self::JsBigInt => MethodDomain::Num,
            Self::Bool => MethodDomain::Bool,
            _ => MethodDomain::Unknown,
        }
    }

    /// Substitute bound type variables (e.g. phantom/generic parameters `proto -> Http`).
    #[must_use]
    pub fn substitute(&self, subst: &BTreeMap<String, Self>) -> Self {
        if subst.is_empty() {
            return self.clone();
        }
        match self {
            Self::TypeVar(v) => subst.get(v).cloned().unwrap_or_else(|| self.clone()),
            Self::List(inner) => Self::List(Box::new(inner.substitute(subst))),
            Self::Tuple(elems) => Self::Tuple(elems.iter().map(|e| e.substitute(subst)).collect()),
            Self::Record(fields) => Self::Record(
                fields
                    .iter()
                    .map(|(k, v)| (k.clone(), v.substitute(subst)))
                    .collect(),
            ),
            Self::TagUnion(tags) => Self::TagUnion(
                tags.iter()
                    .map(|(name, payload)| {
                        (
                            name.clone(),
                            payload.iter().map(|p| p.substitute(subst)).collect(),
                        )
                    })
                    .collect(),
            ),
            Self::OpenTagUnion(tags) => Self::OpenTagUnion(
                tags.iter()
                    .map(|(name, payload)| {
                        (
                            name.clone(),
                            payload.iter().map(|p| p.substitute(subst)).collect(),
                        )
                    })
                    .collect(),
            ),
            Self::Try { ok, err } => Self::Try {
                ok: Box::new(ok.substitute(subst)),
                err: Box::new(err.substitute(subst)),
            },
            Self::Named {
                qualifier,
                name,
                args,
            } => Self::Named {
                qualifier: qualifier.clone(),
                name: name.clone(),
                args: args.iter().map(|a| a.substitute(subst)).collect(),
            },
            Self::Fn { params, ret } => Self::Fn {
                params: params.iter().map(|p| p.substitute(subst)).collect(),
                ret: Box::new(ret.substitute(subst)),
            },
            Self::Prim(_)
            | Self::Str
            | Self::Bool
            | Self::Unit
            | Self::Bytes
            | Self::JsBigInt
            | Self::Unknown => self.clone(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MethodDomain {
    Str,
    List,
    Bytes,
    Try,
    Num,
    Bool,
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NominalInfo {
    pub name: String,
    pub type_params: Vec<String>,
    pub kind: NominalKind,
    pub backing: Ty,
    pub is_module_namespace: bool,
    pub defining_module: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AliasInfo {
    pub type_params: Vec<String>,
    pub target: Ty,
}

impl std::fmt::Display for PrimTy {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let name = match self {
            Self::U8 => "U8",
            Self::U16 => "U16",
            Self::U32 => "U32",
            Self::U64 => "U64",
            Self::I8 => "I8",
            Self::I16 => "I16",
            Self::I32 => "I32",
            Self::I64 => "I64",
            Self::F32 => "F32",
            Self::F64 => "F64",
            Self::Dec => "Dec",
        };
        f.write_str(name)
    }
}

impl std::fmt::Display for Ty {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Prim(p) => write!(f, "{p}"),
            Self::Str => f.write_str("Str"),
            Self::Bool => f.write_str("Bool"),
            Self::Unit => f.write_str("{}"),
            Self::Bytes => f.write_str("List(U8)"),
            Self::JsBigInt => f.write_str("JsBigInt"),
            Self::List(inner) => write!(f, "List({inner})"),
            Self::Tuple(elems) => {
                f.write_str("(")?;
                for (i, el) in elems.iter().enumerate() {
                    if i > 0 {
                        f.write_str(", ")?;
                    }
                    write!(f, "{el}")?;
                }
                f.write_str(")")
            }
            Self::Record(fields) => {
                f.write_str("{ ")?;
                for (i, (k, v)) in fields.iter().enumerate() {
                    if i > 0 {
                        f.write_str(", ")?;
                    }
                    write!(f, "{k} : {v}")?;
                }
                f.write_str(" }")
            }
            Self::TagUnion(tags) | Self::OpenTagUnion(tags) => {
                let is_open = matches!(self, Self::OpenTagUnion(_));
                f.write_str("[")?;
                for (i, (name, payload)) in tags.iter().enumerate() {
                    if i > 0 {
                        f.write_str(", ")?;
                    }
                    f.write_str(name)?;
                    if !payload.is_empty() {
                        f.write_str("(")?;
                        for (j, p) in payload.iter().enumerate() {
                            if j > 0 {
                                f.write_str(", ")?;
                            }
                            write!(f, "{p}")?;
                        }
                        f.write_str(")")?;
                    }
                }
                if is_open {
                    if !tags.is_empty() {
                        f.write_str(", ")?;
                    }
                    f.write_str("..")?;
                }
                f.write_str("]")
            }
            Self::Try { ok, err } => write!(f, "Try({ok}, {err})"),
            Self::Named {
                qualifier,
                name,
                args,
            } => {
                for q in qualifier {
                    write!(f, "{q}.")?;
                }
                f.write_str(name)?;
                if !args.is_empty() {
                    f.write_str("(")?;
                    for (i, arg) in args.iter().enumerate() {
                        if i > 0 {
                            f.write_str(", ")?;
                        }
                        write!(f, "{arg}")?;
                    }
                    f.write_str(")")?;
                }
                Ok(())
            }
            Self::Fn { params, ret } => {
                if params.is_empty() {
                    write!(f, "{{}} -> {ret}")
                } else {
                    for (i, p) in params.iter().enumerate() {
                        if i > 0 {
                            f.write_str(", ")?;
                        }
                        write!(f, "{p}")?;
                    }
                    write!(f, " -> {ret}")
                }
            }
            Self::TypeVar(v) => f.write_str(v),
            Self::Unknown => f.write_str("_"),
        }
    }
}
