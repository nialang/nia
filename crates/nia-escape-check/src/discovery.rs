//! Discovers every callable body reachable through typed function IR.

use std::collections::HashMap;

use nia_body_ir::{
    PlaceBase, PlaceElem, TypedArrayElements, TypedAtomic, TypedBody, TypedCallee, TypedExpr,
    TypedExprKind, TypedMatchArmBody, TypedMemoryIntrinsicSource, TypedPlace, TypedStmtKind,
};

use super::{CallableBody, CallableKey};

/// Adds nested closures to the same analysis graph as their owning function.
pub(super) fn collect_body_closures<'a>(
    body: &'a TypedBody,
    callables: &mut HashMap<CallableKey, CallableBody<'a>>,
) {
    visit_body(body, &mut |expr| register_closure(expr, callables));
}

/// Collects closure bodies and flags expressions that can introduce a stack
/// address. If none exist, the local provenance analysis cannot find an escape.
pub(super) fn collect_stack_address_sources<'a>(
    body: &'a TypedBody,
    type_store: &nia_ty::TypeStore,
    callables: &mut HashMap<CallableKey, CallableBody<'a>>,
) -> bool {
    let mut possible = false;
    visit_body(body, &mut |expr| {
        possible |= super::stack_address_operand(expr, type_store).is_some();
        register_closure(expr, callables);
    });
    possible
}

fn register_closure<'a>(
    expr: &'a TypedExpr,
    callables: &mut HashMap<CallableKey, CallableBody<'a>>,
) {
    if let TypedExprKind::Closure {
        closure_id,
        captures,
        params,
        body,
    } = &expr.kind
    {
        callables.insert(
            CallableKey::Closure(*closure_id),
            CallableBody {
                captures: captures.iter().map(|capture| capture.local_id).collect(),
                params: params.clone(),
                body,
            },
        );
    }
}

fn visit_body<'a>(body: &'a TypedBody, visit: &mut impl FnMut(&'a TypedExpr)) {
    for stmt in &body.stmts {
        visit_stmt(stmt, visit);
    }
    if let Some(tail) = &body.tail {
        visit_expr(tail, visit);
    }
}

fn visit_stmt<'a>(stmt: &'a nia_body_ir::TypedStmt, visit: &mut impl FnMut(&'a TypedExpr)) {
    match &stmt.kind {
        TypedStmtKind::Binding(binding) => {
            if let Some(value) = &binding.value {
                visit_expr(value, visit);
            }
        }
        TypedStmtKind::PatternBinding(binding) => {
            visit_pattern(&binding.pattern, visit);
            visit_expr(&binding.value, visit);
        }
        TypedStmtKind::Expr(expr)
        | TypedStmtKind::Return(Some(expr))
        | TypedStmtKind::Defer(expr) => visit_expr(expr, visit),
        TypedStmtKind::ForIn(for_in) => {
            visit_pattern(&for_in.pattern, visit);
            visit_expr(&for_in.iter, visit);
            visit_body(&for_in.body, visit);
        }
        TypedStmtKind::While(while_stmt) => {
            visit_expr(&while_stmt.cond, visit);
            visit_body(&while_stmt.body, visit);
        }
        TypedStmtKind::Loop(loop_stmt) => visit_body(&loop_stmt.body, visit),
        TypedStmtKind::Return(None) | TypedStmtKind::Break | TypedStmtKind::Continue => {}
    }
}

fn visit_expr<'a>(expr: &'a TypedExpr, visit: &mut impl FnMut(&'a TypedExpr)) {
    visit(expr);
    match &expr.kind {
        TypedExprKind::Closure { captures, body, .. } => {
            for capture in captures {
                visit_expr(&capture.value, visit);
            }
            visit_body(body, visit);
        }
        TypedExprKind::FunctionCallable { function } => visit_expr(function, visit),
        TypedExprKind::EnumVariant { fields, .. } | TypedExprKind::Tuple(fields) => {
            for field in fields {
                visit_expr(field, visit);
            }
        }
        TypedExprKind::Range(range) => {
            for bound in range.start.iter().chain(&range.end) {
                visit_expr(bound, visit);
            }
        }
        TypedExprKind::InlineAsm(asm) => {
            for input in &asm.inputs {
                visit_expr(&input.value, visit);
            }
            for output in &asm.outputs {
                visit_place(&output.place, visit);
            }
        }
        TypedExprKind::MemoryIntrinsic(intrinsic) => {
            visit_expr(&intrinsic.dest, visit);
            match &intrinsic.source {
                TypedMemoryIntrinsicSource::Slice(source)
                | TypedMemoryIntrinsicSource::Byte(source) => visit_expr(source, visit),
            }
        }
        TypedExprKind::Atomic(atomic) => match atomic {
            TypedAtomic::Load { ptr, .. } => visit_expr(ptr, visit),
            TypedAtomic::Store { ptr, value, .. } | TypedAtomic::Rmw { ptr, value, .. } => {
                visit_expr(ptr, visit);
                visit_expr(value, visit);
            }
            TypedAtomic::Cmpxchg {
                ptr,
                expected,
                desired,
                ..
            } => {
                visit_expr(ptr, visit);
                visit_expr(expected, visit);
                visit_expr(desired, visit);
            }
            TypedAtomic::Fence { .. } => {}
        },
        TypedExprKind::CharFromU32 { value: ptr }
        | TypedExprKind::StaticArrayPointer { array: ptr, .. }
        | TypedExprKind::OptionalSome { expr: ptr }
        | TypedExprKind::ErrorOk { expr: ptr }
        | TypedExprKind::ErrorErr { expr: ptr }
        | TypedExprKind::Try { expr: ptr, .. }
        | TypedExprKind::Discard(ptr)
        | TypedExprKind::Cast { expr: ptr, .. }
        | TypedExprKind::TraitObjectUpcast { expr: ptr, .. }
        | TypedExprKind::TraitObjectCoercion { expr: ptr, .. }
        | TypedExprKind::CallableCoercion { state: ptr, .. }
        | TypedExprKind::Unary { expr: ptr, .. }
        | TypedExprKind::Field { lhs: ptr, .. }
        | TypedExprKind::TupleField { lhs: ptr, .. } => visit_expr(ptr, visit),
        TypedExprKind::Binary {
            lhs: vector,
            rhs: index,
            ..
        }
        | TypedExprKind::Index { lhs: vector, index } => {
            visit_expr(vector, visit);
            visit_expr(index, visit);
        }
        TypedExprKind::Intrinsic { args, .. } => {
            for arg in args {
                visit_expr(arg, visit);
            }
        }
        TypedExprKind::ArrayLiteral { elems } => match elems {
            TypedArrayElements::List(elems) => {
                for elem in elems {
                    visit_expr(elem, visit);
                }
            }
            TypedArrayElements::Repeat { value, .. } => visit_expr(value, visit),
        },
        TypedExprKind::StructLiteral { fields, .. } => {
            for field in fields {
                visit_expr(&field.value, visit);
            }
        }
        TypedExprKind::UnionLiteral { field, .. } => visit_expr(&field.value, visit),
        TypedExprKind::UnionStorageLiteral { relocations, .. } => {
            for relocation in relocations {
                visit_expr(&relocation.pointee, visit);
            }
        }
        TypedExprKind::Assign { place, rhs, .. } => {
            visit_place(place, visit);
            visit_expr(rhs, visit);
        }
        TypedExprKind::Call { callee, args } => {
            visit_callee(callee, visit);
            for arg in args {
                visit_expr(arg, visit);
            }
        }
        TypedExprKind::Slice { lhs, range, .. } => {
            visit_expr(lhs, visit);
            for bound in range.start.iter().chain(&range.end) {
                visit_expr(bound, visit);
            }
        }
        TypedExprKind::Block(body) => visit_body(body, visit),
        TypedExprKind::If {
            cond,
            then_branch,
            else_branch,
        } => {
            visit_expr(cond, visit);
            visit_body(then_branch, visit);
            if let Some(branch) = else_branch {
                visit_expr(branch, visit);
            }
        }
        TypedExprKind::IfPattern(pattern) => {
            visit_expr(&pattern.target, visit);
            visit_pattern(&pattern.pattern, visit);
            visit_body(&pattern.then_branch, visit);
            if let Some(branch) = &pattern.else_branch {
                visit_expr(branch, visit);
            }
        }
        TypedExprKind::IfPatternChain(chain) => {
            for clause in &chain.clauses {
                match clause {
                    nia_body_ir::TypedIfPatternClause::Pattern { target, pattern } => {
                        visit_expr(target, visit);
                        visit_pattern(pattern, visit);
                    }
                    nia_body_ir::TypedIfPatternClause::Condition(condition) => {
                        visit_expr(condition, visit)
                    }
                }
            }
            visit_body(&chain.then_branch, visit);
            if let Some(branch) = &chain.else_branch {
                visit_expr(branch, visit);
            }
        }
        TypedExprKind::Match(matched) => {
            visit_expr(&matched.target, visit);
            for arm in &matched.arms {
                for pattern in &arm.patterns {
                    visit_pattern(pattern, visit);
                }
                match &arm.body {
                    TypedMatchArmBody::Expr(expr) => visit_expr(expr, visit),
                    TypedMatchArmBody::Stmt(stmt) => visit_stmt(stmt, visit),
                    TypedMatchArmBody::Block(body) => visit_body(body, visit),
                }
            }
        }
        TypedExprKind::Error
        | TypedExprKind::Integer(_)
        | TypedExprKind::Float(_)
        | TypedExprKind::String(_)
        | TypedExprKind::ByteString(_)
        | TypedExprKind::Char(_)
        | TypedExprKind::ByteChar(_)
        | TypedExprKind::Bool(_)
        | TypedExprKind::Null
        | TypedExprKind::Local(_)
        | TypedExprKind::Global(_)
        | TypedExprKind::ConstGeneric(_)
        | TypedExprKind::AssociatedConstProjection(_)
        | TypedExprKind::Function(_)
        | TypedExprKind::EnumConstructor(_)
        | TypedExprKind::FunctionInstance { .. }
        | TypedExprKind::BuiltinValue(_)
        | TypedExprKind::CallerLocation(_)
        | TypedExprKind::CurrentPackage { .. }
        | TypedExprKind::Trap => {}
        TypedExprKind::ClosureFunctionPointer { closure, .. } => visit_expr(closure, visit),
    }
}

fn visit_pattern<'a>(
    pattern: &'a nia_body_ir::TypedPattern,
    visit: &mut impl FnMut(&'a TypedExpr),
) {
    match &pattern.kind {
        nia_body_ir::TypedPatternKind::Pointer(inner)
        | nia_body_ir::TypedPatternKind::MutPointer(inner)
        | nia_body_ir::TypedPatternKind::OptionalSome(inner)
        | nia_body_ir::TypedPatternKind::ErrorOk(inner)
        | nia_body_ir::TypedPatternKind::ErrorErr(inner) => visit_pattern(inner, visit),
        nia_body_ir::TypedPatternKind::Tuple(patterns)
        | nia_body_ir::TypedPatternKind::Nominal {
            fields: patterns, ..
        } => {
            for pattern in patterns {
                visit_pattern(pattern, visit);
            }
        }
        nia_body_ir::TypedPatternKind::Expr(expr) => visit_expr(expr, visit),
        nia_body_ir::TypedPatternKind::Range { start, end, .. } => {
            visit_expr(start, visit);
            visit_expr(end, visit);
        }
        nia_body_ir::TypedPatternKind::Wildcard
        | nia_body_ir::TypedPatternKind::Bind { .. }
        | nia_body_ir::TypedPatternKind::OptionalNull
        | nia_body_ir::TypedPatternKind::CheckedInt { .. }
        | nia_body_ir::TypedPatternKind::CheckedIntRange { .. } => {}
    }
}

fn visit_place<'a>(place: &'a TypedPlace, visit: &mut impl FnMut(&'a TypedExpr)) {
    if let PlaceBase::Deref(expr) = &place.base {
        visit_expr(expr, visit);
    }
    for elem in &place.elems {
        if let PlaceElem::Index(expr) = elem {
            visit_expr(expr, visit);
        }
    }
}

fn visit_callee<'a>(callee: &'a TypedCallee, visit: &mut impl FnMut(&'a TypedExpr)) {
    match callee {
        TypedCallee::Tracked { callee, .. } => visit_callee(callee, visit),
        TypedCallee::Closure(expr)
        | TypedCallee::Callable(expr)
        | TypedCallee::FunctionPointer(expr) => visit_expr(expr, visit),
        TypedCallee::Method { receiver, .. }
        | TypedCallee::TraitMethod { receiver, .. }
        | TypedCallee::DynamicTraitMethod { receiver, .. }
        | TypedCallee::BuiltinMethod { receiver, .. }
        | TypedCallee::BuiltinTraitMethodCall(nia_body_ir::BuiltinTraitMethodCall {
            receiver,
            ..
        }) => visit_expr(receiver, visit),
        TypedCallee::Function(_)
        | TypedCallee::FunctionInstance { .. }
        | TypedCallee::TraitAssociatedFunction { .. }
        | TypedCallee::BuiltinOperator(_) => {}
    }
}
