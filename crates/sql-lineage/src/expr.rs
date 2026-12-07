//! Collects the physical sources of an expression.
//!
//! The walk matches every [`Expr`] variant explicitly; kinds lineage does not
//! model are rejected. Window specifications record their own
//! [`Role::Window`] references, and set-returning calls their arguments as
//! [`Role::Generator`] references too; everything else (including `CASE`
//! conditions, aggregate arguments, and subquery outputs) flows into the
//! caller's source set.

use sqlparser::ast::{
    AccessExpr, Expr, Function, FunctionArg, FunctionArgExpr, FunctionArgumentClause, FunctionArgumentList,
    FunctionArguments, InTarget, ObjectName, Query, Subscript, WindowFrameBound, WindowSpec, WindowType,
};

use std::sync::Arc;

use crate::bind::{Clause, Level, Sources};
use crate::catalog::{Composite, CompositeField};
use crate::dialect::Dialect;
use crate::error::LineageError;
use crate::functions;
use crate::model::Role;
use crate::resolve::{Ctx, MAX_EXPR_DEPTH, idents, unsupported};

impl Ctx<'_> {
    /// Adds the sources of `expr` to `acc`.
    ///
    /// # Errors
    /// Returns [`LineageError`] for unresolvable columns, unmodeled kinds, or
    /// nesting deeper than [`MAX_EXPR_DEPTH`].
    pub(crate) fn expr(
        &mut self,
        expr: &Expr,
        level: &Level<'_>,
        clause: Clause,
        acc: &mut Sources,
    ) -> Result<(), LineageError> {
        if self.expr_depth >= MAX_EXPR_DEPTH {
            return Err(LineageError::DepthLimit);
        }
        self.expr_depth += 1;
        let result = self.expr_inner(expr, level, clause, acc);
        self.expr_depth -= 1;
        result
    }

    /// Body of [`Ctx::expr`], inside the depth guard.
    #[expect(clippy::too_many_lines, reason = "one exhaustive match over every Expr variant")]
    fn expr_inner(
        &mut self,
        expr: &Expr,
        level: &Level<'_>,
        clause: Clause,
        acc: &mut Sources,
    ) -> Result<(), LineageError> {
        match expr {
            Expr::Identifier(id) => {
                acc.extend(level.column(clause, &[], id)?.0);
                Ok(())
            }
            Expr::CompoundIdentifier(parts) => {
                let Some((name, qualifier)) = parts.split_last() else {
                    return Err(unsupported("empty identifier"));
                };
                acc.extend(level.column(clause, qualifier, name)?.0);
                Ok(())
            }
            Expr::IsFalse(e)
            | Expr::IsNotFalse(e)
            | Expr::IsTrue(e)
            | Expr::IsNotTrue(e)
            | Expr::IsNull(e)
            | Expr::IsNotNull(e)
            | Expr::IsUnknown(e)
            | Expr::IsNotUnknown(e)
            | Expr::IsJson { expr: e, .. }
            | Expr::IsNormalized { expr: e, .. }
            | Expr::UnaryOp { expr: e, .. }
            | Expr::Extract { expr: e, .. }
            | Expr::Ceil { expr: e, .. }
            | Expr::Floor { expr: e, .. }
            | Expr::Collate { expr: e, .. }
            | Expr::Nested(e)
            | Expr::Prefixed { value: e, .. } => self.expr(e, level, clause, acc),
            Expr::IsDistinctFrom(a, b)
            | Expr::IsNotDistinctFrom(a, b)
            | Expr::BinaryOp { left: a, right: b, .. }
            | Expr::AnyOp { left: a, right: b, .. }
            | Expr::AllOp { left: a, right: b, .. }
            | Expr::RLike {
                expr: a, pattern: b, ..
            }
            | Expr::AtTimeZone {
                timestamp: a,
                time_zone: b,
            }
            | Expr::Position { expr: a, r#in: b } => {
                self.expr(a, level, clause, acc)?;
                self.expr(b, level, clause, acc)
            }
            Expr::MemberOf(member) => {
                self.expr(&member.value, level, clause, acc)?;
                self.expr(&member.array, level, clause, acc)
            }
            Expr::Like {
                expr,
                pattern,
                escape_char,
                ..
            }
            | Expr::ILike {
                expr,
                pattern,
                escape_char,
                ..
            }
            | Expr::SimilarTo {
                expr,
                pattern,
                escape_char,
                ..
            } => {
                self.expr(expr, level, clause, acc)?;
                self.expr(pattern, level, clause, acc)?;
                self.opt(escape_char.as_deref(), level, clause, acc)
            }
            Expr::In {
                expr,
                target: InTarget::List(list),
                ..
            } => {
                self.expr(expr, level, clause, acc)?;
                self.all(list, level, clause, acc)
            }
            Expr::In {
                expr,
                target: InTarget::Subquery(subquery),
                ..
            } => {
                self.expr(expr, level, clause, acc)?;
                self.subquery(subquery, level, acc)
            }
            Expr::Between { expr, low, high, .. } => {
                self.expr(expr, level, clause, acc)?;
                self.expr(low, level, clause, acc)?;
                self.expr(high, level, clause, acc)
            }
            Expr::Cast { expr, data_type, .. } => {
                self.cast(data_type)?;
                self.expr(expr, level, clause, acc)
            }
            Expr::Convert {
                expr,
                data_type,
                styles,
                ..
            } => {
                if let Some(data_type) = data_type {
                    self.cast(data_type)?;
                }
                self.expr(expr, level, clause, acc)?;
                self.all(styles, level, clause, acc)
            }
            Expr::Substring {
                expr,
                substring_from,
                substring_for,
                ..
            } => {
                self.expr(expr, level, clause, acc)?;
                self.opt(substring_from.as_deref(), level, clause, acc)?;
                self.opt(substring_for.as_deref(), level, clause, acc)
            }
            Expr::Trim {
                expr,
                trim_what,
                trim_characters,
                ..
            } => {
                self.expr(expr, level, clause, acc)?;
                self.opt(trim_what.as_deref(), level, clause, acc)?;
                self.all(trim_characters.as_deref().unwrap_or_default(), level, clause, acc)
            }
            Expr::Overlay {
                expr,
                overlay_what,
                overlay_from,
                overlay_for,
            } => {
                self.expr(expr, level, clause, acc)?;
                self.expr(overlay_what, level, clause, acc)?;
                self.expr(overlay_from, level, clause, acc)?;
                self.opt(overlay_for.as_deref(), level, clause, acc)
            }
            Expr::Value(_) | Expr::TypedString(_) => Ok(()),
            Expr::Function(function) => self.function(function, level, clause, acc),
            Expr::Case {
                operand,
                conditions,
                else_result,
                ..
            } => {
                self.opt(operand.as_deref(), level, clause, acc)?;
                for when in conditions {
                    self.expr(&when.condition, level, clause, acc)?;
                    self.expr(&when.result, level, clause, acc)?;
                }
                self.opt(else_result.as_deref(), level, clause, acc)
            }
            Expr::Exists { subquery, .. } | Expr::Subquery(subquery) => self.subquery(subquery, level, acc),
            Expr::GroupingSets(sets) | Expr::Cube(sets) | Expr::Rollup(sets) => {
                for set in sets {
                    self.all(set, level, clause, acc)?;
                }
                Ok(())
            }
            Expr::Tuple(items) => self.all(items, level, clause, acc),
            Expr::Array(array) => self.all(&array.elem, level, clause, acc),
            Expr::Interval(interval) => self.expr(&interval.value, level, clause, acc),
            Expr::MatchAgainst { columns, .. } => {
                for name in columns {
                    let parts = idents(name)?;
                    let Some((name, qualifier)) = parts.split_last() else {
                        return Err(unsupported("empty identifier"));
                    };
                    acc.extend(level.column(clause, qualifier, name)?.0);
                }
                Ok(())
            }
            Expr::CompoundFieldAccess { root, access_chain } => {
                self.field_access(root, access_chain, level, clause, acc)
            }
            Expr::Wildcard(_) | Expr::QualifiedWildcard(..) => Err(unsupported("wildcard expression")),
            Expr::JsonAccess { .. } => Err(unsupported("JSON path access")),
            Expr::In {
                target: InTarget::Unnest(_),
                ..
            } => Err(unsupported("IN UNNEST")),
            Expr::In {
                target: InTarget::Table { .. },
                ..
            } => Err(unsupported("IN table")),
            Expr::Struct { .. } | Expr::Named { .. } | Expr::Dictionary(_) | Expr::Map(_) => {
                Err(unsupported("struct or map literal"))
            }
            Expr::OuterJoin(_) => Err(unsupported("(+) outer join")),
            Expr::Prior(_) => Err(unsupported("PRIOR")),
            Expr::Lambda(_) => Err(unsupported("lambda")),
        }
    }

    /// Adds the sources of a field access or subscript chain.
    ///
    /// On `PostgreSQL`, `x.name` is a field only when `x` provably has a
    /// field `name` (see [`Ctx::shape`]); the server then picks the field
    /// over any function. Every other `x.name` is the call `name(x)`, which
    /// the built-in function gate decides. Kept out of [`Ctx::expr_inner`]
    /// so its locals do not grow every recursion frame.
    fn field_access(
        &mut self,
        root: &Expr,
        access_chain: &[AccessExpr],
        level: &Level<'_>,
        clause: Clause,
        acc: &mut Sources,
    ) -> Result<(), LineageError> {
        let rooted = self.rooted(root, access_chain, level, clause)?;
        let shape = rooted.shape.as_deref().map(|c| (c.array, c.fields.as_slice()));
        if let Steps::Call(at) = steps(self.dialect, shape, rooted.rest)? {
            if self.dialect != Dialect::Postgres {
                // An unbound root reports first.
                if rooted.sources.is_none() {
                    self.expr(root, level, clause, acc)?;
                }
                return Err(unsupported("composite field access"));
            }
            let at = access_chain.len() - rooted.rest.len() + at;
            return self.expr(&attribute_call(root, access_chain, at)?, level, clause, acc);
        }
        match rooted.sources {
            Some(sources) => acc.extend(sources),
            None => self.expr(root, level, clause, acc)?,
        }
        for access in rooted.rest {
            match access {
                // A proven field; the value's sources cover it.
                AccessExpr::Dot(_) => {}
                AccessExpr::Subscript(Subscript::Index { index }) => self.expr(index, level, clause, acc)?,
                AccessExpr::Subscript(Subscript::Slice {
                    lower_bound,
                    upper_bound,
                    stride,
                }) => {
                    self.opt(lower_bound.as_ref(), level, clause, acc)?;
                    self.opt(upper_bound.as_ref(), level, clause, acc)?;
                    self.opt(stride.as_ref(), level, clause, acc)?;
                }
            }
        }
        Ok(())
    }

    /// Binds the root of a field access chain, with the chain left to apply.
    ///
    /// A column reference takes the chain's leading names as its qualifier
    /// (`o.tags[1]` parses as root `o` with chain `.tags`, `[1]`). A
    /// `PostgreSQL` whole-row reference takes a first name that is one of
    /// its relation's columns. Any other root keeps the whole chain.
    fn rooted<'a>(
        &self,
        root: &Expr,
        chain: &'a [AccessExpr],
        level: &Level<'_>,
        clause: Clause,
    ) -> Result<Rooted<'a>, LineageError> {
        let mut parts = match root {
            Expr::Identifier(id) => vec![id.clone()],
            Expr::CompoundIdentifier(parts) => parts.clone(),
            _ => {
                if let [AccessExpr::Dot(Expr::Identifier(name)), rest @ ..] = chain
                    && let Some((sources, shape)) = level.row_field(root, name)?
                {
                    return Ok(Rooted {
                        sources: Some(sources),
                        shape,
                        rest,
                    });
                }
                return Ok(Rooted {
                    sources: None,
                    shape: self.shape(root, level, clause),
                    rest: chain,
                });
            }
        };
        let mut rest = chain;
        while let [AccessExpr::Dot(Expr::Identifier(id)), tail @ ..] = rest {
            parts.push(id.clone());
            rest = tail;
        }
        let Some((name, qualifier)) = parts.split_last() else {
            return Err(unsupported("empty identifier"));
        };
        Ok(Rooted {
            sources: Some(level.column(clause, qualifier, name)?.0),
            shape: level.composite(clause, qualifier, name),
            rest,
        })
    }

    /// Returns the `PostgreSQL` composite type of `expr`, when it is proven.
    ///
    /// Proven for a column whose catalog type is composite, a `ROW(…)` or
    /// `(a, b)` constructor (fields `f1`, `f2`, …), a call to a built-in
    /// that returns a record with named columns, and a proven field or
    /// array element of a proven value. `None` for anything else, a
    /// composite value of unknown type included.
    fn shape(&self, expr: &Expr, level: &Level<'_>, clause: Clause) -> Option<Arc<Composite>> {
        if self.dialect != Dialect::Postgres {
            return None;
        }
        match expr {
            Expr::Nested(inner) => self.shape(inner, level, clause),
            Expr::Identifier(id) => level.composite(clause, &[], id),
            Expr::CompoundIdentifier(parts) => {
                let (name, qualifier) = parts.split_last()?;
                level.composite(clause, qualifier, name)
            }
            Expr::Tuple(items) => Some(self.row(items.iter(), level, clause)),
            Expr::Function(function) => self.call_shape(function, level, clause),
            Expr::CompoundFieldAccess { root, access_chain } => {
                let rooted = self.rooted(root, access_chain, level, clause).ok()?;
                let shape = rooted.shape.as_deref().map(|c| (c.array, c.fields.as_slice()));
                match steps(self.dialect, shape, rooted.rest).ok()? {
                    Steps::Proven(Some((array, fields))) => Some(Arc::new(Composite {
                        array,
                        fields: fields.to_vec(),
                    })),
                    Steps::Proven(None) | Steps::Call(_) => None,
                }
            }
            _ => None,
        }
    }

    /// Returns the composite type a call returns: `ROW(…)`, or a built-in with named `OUT` columns.
    fn call_shape(&self, function: &Function, level: &Level<'_>, clause: Clause) -> Option<Arc<Composite>> {
        let Function {
            name,
            uses_odbc_syntax: false,
            parameters: FunctionArguments::None,
            args: FunctionArguments::List(list),
            within_group,
            filter: None,
            null_treatment: None,
            over: None,
        } = function
        else {
            return None;
        };
        if !within_group.is_empty() || !list.clauses.is_empty() || list.duplicate_treatment.is_some() {
            return None;
        }
        if functions::lookup(self.dialect, name, &["row"]).ok()?.1 {
            let mut items = Vec::new();
            for arg in &list.args {
                // `ROW(t.*)` expands to the relation's columns, not `f1`, `f2`, ….
                let FunctionArg::Unnamed(FunctionArgExpr::Expr(item)) = arg else {
                    return None;
                };
                items.push(item);
            }
            return Some(self.row(items.into_iter(), level, clause));
        }
        let fields = functions::record(self.dialect, name).ok()??;
        Some(Arc::new(Composite {
            array: false,
            fields: fields.iter().map(|&field| CompositeField::new(field)).collect(),
        }))
    }

    /// Returns the composite type of a row constructor over `items`: fields `f1`, `f2`, ….
    fn row<'e>(&self, items: impl Iterator<Item = &'e Expr>, level: &Level<'_>, clause: Clause) -> Arc<Composite> {
        let fields = items
            .enumerate()
            .map(|(i, item)| CompositeField {
                name: format!("f{}", i + 1),
                composite: self.shape(item, level, clause).map(Arc::unwrap_or_clone),
            })
            .collect();
        Arc::new(Composite { array: false, fields })
    }

    fn all(
        &mut self,
        exprs: &[Expr],
        level: &Level<'_>,
        clause: Clause,
        acc: &mut Sources,
    ) -> Result<(), LineageError> {
        for expr in exprs {
            self.expr(expr, level, clause, acc)?;
        }
        Ok(())
    }

    fn opt(
        &mut self,
        expr: Option<&Expr>,
        level: &Level<'_>,
        clause: Clause,
        acc: &mut Sources,
    ) -> Result<(), LineageError> {
        expr.map_or(Ok(()), |e| self.expr(e, level, clause, acc))
    }

    /// Adds every output source of a subquery.
    fn subquery(&mut self, query: &Query, level: &Level<'_>, acc: &mut Sources) -> Result<(), LineageError> {
        let cols = self.query(query, level.correlated())?;
        acc.extend(cols.cols.into_iter().flat_map(|c| c.sources));
        Ok(())
    }

    /// Records a function call and adds its argument sources.
    fn function(
        &mut self,
        function: &Function,
        level: &Level<'_>,
        clause: Clause,
        acc: &mut Sources,
    ) -> Result<(), LineageError> {
        let Function {
            name,
            uses_odbc_syntax: _,
            parameters,
            args,
            within_group,
            filter,
            null_treatment: _,
            over,
        } = function;
        if !matches!(parameters, FunctionArguments::None) {
            return Err(unsupported("parametric function"));
        }
        let (name, known, rows) = functions::resolve(self.dialect, name)?;
        self.call(name, known);
        // Collect a set-returning call's arguments apart, so they can be referenced alone.
        let mut own = Sources::new();
        let outer = acc;
        let acc = if rows { &mut own } else { &mut *outer };
        match args {
            FunctionArguments::None => {}
            FunctionArguments::Subquery(query) => self.subquery(query, level, acc)?,
            FunctionArguments::List(list) => {
                for arg in &list.args {
                    match arg {
                        FunctionArg::Named { arg, .. } | FunctionArg::Unnamed(arg) => {
                            self.arg(arg, level, clause, acc)?;
                        }
                        FunctionArg::ExprNamed { name, arg, .. } => {
                            self.expr(name, level, clause, acc)?;
                            self.arg(arg, level, clause, acc)?;
                        }
                    }
                }
                for arg_clause in &list.clauses {
                    match arg_clause {
                        FunctionArgumentClause::IgnoreOrRespectNulls(_)
                        | FunctionArgumentClause::Separator(_)
                        | FunctionArgumentClause::JsonNullClause(_)
                        | FunctionArgumentClause::JsonReturningClause(_) => {}
                        FunctionArgumentClause::Where(expr) | FunctionArgumentClause::Limit(expr) => {
                            self.expr(expr, level, clause, acc)?;
                        }
                        FunctionArgumentClause::OrderBy(items) => {
                            for item in items {
                                self.expr(&item.expr, level, clause, acc)?;
                            }
                        }
                        FunctionArgumentClause::OnOverflow(_) | FunctionArgumentClause::Having(_) => {
                            return Err(unsupported("aggregate clause (ON OVERFLOW/HAVING)"));
                        }
                    }
                }
            }
        }
        for item in within_group {
            self.expr(&item.expr, level, clause, acc)?;
        }
        self.opt(filter.as_deref(), level, clause, acc)?;
        if rows {
            outer.extend(own.iter().cloned());
            self.refer(own, Role::Generator);
        }
        match over {
            None | Some(WindowType::NamedWindow(_)) => Ok(()),
            Some(WindowType::WindowSpec(spec)) => self.window(spec, level, clause),
        }
    }

    /// Adds the sources of one function argument.
    fn arg(
        &mut self,
        arg: &FunctionArgExpr,
        level: &Level<'_>,
        clause: Clause,
        acc: &mut Sources,
    ) -> Result<(), LineageError> {
        match arg {
            FunctionArgExpr::Expr(expr) => self.expr(expr, level, clause, acc),
            FunctionArgExpr::Wildcard => Ok(()),
            FunctionArgExpr::QualifiedWildcard(name) => {
                let sources = level
                    .whole_row(&idents(name)?)?
                    .ok_or_else(|| LineageError::ColumnNotFound {
                        column: format!("{name}.*"),
                    })?;
                acc.extend(sources);
                Ok(())
            }
            FunctionArgExpr::WildcardWithOptions(_) => Err(unsupported("wildcard modifier in function argument")),
        }
    }

    /// Records a window specification's columns as [`Role::Window`] references.
    pub(crate) fn window(&mut self, spec: &WindowSpec, level: &Level<'_>, clause: Clause) -> Result<(), LineageError> {
        let mut sources = Sources::new();
        self.all(&spec.partition_by, level, clause, &mut sources)?;
        for item in &spec.order_by {
            self.expr(&item.expr, level, clause, &mut sources)?;
        }
        if let Some(frame) = &spec.window_frame {
            for bound in std::iter::once(&frame.start_bound).chain(frame.end_bound.as_ref()) {
                match bound {
                    WindowFrameBound::CurrentRow => {}
                    WindowFrameBound::Preceding(e) | WindowFrameBound::Following(e) => {
                        self.opt(e.as_deref(), level, clause, &mut sources)?;
                    }
                }
            }
        }
        self.refer(sources, Role::Window);
        Ok(())
    }
}

/// What the root of a field access chain binds.
struct Rooted<'a> {
    /// The value's sources, when the root bound from the catalog.
    ///
    /// `None` when the root expression is walked instead.
    sources: Option<Sources>,
    /// The bound value's proven composite type.
    shape: Option<Arc<Composite>>,
    /// The chain elements the root did not take.
    rest: &'a [AccessExpr],
}

/// The outcome of applying a chain to a value of proven type.
enum Steps<'s> {
    /// Every field is proven; the result's type as array flag and fields, if proven.
    Proven(Option<(bool, &'s [CompositeField])>),
    /// The element at this index is a field the type does not prove.
    Call(usize),
}

/// Applies `chain` to a value whose proven type is `shape` (array flag and fields).
///
/// A name is a field only on a proven composite that is not an array and
/// has a field of that name. A run of subscripts on a proven array is one
/// step, as on the server: its element, or the array again when one
/// subscript is a slice. Anything else leaves the type unproven.
///
/// # Errors
/// [`LineageError::Unsupported`] for a field that is not a plain name.
fn steps<'s>(
    dialect: Dialect,
    mut shape: Option<(bool, &'s [CompositeField])>,
    chain: &[AccessExpr],
) -> Result<Steps<'s>, LineageError> {
    let mut at = 0;
    while let Some(access) = chain.get(at) {
        match access {
            AccessExpr::Dot(Expr::Identifier(name)) => {
                let field = shape
                    .filter(|&(array, _)| !array)
                    .and_then(|(_, fields)| fields.iter().find(|field| dialect.matches(name, &field.name)));
                let Some(field) = field else {
                    return Ok(Steps::Call(at));
                };
                shape = field.composite.as_ref().map(|c| (c.array, c.fields.as_slice()));
                at += 1;
            }
            AccessExpr::Dot(_) => return Err(unsupported("composite field access")),
            AccessExpr::Subscript(_) => {
                let run = chain[at..]
                    .iter()
                    .take_while(|access| matches!(access, AccessExpr::Subscript(_)))
                    .count();
                let slice = chain[at..at + run]
                    .iter()
                    .any(|access| matches!(access, AccessExpr::Subscript(Subscript::Slice { .. })));
                shape = shape.filter(|&(array, _)| array).map(|(_, fields)| (slice, fields));
                at += run;
            }
        }
    }
    Ok(Steps::Proven(shape))
}

/// Rewrites the `PostgreSQL` attribute notation at `chain[at]` as a call.
///
/// `x.name` is the call `name(x)`, with `x` the root and the chain before
/// `at`; the server reads it so for any argument type. The chain after `at`
/// applies to the call.
///
/// # Errors
/// [`LineageError::Unsupported`] when `chain[at]` is not a plain name.
fn attribute_call(root: &Expr, chain: &[AccessExpr], at: usize) -> Result<Expr, LineageError> {
    let (before, [AccessExpr::Dot(Expr::Identifier(name)), after @ ..]) = chain.split_at(at) else {
        return Err(unsupported("composite field access"));
    };
    let arg = if before.is_empty() {
        root.clone()
    } else {
        Expr::CompoundFieldAccess {
            root: Box::new(root.clone()),
            access_chain: before.to_vec(),
        }
    };
    let call = Expr::Function(Function {
        name: ObjectName::from(vec![name.clone()]),
        uses_odbc_syntax: false,
        parameters: FunctionArguments::None,
        args: FunctionArguments::List(FunctionArgumentList {
            duplicate_treatment: None,
            args: vec![FunctionArg::Unnamed(FunctionArgExpr::Expr(arg))],
            clauses: Vec::new(),
        }),
        filter: None,
        null_treatment: None,
        over: None,
        within_group: Vec::new(),
    });
    Ok(if after.is_empty() {
        call
    } else {
        Expr::CompoundFieldAccess {
            root: Box::new(call),
            access_chain: after.to_vec(),
        }
    })
}
