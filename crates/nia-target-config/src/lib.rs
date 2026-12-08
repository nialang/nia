// SPDX-License-Identifier: GPL-3.0-or-later
//! Target-configuration evaluation and conditional module pruning.
//!
//! Conditions are evaluated against the typed `nia_target::TargetConfig`
//! (architecture, operating system, vendor, environment, byte order, and
//! pointer width), a [`BuildProfile`] for `@[debug]` and `@[release]` items,
//! and a [`CompilationMode`] for `@[test]` items; profile and test selection
//! are independent. Pruning turns a module item tree into its
//! `ActiveModuleItemTree`, removing inactive items and the inactive statements
//! and expressions inside bodies while recording the inactive source spans. Unchanged items
//! keep their shared payloads. Malformed conditions become diagnostics. Target
//! identity itself belongs to `nia-target`.

use nia_ast::{
    ArrayElements, Attribute, AttributeKind, Block, ConditionBinaryOp, ConditionExpr,
    ConditionExprKind, ConditionUnaryOp, Expr, ExprKind, FieldInit, IndexArg, Item, ItemKind,
    MatchArmBody, Pattern, PatternKind, SliceRange, Stmt, StmtKind,
};
use nia_ast_walk::Visitor;
use nia_diagnostic::{Diagnostic, codes};
use nia_item_tree::{
    ActiveModuleItemTree, ConditionResolver, ItemTreeError, ItemTreeItems, ModuleItemTree,
};
use nia_span::Span;
use nia_symbol::{SymbolMap, SymbolText, known, symbol_text_from_optional_resolver};
use std::{collections::HashSet, sync::Arc};

/// Build profile used for profile-conditional source selection.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
pub enum BuildProfile {
    /// Development profile with debug-only source enabled.
    #[default]
    Debug,
    /// Production profile with release-only source enabled.
    Release,
}

/// Whether test-only source participates in the compilation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
pub enum CompilationMode {
    /// Ordinary build, check, run, or emit compilation.
    #[default]
    Normal,
    /// Test compilation with test-only source enabled.
    Test,
}

use nia_target::TargetConfig;

/// Result of pruning target-inactive items and expressions from a module.
#[derive(Debug, Clone, PartialEq)]
pub struct PruneResult {
    /// Active item tree retaining source inactive-span metadata.
    pub active_item_tree: ActiveModuleItemTree,
    /// User-facing diagnostics produced while evaluating target conditions.
    pub diagnostics: Vec<Diagnostic>,
}

/// Everything a condition or a conditional attribute can depend on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ConditionContext {
    /// Target whose facts `arch`, `os`, and the others name.
    pub target: TargetConfig,
    /// Features `hasFeature` reports: those of the CPU level the code is
    /// generated for, so pruning depends on the level.
    pub cpu: nia_target::CpuFeatures,
    /// Profile selecting `@[debug]` and `@[release]` items.
    pub profile: BuildProfile,
    /// Mode selecting `@[test]` items.
    pub mode: CompilationMode,
}

/// Prunes an item tree for `context`.
///
/// Unchanged items retain their shared immutable payloads. Only items that
/// contain conditional statements are cloned for recursive body pruning.
pub fn prune_item_tree(
    item_tree: &ModuleItemTree,
    context: &ConditionContext,
    symbols: Option<&dyn SymbolText>,
) -> PruneResult {
    let mut pruner = Pruner {
        context,
        symbols,
        diagnostics: Vec::new(),
        inactive_statements: HashSet::new(),
    };
    let active_item_tree = pruner.prune_item_tree(item_tree);
    PruneResult {
        active_item_tree,
        diagnostics: pruner.diagnostics,
    }
}

struct Pruner<'a> {
    context: &'a ConditionContext,
    symbols: Option<&'a dyn SymbolText>,
    diagnostics: Vec<Diagnostic>,
    inactive_statements: HashSet<Span>,
}

fn item_needs_nested_pruning(item: &Item) -> bool {
    struct ConditionalStatementVisitor {
        found: bool,
    }

    impl<'ast> Visitor<'ast> for ConditionalStatementVisitor {
        fn visit_stmt(&mut self, stmt: &'ast Stmt) {
            if self.found {
                return;
            }
            self.found = stmt.attributes.iter().any(|attribute| {
                matches!(
                    attribute.kind,
                    AttributeKind::If(_) | AttributeKind::Profile(_) | AttributeKind::Test
                )
            });
            if !self.found {
                nia_ast_walk::walk_stmt(self, stmt);
            }
        }
    }

    let mut visitor = ConditionalStatementVisitor { found: false };
    visitor.visit_item(item);
    visitor.found
}

impl Pruner<'_> {
    fn prune_item_tree(&mut self, tree: &ModuleItemTree) -> ActiveModuleItemTree {
        let active_item_tree = match tree.active_items(self) {
            Ok(active) => active,
            Err(err) => {
                self.diagnostics.push(Diagnostic::user_error_at(
                    codes::TARGET_CONFIG,
                    err.span,
                    err.message,
                ));
                ActiveModuleItemTree::new(Vec::new(), Default::default())
            }
        };
        if !active_item_tree.items.iter().any(item_needs_nested_pruning) {
            return active_item_tree;
        }

        let items = active_item_tree
            .items
            .shared_items()
            .map(|item| {
                if item_needs_nested_pruning(&item) {
                    Arc::new(self.prune_item((*item).clone()))
                } else {
                    item
                }
            })
            .collect();
        let mut inactive_spans = active_item_tree.inactive_spans;
        if !self.inactive_statements.is_empty() {
            Arc::make_mut(&mut inactive_spans).extend(self.inactive_statements.drain());
        }
        ActiveModuleItemTree::from_shared_parts(
            ItemTreeItems::from_shared_items(items),
            inactive_spans,
        )
    }

    fn prune_item(&mut self, item: Item) -> Item {
        match item.kind {
            ItemKind::Struct(item_struct) => Item {
                kind: ItemKind::Struct(item_struct),
                ..item
            },
            ItemKind::Function(mut function) => {
                function.body = function.body.map(|body| self.prune_block(body));
                Item {
                    kind: ItemKind::Function(function),
                    ..item
                }
            }
            ItemKind::Trait(mut item_trait) => {
                for method in &mut item_trait.methods {
                    method.function.body = method
                        .function
                        .body
                        .take()
                        .map(|body| self.prune_block(body));
                }
                Item {
                    kind: ItemKind::Trait(item_trait),
                    ..item
                }
            }
            ItemKind::Extend(mut extend) => {
                for associated_value in &mut extend.associated_values {
                    associated_value.binding.value = associated_value
                        .binding
                        .value
                        .take()
                        .map(|value| self.prune_expr(value));
                }
                for method in &mut extend.methods {
                    method.function.body = method
                        .function
                        .body
                        .take()
                        .map(|body| self.prune_block(body));
                }
                Item {
                    kind: ItemKind::Extend(extend),
                    ..item
                }
            }
            _ => item,
        }
    }

    fn prune_block(&mut self, block: Block) -> Block {
        Block {
            span: block.span,
            stmts: block
                .stmts
                .into_iter()
                .flat_map(|stmt| self.prune_stmt(stmt))
                .collect(),
            tail: block.tail.map(|tail| Box::new(self.prune_expr(*tail))),
        }
    }

    fn prune_stmt(&mut self, stmt: Stmt) -> Vec<Stmt> {
        if !self.attributes_active(&stmt.attributes, stmt.span) {
            self.inactive_statements.insert(stmt.span);
            return Vec::new();
        }
        match stmt.kind {
            StmtKind::Binding(mut binding) => {
                binding.value = binding.value.map(|value| self.prune_expr(value));
                vec![Stmt {
                    kind: StmtKind::Binding(binding),
                    ..stmt
                }]
            }
            StmtKind::Static(mut binding) => {
                binding.value = binding.value.map(|value| self.prune_expr(value));
                vec![Stmt {
                    kind: StmtKind::Static(binding),
                    ..stmt
                }]
            }
            StmtKind::Expr(expr) => vec![Stmt {
                kind: StmtKind::Expr(Box::new(self.prune_expr(*expr))),
                ..stmt
            }],
            StmtKind::Return(value) => vec![Stmt {
                kind: StmtKind::Return(value.map(|value| Box::new(self.prune_expr(*value)))),
                ..stmt
            }],
            StmtKind::Defer(expr) => vec![Stmt {
                kind: StmtKind::Defer(Box::new(self.prune_expr(*expr))),
                ..stmt
            }],
            StmtKind::ForIn(mut for_stmt) => {
                for_stmt.iter = self.prune_expr(for_stmt.iter);
                for_stmt.body = self.prune_block(for_stmt.body);
                vec![Stmt {
                    kind: StmtKind::ForIn(for_stmt),
                    ..stmt
                }]
            }
            StmtKind::While(mut while_stmt) => {
                while_stmt.cond = self.prune_expr(while_stmt.cond);
                while_stmt.body = self.prune_block(while_stmt.body);
                vec![Stmt {
                    kind: StmtKind::While(while_stmt),
                    ..stmt
                }]
            }
            StmtKind::Loop(mut loop_stmt) => {
                loop_stmt.body = self.prune_block(loop_stmt.body);
                vec![Stmt {
                    kind: StmtKind::Loop(loop_stmt),
                    ..stmt
                }]
            }
            StmtKind::Using(_) | StmtKind::Break | StmtKind::Continue => vec![stmt],
        }
    }

    fn prune_expr(&mut self, expr: Expr) -> Expr {
        let span = expr.span;
        let node_key = expr.node_key.clone();
        match expr.kind {
            ExprKind::Block(block) => Expr {
                span,
                node_key,
                kind: ExprKind::Block(self.prune_block(block)),
            },
            ExprKind::If {
                cond,
                then_branch,
                else_branch,
            } => Expr {
                span,
                node_key,
                kind: ExprKind::If {
                    cond: Box::new(self.prune_expr(*cond)),
                    then_branch: self.prune_block(then_branch),
                    else_branch: else_branch
                        .map(|else_branch| Box::new(self.prune_expr(*else_branch))),
                },
            },
            ExprKind::IfPattern(mut if_pattern) => {
                if_pattern.target = self.prune_expr(if_pattern.target);
                let pattern_span = if_pattern.pattern.span;
                if_pattern.pattern = self.prune_pattern(std::mem::replace(
                    &mut if_pattern.pattern,
                    Pattern {
                        span: pattern_span,
                        kind: PatternKind::Wildcard,
                    },
                ));
                let then_span = if_pattern.then_branch.span;
                if_pattern.then_branch = self.prune_block(std::mem::replace(
                    &mut if_pattern.then_branch,
                    Block {
                        span: then_span,
                        stmts: Vec::new(),
                        tail: None,
                    },
                ));
                if_pattern.else_branch = if_pattern
                    .else_branch
                    .map(|else_branch| Box::new(self.prune_expr(*else_branch)));
                Expr {
                    span,
                    node_key,
                    kind: ExprKind::IfPattern(if_pattern),
                }
            }
            ExprKind::IfPatternChain(mut chain) => {
                for clause in &mut chain.clauses {
                    match clause {
                        nia_ast::IfPatternChainClause::Pattern { target, pattern } => {
                            *target = self.prune_expr(std::mem::replace(
                                target,
                                Expr {
                                    span: target.span,
                                    node_key: target.node_key.clone(),
                                    kind: ExprKind::Error,
                                },
                            ));
                            let span = pattern.span;
                            *pattern = self.prune_pattern(std::mem::replace(
                                pattern,
                                Pattern {
                                    span,
                                    kind: PatternKind::Wildcard,
                                },
                            ));
                        }
                        nia_ast::IfPatternChainClause::Condition(condition) => {
                            *condition = self.prune_expr(std::mem::replace(
                                condition,
                                Expr {
                                    span: condition.span,
                                    node_key: condition.node_key.clone(),
                                    kind: ExprKind::Error,
                                },
                            ));
                        }
                    }
                }
                let then_span = chain.then_branch.span;
                chain.then_branch = self.prune_block(std::mem::replace(
                    &mut chain.then_branch,
                    Block {
                        span: then_span,
                        stmts: Vec::new(),
                        tail: None,
                    },
                ));
                chain.else_branch = chain
                    .else_branch
                    .map(|else_branch| Box::new(self.prune_expr(*else_branch)));
                Expr {
                    span,
                    node_key,
                    kind: ExprKind::IfPatternChain(chain),
                }
            }
            ExprKind::Unary { op, expr: inner } => Expr {
                span,
                node_key,
                kind: ExprKind::Unary {
                    op,
                    expr: Box::new(self.prune_expr(*inner)),
                },
            },
            ExprKind::Binary { lhs, op, rhs } => Expr {
                span,
                node_key,
                kind: ExprKind::Binary {
                    lhs: Box::new(self.prune_expr(*lhs)),
                    op,
                    rhs: Box::new(self.prune_expr(*rhs)),
                },
            },
            ExprKind::Assign { lhs, op, rhs } => Expr {
                span,
                node_key,
                kind: ExprKind::Assign {
                    lhs: Box::new(self.prune_expr(*lhs)),
                    op,
                    rhs: Box::new(self.prune_expr(*rhs)),
                },
            },
            ExprKind::Cast { expr: inner, ty } => Expr {
                span,
                node_key,
                kind: ExprKind::Cast {
                    expr: Box::new(self.prune_expr(*inner)),
                    ty,
                },
            },
            ExprKind::Call { callee, args } => Expr {
                span,
                node_key,
                kind: ExprKind::Call {
                    callee: Box::new(self.prune_expr(*callee)),
                    args: args.into_iter().map(|arg| self.prune_expr(arg)).collect(),
                },
            },
            ExprKind::BracketSuffix { callee, args } => Expr {
                span,
                node_key,
                kind: ExprKind::BracketSuffix {
                    callee: Box::new(self.prune_expr(*callee)),
                    args: args
                        .into_iter()
                        .map(|mut arg| {
                            arg.expr = arg.expr.map(|expr| self.prune_expr(expr));
                            arg
                        })
                        .collect(),
                },
            },
            ExprKind::Tuple(elems) => Expr {
                span,
                node_key,
                kind: ExprKind::Tuple(
                    elems
                        .into_iter()
                        .map(|elem| self.prune_expr(elem))
                        .collect(),
                ),
            },
            ExprKind::ArrayLiteral { elems } => Expr {
                span,
                node_key,
                kind: ExprKind::ArrayLiteral {
                    elems: self.prune_array_elements(elems),
                },
            },
            ExprKind::TypedStructLiteral { ty, fields } => Expr {
                span,
                node_key,
                kind: ExprKind::TypedStructLiteral {
                    ty,
                    fields: self.prune_fields(fields),
                },
            },
            ExprKind::Qualified {
                lhs,
                name,
                name_span,
            } => Expr {
                span,
                node_key,
                kind: ExprKind::Qualified {
                    lhs: Box::new(self.prune_expr(*lhs)),
                    name,
                    name_span,
                },
            },
            ExprKind::Field { lhs, name } => Expr {
                span,
                node_key,
                kind: ExprKind::Field {
                    lhs: Box::new(self.prune_expr(*lhs)),
                    name,
                },
            },
            ExprKind::Index { lhs, index } => Expr {
                span,
                node_key,
                kind: ExprKind::Index {
                    lhs: Box::new(self.prune_expr(*lhs)),
                    index: self.prune_index_arg(index),
                },
            },
            ExprKind::Range(range) => Expr {
                span,
                node_key,
                kind: ExprKind::Range(self.prune_range(range)),
            },
            ExprKind::Match(mut matched) => {
                matched.target = self.prune_expr(matched.target);
                for arm in &mut matched.arms {
                    for pattern in &mut arm.patterns {
                        *pattern = self.prune_pattern(std::mem::replace(
                            pattern,
                            Pattern {
                                span: arm.span,
                                kind: PatternKind::Wildcard,
                            },
                        ));
                    }
                    arm.body = match std::mem::replace(
                        &mut arm.body,
                        MatchArmBody::Block(Box::new(Block {
                            span: arm.span,
                            stmts: Vec::new(),
                            tail: None,
                        })),
                    ) {
                        MatchArmBody::Expr(expr) => {
                            MatchArmBody::Expr(Box::new(self.prune_expr(*expr)))
                        }
                        MatchArmBody::Stmt(stmt) => {
                            let mut stmts = self.prune_stmt(*stmt);
                            if stmts.len() == 1 {
                                MatchArmBody::Stmt(Box::new(stmts.remove(0)))
                            } else {
                                MatchArmBody::Block(Box::new(Block {
                                    span: arm.span,
                                    stmts,
                                    tail: None,
                                }))
                            }
                        }
                        MatchArmBody::Block(block) => {
                            MatchArmBody::Block(Box::new(self.prune_block(*block)))
                        }
                    };
                }
                Expr {
                    span,
                    node_key,
                    kind: ExprKind::Match(matched),
                }
            }
            other => Expr {
                span,
                node_key,
                kind: other,
            },
        }
    }

    fn attributes_active(&mut self, attributes: &[Attribute], owner_span: Span) -> bool {
        let mut selected_profile = None;
        let mut has_test = false;
        for attribute in attributes {
            match attribute.kind {
                AttributeKind::Profile(profile) => {
                    if selected_profile.is_some() {
                        self.diagnostics.push(Diagnostic::user_error_at(
                            codes::TARGET_CONFIG,
                            attribute.span,
                            "an item cannot use more than one build profile",
                        ));
                        return false;
                    }
                    selected_profile = Some(profile);
                }
                AttributeKind::Test => {
                    if has_test {
                        self.diagnostics.push(Diagnostic::user_error_at(
                            codes::TARGET_CONFIG,
                            attribute.span,
                            "an item cannot use `@[test]` more than once",
                        ));
                        return false;
                    }
                    has_test = true;
                }
                AttributeKind::If(_) | AttributeKind::Meta(_) => {}
            }
        }
        for attribute in attributes {
            match &attribute.kind {
                AttributeKind::If(cond) => {
                    match ConditionEvaluator::new(self.context, self.symbols).eval_bool(cond) {
                        Ok(true) => {}
                        Ok(false) => return false,
                        Err(err) => {
                            let _ = owner_span;
                            self.diagnostics.push(Diagnostic::user_error_at(
                                codes::TARGET_CONFIG,
                                err.span,
                                err.message,
                            ));
                            return false;
                        }
                    }
                }
                AttributeKind::Profile(profile) => {
                    if !profile_matches(*profile, self.context.profile) {
                        return false;
                    }
                }
                AttributeKind::Test => {
                    if self.context.mode != CompilationMode::Test {
                        return false;
                    }
                }
                AttributeKind::Meta(_) => {}
            }
        }
        true
    }

    fn prune_array_elements(&mut self, elems: ArrayElements) -> ArrayElements {
        match elems {
            ArrayElements::List(elems) => ArrayElements::List(
                elems
                    .into_iter()
                    .map(|expr| self.prune_expr(expr))
                    .collect(),
            ),
            ArrayElements::Repeat { value, count } => ArrayElements::Repeat {
                value: Box::new(self.prune_expr(*value)),
                count: Box::new(self.prune_expr(*count)),
            },
        }
    }

    fn prune_fields(&mut self, fields: Vec<FieldInit>) -> Vec<FieldInit> {
        fields
            .into_iter()
            .map(|mut field| {
                field.value = self.prune_expr(field.value);
                field
            })
            .collect()
    }

    fn prune_index_arg(&mut self, index: IndexArg) -> IndexArg {
        match index {
            IndexArg::Expr(expr) => IndexArg::Expr(Box::new(self.prune_expr(*expr))),
            IndexArg::Range(range) => IndexArg::Range(self.prune_range(range)),
        }
    }

    fn prune_pattern(&mut self, pattern: Pattern) -> Pattern {
        Pattern {
            span: pattern.span,
            kind: match pattern.kind {
                kind @ (PatternKind::Wildcard
                | PatternKind::Bind { .. }
                | PatternKind::OptionalNull) => kind,
                PatternKind::Pointer(pattern) => {
                    PatternKind::Pointer(Box::new(self.prune_pattern(*pattern)))
                }
                PatternKind::MutPointer(pattern) => {
                    PatternKind::MutPointer(Box::new(self.prune_pattern(*pattern)))
                }
                PatternKind::OptionalSome(pattern) => {
                    PatternKind::OptionalSome(Box::new(self.prune_pattern(*pattern)))
                }
                PatternKind::ErrorOk(pattern) => {
                    PatternKind::ErrorOk(Box::new(self.prune_pattern(*pattern)))
                }
                PatternKind::ErrorErr(pattern) => {
                    PatternKind::ErrorErr(Box::new(self.prune_pattern(*pattern)))
                }
                PatternKind::Tuple(fields) => PatternKind::Tuple(
                    fields
                        .into_iter()
                        .map(|field| self.prune_pattern(field))
                        .collect(),
                ),
                PatternKind::Nominal {
                    constructor: variant,
                    fields,
                } => PatternKind::Nominal {
                    constructor: Box::new(self.prune_expr(*variant)),
                    fields: match fields {
                        nia_ast::NominalPatternFields::Tuple(fields) => {
                            nia_ast::NominalPatternFields::Tuple(
                                fields
                                    .into_iter()
                                    .map(|field| self.prune_pattern(field))
                                    .collect(),
                            )
                        }
                        nia_ast::NominalPatternFields::Named { fields, rest } => {
                            nia_ast::NominalPatternFields::Named {
                                fields: fields
                                    .into_iter()
                                    .map(|mut field| {
                                        field.pattern = self.prune_pattern(field.pattern);
                                        field
                                    })
                                    .collect(),
                                rest,
                            }
                        }
                    },
                },
                PatternKind::Expr(expr) => PatternKind::Expr(Box::new(self.prune_expr(*expr))),
                PatternKind::Range {
                    start,
                    end,
                    inclusive,
                } => PatternKind::Range {
                    start: Box::new(self.prune_expr(*start)),
                    end: Box::new(self.prune_expr(*end)),
                    inclusive,
                },
            },
        }
    }

    fn prune_range(&mut self, range: SliceRange) -> SliceRange {
        SliceRange {
            start: range.start.map(|start| Box::new(self.prune_expr(*start))),
            end: range.end.map(|end| Box::new(self.prune_expr(*end))),
            inclusive: range.inclusive,
        }
    }
}

impl ConditionResolver for Pruner<'_> {
    fn resolve_condition(&mut self, cond: &ConditionExpr) -> Result<bool, ItemTreeError> {
        ConditionEvaluator::new(self.context, self.symbols)
            .eval_bool(cond)
            .map_err(|err| ItemTreeError {
                span: err.span,
                message: err.message,
            })
    }

    fn resolve_profile(&mut self, profile: nia_ast::ProfileKind) -> Result<bool, ItemTreeError> {
        Ok(profile_matches(profile, self.context.profile))
    }

    fn resolve_test(&mut self) -> Result<bool, ItemTreeError> {
        Ok(self.context.mode == CompilationMode::Test)
    }
}

fn profile_matches(attribute: nia_ast::ProfileKind, profile: BuildProfile) -> bool {
    matches!(
        (attribute, profile),
        (nia_ast::ProfileKind::Debug, BuildProfile::Debug)
            | (nia_ast::ProfileKind::Release, BuildProfile::Release)
    )
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ConditionError {
    span: Span,
    message: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum ConditionValue {
    Bool(bool),
    Int(u128),
    String(String),
}

struct ConditionEvaluator<'a> {
    values: SymbolMap<ConditionValue>,
    cpu: nia_target::CpuFeatures,
    symbols: Option<&'a dyn SymbolText>,
}

impl<'a> ConditionEvaluator<'a> {
    fn new(context: &ConditionContext, symbols: Option<&'a dyn SymbolText>) -> Self {
        let config = &context.target;
        let mut values = SymbolMap::default();
        values.insert(
            known::ARCH,
            ConditionValue::String(config.arch().name().to_string()),
        );
        values.insert(
            known::VENDOR,
            ConditionValue::String(config.vendor().to_string()),
        );
        values.insert(
            known::OS,
            ConditionValue::String(config.os().name().to_string()),
        );
        values.insert(known::ENV, ConditionValue::String(config.env().to_string()));
        values.insert(
            known::ENDIAN,
            ConditionValue::String(config.endian().name().to_string()),
        );
        values.insert(
            known::POINTER_WIDTH,
            ConditionValue::Int(u128::from(config.pointer_width())),
        );
        Self {
            values,
            cpu: context.cpu,
            symbols,
        }
    }

    /// Evaluates `hasFeature("name")`: whether the code may rely on the named
    /// CPU feature. A feature of another architecture is simply absent, so a
    /// condition can test an AArch64 feature while compiling for x86_64.
    fn eval_call(
        &self,
        span: Span,
        callee: nia_symbol::SymbolId,
        args: &[ConditionExpr],
    ) -> Result<ConditionValue, ConditionError> {
        if callee != known::HAS_FEATURE {
            return Err(ConditionError {
                span,
                message: format!(
                    "unknown condition function `{}`; the only one is `hasFeature`",
                    self.symbol_name(callee)
                ),
            });
        }
        let [arg] = args else {
            return Err(ConditionError {
                span,
                message: format!(
                    "`hasFeature` takes one CPU feature name, found {} arguments",
                    args.len()
                ),
            });
        };
        let ConditionValue::String(name) = self.eval(arg)? else {
            return Err(ConditionError {
                span: arg.span,
                message: "`hasFeature` takes a CPU feature name as a string".to_string(),
            });
        };
        let Some(feature) = nia_target::CpuFeature::parse(&name) else {
            let names = nia_target::CPU_FEATURES
                .iter()
                .map(|feature| format!("`{feature}`"))
                .collect::<Vec<_>>()
                .join(", ");
            return Err(ConditionError {
                span: arg.span,
                message: format!("unknown CPU feature `{name}`; CPU features are {names}"),
            });
        };
        Ok(ConditionValue::Bool(self.cpu.contains(feature)))
    }

    fn symbol_name(&self, symbol: nia_symbol::SymbolId) -> String {
        symbol_text_from_optional_resolver(self.symbols, symbol)
    }

    fn eval_bool(&self, expr: &ConditionExpr) -> Result<bool, ConditionError> {
        let value = self.eval(expr)?;
        match value {
            ConditionValue::Bool(value) => Ok(value),
            _ => Err(ConditionError {
                span: expr.span,
                message: "condition expression must evaluate to bool".to_string(),
            }),
        }
    }

    fn eval(&self, expr: &ConditionExpr) -> Result<ConditionValue, ConditionError> {
        match &expr.kind {
            ConditionExprKind::Bool(value) => Ok(ConditionValue::Bool(*value)),
            ConditionExprKind::Integer(text) => {
                let value =
                    nia_literals::eval_int_literal(text).map_err(|message| ConditionError {
                        span: expr.span,
                        message,
                    })?;
                Ok(ConditionValue::Int(value))
            }
            ConditionExprKind::String(text) => {
                let Some(value) = nia_literals::eval_string_literal_parts([text.as_str()]) else {
                    return Err(ConditionError {
                        span: expr.span,
                        message: "invalid condition string literal".to_string(),
                    });
                };
                Ok(ConditionValue::String(value))
            }
            ConditionExprKind::Ident(name) => {
                self.values
                    .get(name)
                    .cloned()
                    .ok_or_else(|| ConditionError {
                        span: expr.span,
                        message: format!("unknown condition name `{}`", self.symbol_name(*name)),
                    })
            }
            ConditionExprKind::Call { callee, args } => self.eval_call(expr.span, *callee, args),
            ConditionExprKind::Unary { op, expr: inner } => match op {
                ConditionUnaryOp::Not => Ok(ConditionValue::Bool(!self.eval_bool(inner)?)),
            },
            ConditionExprKind::Binary { lhs, op, rhs } => match op {
                ConditionBinaryOp::Eq => {
                    Ok(ConditionValue::Bool(self.eval(lhs)? == self.eval(rhs)?))
                }
                ConditionBinaryOp::Ne => {
                    Ok(ConditionValue::Bool(self.eval(lhs)? != self.eval(rhs)?))
                }
                ConditionBinaryOp::And => {
                    let lhs = self.eval_bool(lhs)?;
                    if !lhs {
                        return Ok(ConditionValue::Bool(false));
                    }
                    Ok(ConditionValue::Bool(self.eval_bool(rhs)?))
                }
                ConditionBinaryOp::Or => {
                    let lhs = self.eval_bool(lhs)?;
                    if lhs {
                        return Ok(ConditionValue::Bool(true));
                    }
                    Ok(ConditionValue::Bool(self.eval_bool(rhs)?))
                }
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use nia_ast::{ItemKind, Module, StmtKind};

    /// Host-independent target for tests whose conditions do not name one.
    fn test_target() -> TargetConfig {
        TargetConfig::parse("x86_64-unknown-linux").expect("maintained target")
    }

    fn context(
        target: &TargetConfig,
        profile: BuildProfile,
        mode: CompilationMode,
    ) -> ConditionContext {
        ConditionContext {
            target: *target,
            cpu: nia_target::CpuFeatures::baseline(*target),
            profile,
            mode,
        }
    }

    fn prune_module_for_target(module: Module, target: &TargetConfig) -> PruneResult {
        prune_module_for_target_with_profile_and_mode(
            module,
            target,
            BuildProfile::Debug,
            CompilationMode::Normal,
        )
    }

    fn prune_module_for_target_with_profile_and_mode(
        module: Module,
        target: &TargetConfig,
        profile: BuildProfile,
        mode: CompilationMode,
    ) -> PruneResult {
        prune_item_tree(
            &ModuleItemTree::from_owned_module(module),
            &context(target, profile, mode),
            None,
        )
    }

    #[test]
    fn condition_vocabulary_matches_the_language_specification() {
        // Mirrors the target table in `docs/reference/platform-support.md`.
        let expected = [
            ("x86_64-unknown-linux", "x86_64", "unknown", "linux", "", 64),
            ("x86-unknown-linux", "x86", "unknown", "linux", "", 32),
            (
                "aarch64-unknown-linux",
                "aarch64",
                "unknown",
                "linux",
                "",
                64,
            ),
            (
                "x86_64-pc-windows-msvc",
                "x86_64",
                "pc",
                "windows",
                "msvc",
                64,
            ),
            ("x86_64-apple-macos", "x86_64", "apple", "macos", "", 64),
            ("aarch64-apple-macos", "aarch64", "apple", "macos", "", 64),
            (
                "aarch64-pc-windows-msvc",
                "aarch64",
                "pc",
                "windows",
                "msvc",
                64,
            ),
        ];
        assert_eq!(expected.len(), nia_target::SUPPORTED_TARGETS.len());
        for (name, arch, vendor, os, env, width) in expected {
            let target = TargetConfig::parse(name).expect("maintained target");
            let evaluator = ConditionEvaluator::new(
                &context(&target, BuildProfile::Debug, CompilationMode::Normal),
                None,
            );
            let string = |symbol| match evaluator.values.get(&symbol) {
                Some(ConditionValue::String(value)) => value.clone(),
                other => panic!("{name}: {other:?}"),
            };
            assert_eq!(string(known::ARCH), arch, "{name}");
            assert_eq!(string(known::VENDOR), vendor, "{name}");
            assert_eq!(string(known::OS), os, "{name}");
            assert_eq!(string(known::ENV), env, "{name}");
            assert_eq!(string(known::ENDIAN), "little", "{name}");
            assert!(
                matches!(
                    evaluator.values.get(&known::POINTER_WIDTH),
                    Some(ConditionValue::Int(value)) if *value == width
                ),
                "{name}"
            );
        }
    }

    #[test]
    fn pruning_without_conditional_statements_shares_item_payloads() {
        let (module, errors) =
            nia_parser::parse_module("fun first() i32 { 1 }\nfun second() i32 { 2 }");
        assert!(errors.is_empty(), "{errors:?}");
        let tree = ModuleItemTree::from_owned_module(module);
        let original = tree.items.shared_items().collect::<Vec<_>>();

        let pruned = prune_item_tree(
            &tree,
            &context(&test_target(), BuildProfile::Debug, CompilationMode::Normal),
            None,
        );
        let active = pruned
            .active_item_tree
            .items
            .shared_items()
            .collect::<Vec<_>>();

        assert!(Arc::ptr_eq(&original[0], &active[0]));
        assert!(Arc::ptr_eq(&original[1], &active[1]));
    }

    #[test]
    fn conditional_statement_pruning_replaces_only_affected_payload() {
        let (module, errors) = nia_parser::parse_module(
            r#"
fun unchanged() i32 { 1 }
fun changed() i32 {
    @[if false]
    _ = 0;
    2
}
"#,
        );
        assert!(errors.is_empty(), "{errors:?}");
        let tree = ModuleItemTree::from_owned_module(module);
        let original = tree.items.shared_items().collect::<Vec<_>>();

        let pruned = prune_item_tree(
            &tree,
            &context(&test_target(), BuildProfile::Debug, CompilationMode::Normal),
            None,
        );
        let active = pruned
            .active_item_tree
            .items
            .shared_items()
            .collect::<Vec<_>>();

        assert!(Arc::ptr_eq(&original[0], &active[0]));
        assert!(!Arc::ptr_eq(&original[1], &active[1]));
    }

    #[test]
    fn conditional_statement_pruning_updates_active_item_tree_bodies() {
        let (module, errors) = nia_parser::parse_module(
            r#"
fun main() i32 {
    @[if false]
    _ = missing_name;
    1
}
"#,
        );
        assert!(errors.is_empty(), "{errors:?}");

        let pruned = prune_module_for_target(module, &test_target());
        assert!(pruned.diagnostics.is_empty(), "{:?}", pruned.diagnostics);

        let active_module = pruned.active_item_tree.to_module();
        let ItemKind::Function(active_function) = &active_module.items[0].kind else {
            panic!("expected function item");
        };
        let active_body = active_function.body.as_ref().expect("expected body");
        assert!(active_body.stmts.is_empty());
    }

    #[test]
    fn selected_conditional_statement_remains_in_active_item_tree_body() {
        let (module, errors) = nia_parser::parse_module(
            r#"
fun main() i32 {
    @[if true]
    _ = 0;
    1
}
"#,
        );
        assert!(errors.is_empty(), "{errors:?}");

        let pruned = prune_module_for_target(module, &test_target());
        assert!(pruned.diagnostics.is_empty(), "{:?}", pruned.diagnostics);

        let active_module = pruned.active_item_tree.to_module();
        let ItemKind::Function(active_function) = &active_module.items[0].kind else {
            panic!("expected function item");
        };
        let active_body = active_function.body.as_ref().expect("expected body");
        assert_eq!(active_body.stmts.len(), 1);
        assert!(matches!(active_body.stmts[0].kind, StmtKind::Expr(_)));
    }

    #[test]
    fn profile_and_test_pruning_are_independent() {
        let (module, errors) = nia_parser::parse_module(
            r#"
@[debug]
fun debugOnly() () {}
@[release]
fun releaseOnly() () {}
@[test]
fun testOnly() () {}
@[debug]
@[test]
fun debugTestOnly() () {}
@[release]
@[test]
fun releaseTestOnly() () {}
"#,
        );
        assert!(errors.is_empty(), "{errors:?}");
        for (profile, mode, expected) in [
            (
                BuildProfile::Debug,
                CompilationMode::Normal,
                &["debugOnly"][..],
            ),
            (
                BuildProfile::Release,
                CompilationMode::Normal,
                &["releaseOnly"][..],
            ),
            (
                BuildProfile::Debug,
                CompilationMode::Test,
                &["debugOnly", "testOnly", "debugTestOnly"][..],
            ),
            (
                BuildProfile::Release,
                CompilationMode::Test,
                &["releaseOnly", "testOnly", "releaseTestOnly"][..],
            ),
        ] {
            let active = prune_module_for_target_with_profile_and_mode(
                module.clone(),
                &test_target(),
                profile,
                mode,
            )
            .active_item_tree
            .to_module();
            assert_eq!(
                active
                    .items
                    .iter()
                    .map(|item| match &item.kind {
                        ItemKind::Function(function) => function.name,
                        _ => panic!("expected function"),
                    })
                    .collect::<Vec<_>>(),
                expected
                    .iter()
                    .map(
                        |name| nia_symbol::SymbolId::from_stable_hash(nia_symbol::stable_hash(
                            name
                        ))
                    )
                    .collect::<Vec<_>>()
            );
        }
    }

    /// Names of the functions that survive pruning `source` at `cpu`.
    fn active_functions_at(source: &str, target: &str, cpu: nia_target::CpuLevel) -> Vec<String> {
        let (module, errors) = nia_parser::parse_module(source);
        assert!(errors.is_empty(), "{errors:?}");
        let target = TargetConfig::parse(target).expect("maintained target");
        let context = ConditionContext {
            target,
            cpu: nia_target::CpuFeatures::for_level(target, cpu).expect("named level"),
            profile: BuildProfile::Debug,
            mode: CompilationMode::Normal,
        };
        let pruned = prune_item_tree(&ModuleItemTree::from_owned_module(module), &context, None);
        assert!(pruned.diagnostics.is_empty(), "{:?}", pruned.diagnostics);
        let names = ["wide", "narrow", "vector", "neon", "scalar", "avx512"];
        pruned
            .active_item_tree
            .to_module()
            .items
            .iter()
            .map(|item| match &item.kind {
                ItemKind::Function(function) => names
                    .iter()
                    .find(|name| {
                        function.name
                            == nia_symbol::SymbolId::from_stable_hash(nia_symbol::stable_hash(name))
                    })
                    .expect("known function")
                    .to_string(),
                _ => panic!("expected function"),
            })
            .collect()
    }

    #[test]
    fn has_feature_tests_the_features_of_the_cpu_level() {
        let source = r#"
@[if hasFeature("avx2")]
fun wide() () {}

@[if hasFeature("ssse3") and not hasFeature("avx2")]
fun narrow() () {}

@[if arch == "x86_64"]
@[if hasFeature("sse4_2") or hasFeature("neon")]
fun vector() () {}

@[if hasFeature("neon")]
fun neon() () {}

@[if not hasFeature("ssse3")]
fun scalar() () {}

@[if hasFeature("avx512bw")]
fun avx512() () {}
"#;
        use nia_target::CpuLevel;
        let at = |target, cpu| active_functions_at(source, target, cpu);
        assert_eq!(at("x86_64-unknown-linux", CpuLevel::Baseline), ["scalar"]);
        assert_eq!(
            at("x86_64-unknown-linux", CpuLevel::X86_64V2),
            ["narrow", "vector"]
        );
        assert_eq!(
            at("x86_64-unknown-linux", CpuLevel::X86_64V3),
            ["wide", "vector"]
        );
        assert_eq!(
            at("x86_64-unknown-linux", CpuLevel::X86_64V4),
            ["wide", "vector", "avx512"]
        );
        // The macOS x86_64 baseline already has SSSE3.
        assert_eq!(at("x86_64-apple-macos", CpuLevel::Baseline), ["narrow"]);
        // An x86 feature is absent on AArch64 rather than an error, and the
        // stacked `@[if arch == "x86_64"]` removes `vector` despite NEON.
        assert_eq!(
            at("aarch64-unknown-linux", CpuLevel::Baseline),
            ["neon", "scalar"]
        );
    }

    #[test]
    fn has_feature_rejects_malformed_calls() {
        let reject = |condition: &str, expected: &str| {
            let (module, errors) =
                nia_parser::parse_module(&format!("@[if {condition}]\nfun f() () {{}}\n"));
            assert!(errors.is_empty(), "{condition}: {errors:?}");
            let pruned = prune_module_for_target(module, &test_target());
            assert_eq!(
                pruned.diagnostics.len(),
                1,
                "{condition}: {:?}",
                pruned.diagnostics
            );
            assert!(
                pruned.diagnostics[0].summary.contains(expected),
                "{condition}: {}",
                pruned.diagnostics[0].summary
            );
        };
        reject(
            r#"hasFeature("sse4.2")"#,
            "unknown CPU feature `sse4.2`; CPU features are `sse2`, `sse3`",
        );
        // Without a symbol table the name prints as an unresolved symbol.
        reject("hasFeature(avx2)", "unknown condition name `");
        reject(
            "hasFeature(1)",
            "`hasFeature` takes a CPU feature name as a string",
        );
        reject(
            r#"hasFeature("avx", "avx2")"#,
            "`hasFeature` takes one CPU feature name, found 2 arguments",
        );
        reject("hasFeature()", "found 0 arguments");
        reject(r#"hasCpu("avx2")"#, "; the only one is `hasFeature`");
    }

    #[test]
    fn duplicate_profile_and_test_attributes_are_rejected() {
        for source in [
            "@[debug]\n@[debug]\nfun duplicate() () {}",
            "@[debug]\n@[release]\nfun conflicting() () {}",
            "@[test]\n@[test]\nfun duplicate() () {}",
        ] {
            let (module, errors) = nia_parser::parse_module(source);
            assert!(errors.is_empty(), "{errors:?}");
            let pruned = prune_module_for_target_with_profile_and_mode(
                module,
                &test_target(),
                BuildProfile::Debug,
                CompilationMode::Test,
            );
            assert_eq!(pruned.diagnostics.len(), 1, "{source}");
        }
    }

    #[test]
    fn target_identity_selects_items_for_simulated_ilp32_big_endian_target() {
        let (module, errors) = nia_parser::parse_module(
            r#"
@[if arch == "x86" and os == "linux" and endian == "little" and pointerWidth == 32]
fun selected() i32 { 1 }

@[if arch == "x86_64" or pointerWidth == 64]
fun rejected() i32 { 2 }
"#,
        );
        assert!(errors.is_empty(), "{errors:?}");

        let config = TargetConfig::parse("x86-unknown-linux").expect("maintained target");
        let pruned = prune_module_for_target(module, &config);
        assert!(pruned.diagnostics.is_empty(), "{:?}", pruned.diagnostics);

        let active_module = pruned.active_item_tree.to_module();
        assert_eq!(active_module.items.len(), 1);
        assert!(matches!(active_module.items[0].kind, ItemKind::Function(_)));
    }

    #[test]
    fn condition_evaluation_short_circuits_unknown_names() {
        let (module, errors) = nia_parser::parse_module(
            r#"
@[if false and missing_target_name]
fun hidden() i32 { 1 }

@[if true or missing_target_name]
fun visible() i32 { 2 }
"#,
        );
        assert!(errors.is_empty(), "{errors:?}");

        let pruned = prune_module_for_target(module, &test_target());
        assert!(pruned.diagnostics.is_empty(), "{:?}", pruned.diagnostics);
        let active_module = pruned.active_item_tree.to_module();
        assert_eq!(active_module.items.len(), 1);
        assert!(matches!(active_module.items[0].kind, ItemKind::Function(_)));
    }

    #[test]
    fn condition_type_mismatch_is_reported_as_target_diagnostic() {
        let (module, errors) = nia_parser::parse_module(
            r#"
@[if pointerWidth]
fun invalid() i32 { 1 }
"#,
        );
        assert!(errors.is_empty(), "{errors:?}");

        let pruned = prune_module_for_target(module, &test_target());
        assert_eq!(pruned.active_item_tree.to_module().items.len(), 0);
        assert_eq!(pruned.diagnostics.len(), 1);
        assert!(pruned.diagnostics[0].summary.contains("condition"));
    }
}
