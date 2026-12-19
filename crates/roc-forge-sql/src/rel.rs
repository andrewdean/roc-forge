//! Layer B — Fluent Algebraic Relational Combinators (`Rel.*`) lowering directly to [`SqlQuerySpec`].
//!
//! Eliminates Jinja `{% for col in cols %}` loops for schema-driven dynamic SQL generation
//! while guaranteeing dialect-quoted identifiers and typed parameters.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::compiler::SqlQuerySpec;
use crate::temporal::{BitemporalSchema, SystemTimeSpec, compile_as_of_join_condition};
use crate::types::{Ident, ModelId, ParamName, SqlDialect, SqlError, SqlParam, escape_sql_string};

/// Source relation for a [`RelPlan`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum RelSource {
    ModelRef { model_id: ModelId },
    SourceRef { qualified: String },
    FlowStepRef { step_id: String },
    Subquery { alias: Ident, query: Box<SqlQuerySpec> },
}

/// Typed relational expression AST (`Col.*`, `Lit.*`, `Param.*`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum RelExpr {
    Col { table: Option<Ident>, name: Ident },
    Param { name: ParamName },
    LitI64 { value: i64 },
    LitF64 { value: f64 },
    LitStr { value: String },
    LitBool { value: bool },
    Binary { op: RelBinOp, lhs: Box<Self>, rhs: Box<Self> },
    IsNull { expr: Box<Self>, negated: bool },
    InParamList { expr: Box<Self>, param: ParamName },
    FuncCall { name: Ident, args: Vec<Self> },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RelBinOp {
    Eq,
    Neq,
    Lt,
    Lte,
    Gt,
    Gte,
    And,
    Or,
    Add,
    Sub,
    Mul,
    Div,
}

impl RelBinOp {
    const fn as_sql(self) -> &'static str {
        match self {
            Self::Eq => "=",
            Self::Neq => "<>",
            Self::Lt => "<",
            Self::Lte => "<=",
            Self::Gt => ">",
            Self::Gte => ">=",
            Self::And => "AND",
            Self::Or => "OR",
            Self::Add => "+",
            Self::Sub => "-",
            Self::Mul => "*",
            Self::Div => "/",
        }
    }
}

impl RelExpr {
    #[must_use]
    pub fn render(&self, dialect: SqlDialect) -> String {
        match self {
            Self::Col { table: Some(t), name } => {
                format!("{}.{}", dialect.quote_ident(t), dialect.quote_ident(name))
            }
            Self::Col { table: None, name } => dialect.quote_ident(name),
            Self::Param { name } => format!(":{}", name.as_str()),
            Self::LitI64 { value } => value.to_string(),
            Self::LitF64 { value } => format!("{value}"),
            Self::LitStr { value } => escape_sql_string(value),
            Self::LitBool { value } => if *value { "TRUE" } else { "FALSE" }.to_owned(),
            Self::Binary { op, lhs, rhs } => {
                format!("({} {} {})", lhs.render(dialect), op.as_sql(), rhs.render(dialect))
            }
            Self::IsNull { expr, negated } => {
                if *negated {
                    format!("({} IS NOT NULL)", expr.render(dialect))
                } else {
                    format!("({} IS NULL)", expr.render(dialect))
                }
            }
            Self::InParamList { expr, param } => {
                format!("({} IN (:{}))", expr.render(dialect), param.as_str())
            }
            Self::FuncCall { name, args } => {
                let rendered_args = args
                    .iter()
                    .map(|a| a.render(dialect))
                    .collect::<Vec<_>>()
                    .join(", ");
                format!("{}({rendered_args})", name.as_str())
            }
        }
    }
}

/// Typed aggregation specification (`Agg.*`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum RelAgg {
    CountAll { alias: Ident },
    Sum { col: Ident, alias: Ident },
    Avg { col: Ident, alias: Ident },
    Min { col: Ident, alias: Ident },
    Max { col: Ident, alias: Ident },
    CountDistinct { col: Ident, alias: Ident },
    /// Invokes a governed `roc_*` Monoidal UDAF directly inside `DataFusion` SQL.
    RocUdaf {
        udf_name: Ident,
        args: Vec<Ident>,
        alias: Ident,
    },
}

impl RelAgg {
    #[must_use]
    pub fn render(&self, dialect: SqlDialect) -> String {
        match self {
            Self::CountAll { alias } => format!("COUNT(*) AS {}", dialect.quote_ident(alias)),
            Self::Sum { col, alias } => {
                format!("SUM({}) AS {}", dialect.quote_ident(col), dialect.quote_ident(alias))
            }
            Self::Avg { col, alias } => {
                format!("AVG({}) AS {}", dialect.quote_ident(col), dialect.quote_ident(alias))
            }
            Self::Min { col, alias } => {
                format!("MIN({}) AS {}", dialect.quote_ident(col), dialect.quote_ident(alias))
            }
            Self::Max { col, alias } => {
                format!("MAX({}) AS {}", dialect.quote_ident(col), dialect.quote_ident(alias))
            }
            Self::CountDistinct { col, alias } => format!(
                "COUNT(DISTINCT {}) AS {}",
                dialect.quote_ident(col),
                dialect.quote_ident(alias)
            ),
            Self::RocUdaf {
                udf_name,
                args,
                alias,
            } => {
                let rendered = args
                    .iter()
                    .map(|c| dialect.quote_ident(c))
                    .collect::<Vec<_>>()
                    .join(", ");
                format!(
                    "{}({rendered}) AS {}",
                    udf_name.as_str(),
                    dialect.quote_ident(alias)
                )
            }
        }
    }
}

/// Sort specification for `ORDER BY`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RelOrder {
    pub col: Ident,
    pub descending: bool,
}

/// Point-in-time `as_of_join` clause joining a bitemporal dimension to an event stream.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RelAsOfJoin {
    pub rhs_table: String,
    pub rhs_alias: Ident,
    pub join_keys: Vec<Ident>,
    pub lhs_event_ts_col: Ident,
    pub rhs_schema: BitemporalSchema,
    pub system_spec: SystemTimeSpec,
}

/// Composable fluent relational plan (`Rel.*`) that compiles cleanly into a [`SqlQuerySpec`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RelPlan {
    pub source: RelSource,
    pub source_alias: Option<Ident>,
    pub as_of_joins: Vec<RelAsOfJoin>,
    pub projections: Vec<(RelExpr, Option<Ident>)>,
    pub filters: Vec<RelExpr>,
    pub group_by: Vec<Ident>,
    pub aggs: Vec<RelAgg>,
    pub having: Vec<RelExpr>,
    pub order_by: Vec<RelOrder>,
    pub limit: Option<u64>,
    pub params: BTreeMap<ParamName, SqlParam>,
}

impl RelPlan {
    pub fn from_model_ref(model_id: impl Into<String>) -> Result<Self, SqlError> {
        Ok(Self::new(RelSource::ModelRef {
            model_id: ModelId::parse(model_id)?,
        }))
    }

    #[must_use]
    pub fn from_source(qualified: impl Into<String>) -> Self {
        Self::new(RelSource::SourceRef {
            qualified: qualified.into(),
        })
    }

    #[must_use]
    pub fn from_step(step_id: impl Into<String>) -> Self {
        Self::new(RelSource::FlowStepRef {
            step_id: step_id.into(),
        })
    }

    pub fn from_sql(alias: impl Into<String>, query: SqlQuerySpec) -> Result<Self, SqlError> {
        Ok(Self::new(RelSource::Subquery {
            alias: Ident::parse(alias)?,
            query: Box::new(query),
        }))
    }

    fn new(source: RelSource) -> Self {
        Self {
            source,
            source_alias: None,
            as_of_joins: Vec::new(),
            projections: Vec::new(),
            filters: Vec::new(),
            group_by: Vec::new(),
            aggs: Vec::new(),
            having: Vec::new(),
            order_by: Vec::new(),
            limit: None,
            params: BTreeMap::new(),
        }
    }

    #[must_use]
    pub fn filter(mut self, expr: RelExpr) -> Self {
        self.filters.push(expr);
        self
    }

    #[must_use]
    pub fn select(mut self, expr: RelExpr, alias: Option<Ident>) -> Self {
        self.projections.push((expr, alias));
        self
    }

    #[must_use]
    pub fn group_by(mut self, cols: Vec<Ident>) -> Self {
        self.group_by = cols;
        self
    }

    #[must_use]
    pub fn agg(mut self, aggs: Vec<RelAgg>) -> Self {
        self.aggs.extend(aggs);
        self
    }

    #[must_use]
    pub fn having(mut self, expr: RelExpr) -> Self {
        self.having.push(expr);
        self
    }

    #[must_use]
    pub fn order_by(mut self, orders: Vec<RelOrder>) -> Self {
        self.order_by = orders;
        self
    }

    #[must_use]
    pub const fn limit(mut self, n: u64) -> Self {
        self.limit = Some(n);
        self
    }

    #[must_use]
    pub fn as_of_join(mut self, join: RelAsOfJoin) -> Self {
        self.as_of_joins.push(join);
        self
    }

    pub fn bind(mut self, name: impl AsRef<str>, value: SqlParam) -> Result<Self, SqlError> {
        self.params.insert(ParamName::parse(name)?, value);
        Ok(self)
    }

    /// Lowers this relational plan into a dialect-valid [`SqlQuerySpec`] (Layer A interop!).
    pub fn to_sql_spec(&self, dialect: SqlDialect) -> Result<SqlQuerySpec, SqlError> {
        let mut select_items: Vec<String> = Vec::new();
        for g in &self.group_by {
            select_items.push(dialect.quote_ident(g));
        }
        for (expr, alias) in &self.projections {
            let rendered = expr.render(dialect);
            match alias {
                Some(a) => select_items.push(format!("{rendered} AS {}", dialect.quote_ident(a))),
                None => select_items.push(rendered),
            }
        }
        for a in &self.aggs {
            select_items.push(a.render(dialect));
        }
        if select_items.is_empty() {
            select_items.push("*".to_owned());
        }

        let mut ctes = Vec::new();
        let (from_sql, lhs_alias) = match &self.source {
            RelSource::ModelRef { model_id } => {
                let alias = self
                    .source_alias
                    .as_ref()
                    .map_or("src_lhs", Ident::as_str);
                (format!("ref.{} {alias}", model_id.as_str()), alias.to_owned())
            }
            RelSource::SourceRef { qualified } => {
                let alias = self
                    .source_alias
                    .as_ref()
                    .map_or("src_lhs", Ident::as_str);
                (format!("src.{qualified} {alias}"), alias.to_owned())
            }
            RelSource::FlowStepRef { step_id } => {
                let alias = self
                    .source_alias
                    .as_ref()
                    .map_or("src_lhs", Ident::as_str);
                (format!("step.{step_id} {alias}"), alias.to_owned())
            }
            RelSource::Subquery { alias, query } => {
                ctes.push(crate::compiler::CteSpec {
                    name: alias.clone(),
                    query: (**query).clone(),
                });
                (format!("{} {}", alias.as_str(), alias.as_str()), alias.as_str().to_owned())
            }
        };

        let mut join_clauses = Vec::new();
        for j in &self.as_of_joins {
            let key_conds = j
                .join_keys
                .iter()
                .map(|k| {
                    format!(
                        "{lhs_alias}.{} = {}.{}",
                        dialect.quote_ident(k),
                        j.rhs_alias.as_str(),
                        dialect.quote_ident(k)
                    )
                })
                .collect::<Vec<_>>()
                .join(" AND ");
            let temporal_cond = compile_as_of_join_condition(
                &lhs_alias,
                &j.lhs_event_ts_col,
                j.rhs_alias.as_str(),
                &j.rhs_schema,
                &j.system_spec,
                dialect,
            )?;
            let on_clause = if key_conds.is_empty() {
                temporal_cond
            } else {
                format!("{key_conds} AND {temporal_cond}")
            };
            join_clauses.push(format!(
                "LEFT JOIN {} {} ON {on_clause}",
                j.rhs_table,
                j.rhs_alias.as_str()
            ));
        }

        let mut sql = format!("SELECT {}\nFROM {from_sql}", select_items.join(", "));
        for jc in join_clauses {
            sql.push('\n');
            sql.push_str(&jc);
        }
        if !self.filters.is_empty() {
            let where_clause = self
                .filters
                .iter()
                .map(|f| f.render(dialect))
                .collect::<Vec<_>>()
                .join(" AND ");
            sql.push_str(&format!("\nWHERE {where_clause}"));
        }
        if !self.group_by.is_empty() {
            let gb = self
                .group_by
                .iter()
                .map(|c| dialect.quote_ident(c))
                .collect::<Vec<_>>()
                .join(", ");
            sql.push_str(&format!("\nGROUP BY {gb}"));
        }
        if !self.having.is_empty() {
            let hv = self
                .having
                .iter()
                .map(|h| h.render(dialect))
                .collect::<Vec<_>>()
                .join(" AND ");
            sql.push_str(&format!("\nHAVING {hv}"));
        }
        if !self.order_by.is_empty() {
            let ob = self
                .order_by
                .iter()
                .map(|o| {
                    let dir = if o.descending { "DESC" } else { "ASC" };
                    format!("{} {dir}", dialect.quote_ident(&o.col))
                })
                .collect::<Vec<_>>()
                .join(", ");
            sql.push_str(&format!("\nORDER BY {ob}"));
        }
        if let Some(lim) = self.limit {
            sql.push_str(&format!("\nLIMIT {lim}"));
        }

        let mut spec = SqlQuerySpec::new(sql);
        spec.ctes = ctes;
        spec.params = self.params.clone();
        Ok(spec)
    }
}
