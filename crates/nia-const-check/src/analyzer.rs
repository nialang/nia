// SPDX-License-Identifier: GPL-3.0-or-later
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use crate::{
    ConstArmType, ConstArrayLengths, ConstCheck, ConstDiagnostics, ConstEnumValues, ConstInput,
    ConstKey, ConstProgramContext, ConstTypedFacts, ConstValue, ConstValueType, ConstValues,
    TypedConstValue, resolved_pattern_local_id,
    support::{
        const_string_to_char_array, enum_next_value, float_literal_suffix_ty,
        int_const_in_i128_range, integer_literal_suffix_ty, is_float_primitive,
        primitive_integer_layout, primitive_integer_range_for_target,
    },
};
use nia_const_eval::{
    ConstAbiType, ConstAllocationId, ConstEndianness, ConstError, ConstPointerValue,
};
use nia_const_ir::{
    ConstAssignOp, ConstBinaryOp, ConstEnumPatternFields, ConstNameResolution,
    ConstNamedPatternField, ConstStringLiteral, ConstUnaryOp, ResolvedConstArrayElements,
    ResolvedConstArrayElementsKind, ResolvedConstAssign, ResolvedConstAssociatedTarget,
    ResolvedConstBlock, ResolvedConstEnum, ResolvedConstExpr, ResolvedConstExprKind,
    ResolvedConstFieldInit, ResolvedConstGenericArg, ResolvedConstMatch, ResolvedConstMatchArmBody,
    ResolvedConstMatchArmBodyKind, ResolvedConstModule, ResolvedConstPattern,
    ResolvedConstPatternBinding, ResolvedConstPatternKind, ResolvedConstStmtKind,
};
use nia_defs::{DefCollection, DefId, DefKind};
use nia_diagnostic::{Diagnostic, TraitObligationExplanationKind, codes, explain_trait_obligation};
use nia_ids::{
    BuiltinFunction, GlobalConstExprId, GlobalDefId, InternedTyId, LayoutBuiltin, LocalId,
    ModuleId, ValueBuiltin,
};
use nia_item_signatures::{
    FunctionSignature, GenericParamSignatureKind, ItemSignatures, ProgramTraitImplSignature,
    WherePredicateSignature,
};
use nia_local_resolve::LocalResolution;
use nia_provider_summary::{ProviderDemand, ProviderRequest, ProviderTypeArgument};
use nia_sema::{
    ArityCheck, ArrayLiteralLenCheck, FieldSetCheck, NamedField, check_array_literal_len,
    check_exact_arity, check_required_field_set, check_value_field_set,
};
use nia_sema_ir::{AssociatedConstProjection, BuiltinAssociatedValue, SemanticUseTable};
use nia_source::SourcePath;
use nia_span::Span;
use nia_symbol::{SymbolId, SymbolMap, ToSymbolId, symbol_text_or_unresolved};
use nia_target::TargetConfig;
use nia_trait_solve::{TraitGoal, TraitResolution, TraitSolverContext};
use nia_ty::{
    ArrayLenTy, ConstGenericArg, ConstGenericValue, IntConst, PrimitiveTy, RangeTyKind, TraitId,
    TyKind, TypeStoreAppend,
};
use nia_value_resolve::ValueResolution;

mod aggregate_literals;
mod array_literals;
mod computations;
mod context;
pub use computations::{
    evaluate_const_computation, evaluate_const_generic_arg, scalar_const_generic_value,
};
mod env_impl;
mod expr_types;
mod generics;
mod indexing;
mod match_patterns;
mod symbolic;
pub use symbolic::classify_symbolic_const_expr;
mod traits;
mod ty_substitution;
mod type_infer;

#[derive(Debug, Clone, Default)]
/// Type context inherited by a standalone const-expression query.
///
/// Frames are ordered outermost to innermost. A frame with `module_id` marks a
/// function boundary; locals and substitutions below the nearest such boundary
/// are caller state and are not visible while typing the callee.
pub struct TypedConstFrame {
    /// Module boundary for this frame; `None` denotes a lexical scope.
    pub module_id: Option<ModuleId>,
    /// Function identity at an execution boundary.
    pub function_id: Option<GlobalDefId>,
    /// Locals visible in this frame.
    pub local_types: HashMap<LocalId, ConstValueType>,
    /// Type substitutions active in this frame.
    pub type_substitutions: SymbolMap<InternedTyId>,
    /// Const-generic substitutions active in this frame.
    pub const_substitutions: SymbolMap<ConstGenericArg>,
}

#[derive(Debug)]
/// All semantic inputs needed to type one already-resolved const expression.
///
/// This query-shaped input avoids rerunning whole-module const analysis for
/// callers such as body checking and generic call instantiation.
pub struct TypedConstQueryInput<'a> {
    /// Resolved const IR for the module being queried.
    pub module: &'a ResolvedConstModule,
    /// Definition identities used by name and item lookup.
    pub defs: &'a DefCollection,
    /// Value-resolution identities for globals and associated values.
    pub values: &'a ValueResolution,
    /// Resolved local identities used by bindings and assignments.
    pub locals: &'a LocalResolution,
    /// Semantic use information needed for resolved references.
    pub semantic_uses: &'a SemanticUseTable,
    /// Symbol table used to render stable diagnostic names.
    pub symbols: &'a nia_symbol_table::SymbolTable,
    /// Lowered type information for runtime representation checks.
    pub lowered: &'a nia_type_lower::TypeLowering,
    /// Function and item signatures used during generic inference.
    pub signatures: &'a ItemSignatures,
    /// Interned type store used by the analyzer.
    pub type_store: &'a nia_ty::TypeStore,
    /// Normalized type relations used by assignability and trait queries.
    pub normalization: &'a nia_type_normalize::TypeNormalization,
    /// Target layout and primitive-width configuration.
    pub target: &'a TargetConfig,
    /// Source path attached to diagnostics from this module.
    pub source_path: &'a SourcePath,
    /// Exact source text used to materialize source coordinates.
    pub source_text: &'a str,
    /// Optional cross-module providers used by const evaluation.
    pub program: ConstProgramContext<'a>,
    /// Values already computed for the current module.
    pub typed_values: &'a HashMap<ConstKey, TypedConstValue>,
    /// Array lengths computed by the prerequisite phase.
    pub array_lengths: &'a HashMap<GlobalConstExprId, u64>,
    /// Active lexical and function frames for standalone expression queries.
    pub frames: &'a [TypedConstFrame],
}

#[derive(Debug, Clone, Default)]
/// Concrete type and value arguments inferred for a const function call.
pub struct ConstGenericInstantiation {
    /// Inferred type-parameter substitutions.
    pub type_substitutions: SymbolMap<InternedTyId>,
    /// Inferred const-parameter substitutions.
    pub const_substitutions: SymbolMap<ConstGenericArg>,
}

#[derive(Debug, Clone)]
pub(crate) struct ResolvedConstCallee {
    pub function_id: GlobalDefId,
    pub receiver: Option<Box<ResolvedConstExpr>>,
    pub target_instantiation: ConstGenericInstantiation,
}

pub(crate) enum ResolvedConstCalleeSelection {
    NoMatch,
    Unique(ResolvedConstCallee),
    Ambiguous,
}

pub(crate) struct ConstFunctionInstantiationInput<'a> {
    pub signature_module_id: ModuleId,
    pub signature: &'a FunctionSignature,
    pub generic_args: &'a [ResolvedConstGenericArg],
    pub arg_exprs: &'a [ResolvedConstExpr],
    pub expected_return: Option<InternedTyId>,
    pub initial: ConstGenericInstantiation,
}

/// Semantic evidence survives instantiation failure without parsing a message.
/// Only a return/expected-type disagreement can be owned by the surrounding
/// body type check; failed bounds, arguments and execution remain independent.
pub(crate) enum ConstInstantiationError {
    Other(ConstError),
    ReturnTypeMismatch(Span),
}

impl From<ConstError> for ConstInstantiationError {
    fn from(error: ConstError) -> Self {
        Self::Other(error)
    }
}

impl From<ConstInstantiationError> for ConstError {
    fn from(error: ConstInstantiationError) -> Self {
        match error {
            ConstInstantiationError::Other(error) => error,
            ConstInstantiationError::ReturnTypeMismatch(span) => Self {
                span,
                message: "const call return type does not match expected type".to_owned(),
            },
        }
    }
}

/// Infers omitted generic arguments for a resolved const function call.
///
/// Explicit arguments are validated against the signature. With no explicit
/// arguments, inference combines the expected return type with every available
/// argument type and rejects missing or conflicting substitutions.
pub fn instantiate_resolved_const_function_generics(
    input: TypedConstQueryInput<'_>,
    span: Span,
    signature_module_id: ModuleId,
    signature: &FunctionSignature,
    generic_args: &[ResolvedConstGenericArg],
    arg_exprs: &[ResolvedConstExpr],
    expected_return: Option<InternedTyId>,
) -> Result<ConstGenericInstantiation, ConstError> {
    let mut analyzer = Analyzer::for_typed_query(input);
    analyzer
        .instantiate_resolved_function_generics(
            span,
            ConstFunctionInstantiationInput {
                signature_module_id,
                signature,
                generic_args,
                arg_exprs,
                expected_return,
                initial: ConstGenericInstantiation::default(),
            },
        )
        .map_err(Into::into)
}

/// Infers the semantic value type of one resolved const expression.
///
/// Literal-only values retain a [`ConstValueType`] such as `Int` until an
/// expected runtime type provides the representation required by execution.
pub fn infer_resolved_const_expr_type(
    input: TypedConstQueryInput<'_>,
    expr: &ResolvedConstExpr,
    expected: Option<InternedTyId>,
) -> nia_ice::IceResult<Option<ConstValueType>> {
    let mut analyzer = Analyzer::for_typed_query(input);
    let result = analyzer.resolved_const_expr_type(expr, expected);
    analyzer.finish(result)
}

#[derive(Debug)]
/// Value, diagnostics and provider dependencies of one standalone const query.
pub struct ConstExprEvaluation {
    /// Original source of an execution failure before call frames were unwound.
    pub error_source: Option<SourcePath>,
    /// Evaluation result, retaining source errors independently of diagnostics.
    pub value: Result<ConstValue, ConstError>,
    /// Semantic errors found while typing and executing the expression.
    pub diagnostics: Vec<Diagnostic>,
    /// Provider facts required by the selected const calls.
    pub provider_demands: HashSet<ProviderDemand>,
    /// An error in `value` was already reported: in `diagnostics`, when the
    /// expression did not type, or at the root of a constant it read whose
    /// evaluation failed. The caller does not report it again.
    pub error_reported: bool,
}

/// Evaluates a body-checking const query with the module analyzer's memory,
/// typing and call semantics. No separate snapshot interpreter is required.
pub fn evaluate_resolved_const_expr(
    input: TypedConstQueryInput<'_>,
    expr: &ResolvedConstExpr,
) -> nia_ice::IceResult<ConstExprEvaluation> {
    let mut analyzer = Analyzer::for_typed_query(input);
    analyzer
        .resolved_expr_facts
        .push(ResolvedConstExprFacts::default());
    let _ = analyzer.resolved_const_expr_type(expr, None);
    // As for an initializer: an expression is executable only after it types.
    // What typing found is the report; executing would find it again.
    let typed = !analyzer.diagnostics.has_errors_since(0);
    let value = if typed {
        nia_const_eval::eval_resolved_const_expr(expr, &mut analyzer)
    } else {
        Err(nia_const_eval::ConstError {
            span: expr.span(),
            message: "const expression does not type".to_owned(),
        })
    };
    analyzer.finish(())?;
    Ok(ConstExprEvaluation {
        error_source: analyzer.const_error_origin.map(|(_, path)| path),
        value,
        diagnostics: analyzer.diagnostics.into_vec(),
        provider_demands: analyzer.provider_demands,
        error_reported: analyzer.read_failed_const || !typed,
    })
}

/// Runs every const-analysis phase for a module in dependency order.
///
/// The pipeline is intentionally monotonic: array lengths feed enum
/// discriminants, both feed initializer values, and those values feed runtime
/// type facts. Each phase receives the prior phase's diagnostics and cached
/// maps, so a caller can reuse any completed prefix without changing results.
pub fn check_module_const(input: ConstInput<'_>) -> nia_ice::IceResult<ConstCheck> {
    let array_lengths = compute_module_const_array_lengths(input)?;
    let enum_values = compute_module_const_enum_values(input, array_lengths.clone())?;
    let values = compute_module_const_values(input, array_lengths.clone(), enum_values.clone())?;
    let typed_facts = compute_module_const_typed_facts(
        input,
        array_lengths.clone(),
        enum_values.clone(),
        values.clone(),
    )?;
    Ok(check_module_const_with_all_phases(
        array_lengths,
        enum_values,
        values,
        typed_facts,
    ))
}

/// Evaluates array-length expressions needed by the module's lowered types.
pub fn compute_module_const_array_lengths(
    input: ConstInput<'_>,
) -> nia_ice::IceResult<ConstArrayLengths> {
    let mut analyzer = Analyzer::new(input);
    analyzer.analyze_array_lengths();
    analyzer.finish(())?;
    Ok(ConstArrayLengths {
        values: Arc::new(analyzer.array_lengths),
        failed: Arc::new(analyzer.failed_const_exprs),
        symbolic: Arc::new(analyzer.symbolic_const_exprs),
        embedded_resources: Arc::new(analyzer.embedded_resources),
        provider_demands: Arc::new(analyzer.provider_demands),
        diagnostics: analyzer.diagnostics,
    })
}

/// Completes module const checking from a previously cached array-length phase.
pub fn check_module_const_with_array_lengths(
    input: ConstInput<'_>,
    array_lengths: ConstArrayLengths,
) -> nia_ice::IceResult<ConstCheck> {
    let enum_values = compute_module_const_enum_values(input, array_lengths.clone())?;
    check_module_const_with_phases(input, array_lengths, enum_values)
}

/// Evaluates enum discriminants after array lengths are available.
pub fn compute_module_const_enum_values(
    input: ConstInput<'_>,
    array_lengths: ConstArrayLengths,
) -> nia_ice::IceResult<ConstEnumValues> {
    let mut analyzer = Analyzer::new(input);
    analyzer.array_lengths = Arc::unwrap_or_clone(array_lengths.values);
    analyzer.failed_const_exprs = Arc::unwrap_or_clone(array_lengths.failed);
    analyzer.embedded_resources = Arc::unwrap_or_clone(array_lengths.embedded_resources);
    analyzer.provider_demands = Arc::unwrap_or_clone(array_lengths.provider_demands);
    analyzer.diagnostics = array_lengths.diagnostics;
    analyzer.analyze_enum_values();
    analyzer.finish(())?;
    Ok(ConstEnumValues {
        values: Arc::new(analyzer.enum_values),
        typed_values: Arc::new(analyzer.typed_enum_values),
        embedded_resources: Arc::new(analyzer.embedded_resources),
        provider_demands: Arc::new(analyzer.provider_demands),
        diagnostics: analyzer.diagnostics,
    })
}

/// Completes module const checking from cached array-length and enum phases.
pub fn check_module_const_with_phases(
    input: ConstInput<'_>,
    array_lengths: ConstArrayLengths,
    enum_values: ConstEnumValues,
) -> nia_ice::IceResult<ConstCheck> {
    let values = compute_module_const_values(input, array_lengths.clone(), enum_values.clone())?;
    let typed_facts = compute_module_const_typed_facts(
        input,
        array_lengths.clone(),
        enum_values.clone(),
        values.clone(),
    )?;
    Ok(check_module_const_with_all_phases(
        array_lengths,
        enum_values,
        values,
        typed_facts,
    ))
}

/// Evaluates global and local const initializers after prerequisite phases.
pub fn compute_module_const_values(
    input: ConstInput<'_>,
    array_lengths: ConstArrayLengths,
    enum_values: ConstEnumValues,
) -> nia_ice::IceResult<ConstValues> {
    let mut analyzer = Analyzer::new(input);
    analyzer.array_lengths = Arc::unwrap_or_clone(array_lengths.values);
    analyzer.failed_const_exprs = Arc::unwrap_or_clone(array_lengths.failed);
    analyzer.enum_values = Arc::unwrap_or_clone(enum_values.values);
    analyzer.typed_enum_values = Arc::unwrap_or_clone(enum_values.typed_values);
    analyzer.embedded_resources = Arc::unwrap_or_clone(enum_values.embedded_resources);
    analyzer.provider_demands = Arc::unwrap_or_clone(enum_values.provider_demands);
    analyzer.diagnostics = enum_values.diagnostics;
    analyzer.analyze_values();
    analyzer.finish(())?;
    Ok(ConstValues {
        values: Arc::new(analyzer.values),
        symbolic_locals: Arc::new(analyzer.symbolic_locals),
        failed: Arc::new(analyzer.failed),
        typed_values: Arc::new(analyzer.typed_values),
        embedded_resources: Arc::new(analyzer.embedded_resources),
        provider_demands: Arc::new(analyzer.provider_demands),
        diagnostics: analyzer.diagnostics,
    })
}

/// Assembles independently cached phase outputs into the public result.
pub fn check_module_const_with_all_phases(
    array_lengths: ConstArrayLengths,
    enum_values: ConstEnumValues,
    values: ConstValues,
    typed_facts: ConstTypedFacts,
) -> ConstCheck {
    ConstCheck {
        values: values.values,
        symbolic_locals: values.symbolic_locals,
        failed: values.failed,
        typed_values: typed_facts.typed_values,
        enum_values: enum_values.values,
        typed_enum_values: enum_values.typed_values,
        array_lengths: array_lengths.values,
        failed_const_exprs: array_lengths.failed,
        symbolic_const_exprs: array_lengths.symbolic,
        embedded_resources: typed_facts.embedded_resources,
        provider_demands: typed_facts.provider_demands,
        diagnostics: typed_facts.diagnostics,
    }
}

/// Computes runtime type facts for values produced by const evaluation.
pub fn compute_module_const_typed_facts(
    input: ConstInput<'_>,
    array_lengths: ConstArrayLengths,
    enum_values: ConstEnumValues,
    values: ConstValues,
) -> nia_ice::IceResult<ConstTypedFacts> {
    let mut analyzer = Analyzer::new(input);
    analyzer.array_lengths = Arc::unwrap_or_clone(array_lengths.values);
    analyzer.failed_const_exprs = Arc::unwrap_or_clone(array_lengths.failed);
    analyzer.enum_values = Arc::unwrap_or_clone(enum_values.values);
    analyzer.typed_enum_values = Arc::unwrap_or_clone(enum_values.typed_values);
    analyzer.values = Arc::unwrap_or_clone(values.values);
    analyzer.failed = Arc::unwrap_or_clone(values.failed);
    analyzer.typed_values = Arc::unwrap_or_clone(values.typed_values);
    analyzer.embedded_resources = Arc::unwrap_or_clone(values.embedded_resources);
    analyzer.provider_demands = Arc::unwrap_or_clone(values.provider_demands);
    analyzer.diagnostics = values.diagnostics;
    analyzer.finish(())?;
    Ok(ConstTypedFacts {
        typed_values: Arc::new(analyzer.typed_values),
        embedded_resources: Arc::new(analyzer.embedded_resources),
        provider_demands: Arc::new(analyzer.provider_demands),
        diagnostics: analyzer.diagnostics,
    })
}

/// Evaluates one source associated constant after trait solving has selected
/// its implementation instance.
///
/// Associated constant initializers are kept in the deferred const module
/// table because they are not independently reachable roots. Backend
/// monomorphization therefore has to evaluate them with the substitutions
/// inferred by the trait solver instead of looking only in the ordinary
/// module const-value cache.
pub fn evaluate_associated_const(
    input: ConstInput<'_>,
    facts: &ConstCheck,
    span: Span,
    user: nia_trait_solve::UserAssociatedConst,
) -> nia_ice::IceResult<Result<ConstValue, ConstError>> {
    let mut analyzer = Analyzer::new(input);
    analyzer.array_lengths = (*facts.array_lengths).clone();
    analyzer.enum_values = (*facts.enum_values).clone();
    analyzer.typed_enum_values = (*facts.typed_enum_values).clone();
    analyzer.values = (*facts.values).clone();
    analyzer.failed = (*facts.failed).clone();
    analyzer.typed_values = (*facts.typed_values).clone();
    analyzer.provider_demands = (*facts.provider_demands).clone();
    let result = analyzer.eval_user_associated_const(span, user);
    analyzer.finish(result)
}

struct ConstTypeCx<'a> {
    store: &'a nia_ty::TypeStore,
    append: TypeStoreAppend,
    internal_error: Arc<parking_lot::Mutex<Option<nia_ice::Ice>>>,
}

impl<'a> ConstTypeCx<'a> {
    fn new(
        store: &'a nia_ty::TypeStore,
        module_id: ModuleId,
        internal_error: Arc<parking_lot::Mutex<Option<nia_ice::Ice>>>,
    ) -> Self {
        Self {
            store,
            append: store.append_for_module(module_id),
            internal_error,
        }
    }

    fn get(&self, ty: InternedTyId) -> Option<&TyKind> {
        self.store.get(ty)
    }

    fn intern(&self, kind: TyKind) -> InternedTyId {
        match self.append.intern(kind) {
            Ok(ty) => ty,
            Err(error) => {
                self.internal_error.lock().get_or_insert(error);
                self.store.error()
            }
        }
    }

    fn substitute(
        &self,
        ty: InternedTyId,
        type_lookup: &impl Fn(&SymbolId) -> Option<InternedTyId>,
        const_lookup: &impl Fn(&SymbolId) -> Option<ConstGenericArg>,
        self_ty: Option<InternedTyId>,
    ) -> InternedTyId {
        match nia_ty::substitute_ty(
            self.store,
            &self.append,
            ty,
            type_lookup,
            const_lookup,
            self_ty,
        ) {
            Ok(ty) => ty,
            Err(error) => {
                self.internal_error.lock().get_or_insert(error);
                self.store.error()
            }
        }
    }
}

/// Expression facts depend on the active generic environment, not just a
/// source span. Recursive calls and independent roots must own both caches.
#[derive(Default)]
struct ResolvedConstExprFacts {
    types: HashMap<Span, InternedTyId>,
    calls: HashMap<Span, ConstGenericInstantiation>,
}

pub(crate) struct Analyzer<'a> {
    input: ConstInput<'a>,
    values: HashMap<ConstKey, ConstValue>,
    symbolic_locals: HashMap<LocalId, ConstGenericArg>,
    /// Classification of each local const read by a use, per module.
    symbolic_local_cache: HashMap<(ModuleId, LocalId), symbolic::SymbolicResult>,
    active_symbolic_locals: HashSet<(ModuleId, LocalId)>,
    /// Reads of a value only a generic instance has: an unsubstituted const
    /// parameter or a layout query of an open type. Term construction uses
    /// the count to tell an expression that depends on an instance from a
    /// closed one that failed.
    open_reads: usize,
    /// Pattern bindings of the `match` terms being built: a binding names
    /// the scrutinee's term.
    term_bindings: Vec<(LocalId, ConstGenericArg)>,
    /// For each constant being evaluated, innermost last, where its
    /// diagnostics begin.
    evaluation_roots: Vec<usize>,
    /// Terms of the const expressions written in types that depend on generic
    /// parameters, keyed by site: array lengths and nominal const arguments.
    symbolic_const_exprs: HashMap<GlobalConstExprId, ConstGenericArg>,
    typed_values: HashMap<ConstKey, TypedConstValue>,
    external_typed_values: Option<&'a HashMap<ConstKey, TypedConstValue>>,
    call_locals: Vec<ConstCallFrame>,
    execution_module_overrides: Vec<(usize, ModuleId)>,
    const_error_origin: Option<(ConstError, SourcePath)>,
    /// The function executing where [`Self::const_error_origin`] arose.
    const_error_function: Option<GlobalDefId>,
    enum_values: HashMap<DefId, ConstValue>,
    typed_enum_values: HashMap<DefId, TypedConstValue>,
    array_lengths: HashMap<GlobalConstExprId, u64>,
    /// Const expressions written in types whose evaluation failed.
    failed_const_exprs: HashSet<GlobalConstExprId>,
    diagnostics: ConstDiagnostics,
    embedded_resources: HashSet<nia_source::EmbeddedResource>,
    provider_demands: HashSet<ProviderDemand>,
    active: HashSet<ConstKey>,
    /// Keys whose evaluation failed; their root error was reported.
    failed: HashSet<ConstKey>,
    /// Whether the evaluation in progress read a failed constant. Its own
    /// failure is then a consequence of that root, not a new error.
    read_failed_const: bool,
    /// Tracks type mismatches found while checking a typed constant's value.
    /// The body checker owns a declaration/initializer type disagreement, so
    /// value validation records the failed fact without reporting it twice.
    /// Independent value constraints such as range errors remain reportable.
    typed_value_validation: Option<TypedValueValidation>,
    program_type_normalizations:
        RefCell<HashMap<ModuleId, Arc<nia_type_normalize::TypeNormalization>>>,
    instantiated_type_normalizations: RefCell<HashMap<InternedTyId, InternedTyId>>,
    program_trait_impls: RefCell<HashMap<ModuleId, Vec<ProgramTraitImplSignature>>>,
    program_global_initializers:
        RefCell<HashMap<GlobalDefId, Option<nia_const_ir::ResolvedConstExpr>>>,
    // Each active const root or function instance owns its transient expression facts.
    resolved_expr_facts: Vec<ResolvedConstExprFacts>,
    const_eval_budget: nia_const_eval::ConstEvalBudget,
    /// Bounds under a symbolic branch are validated during concrete instance
    /// evaluation, after short-circuit branch selection is known.
    defer_const_bounds: usize,
    next_const_allocation_serial: u64,
    internal_error: Arc<parking_lot::Mutex<Option<nia_ice::Ice>>>,
}

struct TypedValueValidation {
    report_type_mismatches: bool,
    found_type_mismatch: bool,
}

#[derive(Debug, Clone, Default)]
/// One lexical or function frame used while executing and typing const IR.
///
/// `module_id` is present only on function boundaries. Frames above that
/// boundary are lexical scopes in the same invocation; frames below it belong
/// to callers and must not participate in local or substitution lookup.
pub(crate) struct ConstCallFrame {
    is_execution_frame: bool,
    /// Where this function invocation's diagnostics begin; what it finds
    /// is filed under its function when it returns.
    diagnostic_start: usize,
    module_id: Option<ModuleId>,
    function_id: Option<GlobalDefId>,
    caller_location: Option<nia_source::SourceLocation>,
    return_type: Option<InternedTyId>,
    locals: HashMap<LocalId, ConstValue>,
    allocation_ids: HashMap<LocalId, ConstAllocationId>,
    temporary_allocations: HashMap<ConstAllocationId, ConstValue>,
    local_types: HashMap<LocalId, ConstValueType>,
    mutable_locals: HashSet<LocalId>,
    type_substitutions: SymbolMap<InternedTyId>,
    const_substitutions: SymbolMap<ConstGenericArg>,
    trait_goals: Vec<TraitGoal>,
    try_error_conversions: HashMap<Span, ResolvedConstCallee>,
    checked_try_error_conversions: HashSet<Span>,
}

impl From<TypedConstFrame> for ConstCallFrame {
    fn from(frame: TypedConstFrame) -> Self {
        Self {
            is_execution_frame: false,
            diagnostic_start: 0,
            module_id: frame.module_id,
            function_id: frame.function_id,
            caller_location: None,
            return_type: None,
            locals: HashMap::new(),
            allocation_ids: HashMap::new(),
            temporary_allocations: HashMap::new(),
            local_types: frame.local_types,
            mutable_locals: HashSet::new(),
            type_substitutions: frame.type_substitutions,
            const_substitutions: frame.const_substitutions,
            trait_goals: Vec::new(),
            try_error_conversions: HashMap::new(),
            checked_try_error_conversions: HashSet::new(),
        }
    }
}

/// Keys whose initializer failed to lower. Their root error is already
/// reported, so evaluation treats them as failed from the start.
fn failed_lowering_keys(module: &ResolvedConstModule) -> HashSet<ConstKey> {
    module
        .failed_globals()
        .iter()
        .map(|global| ConstKey::Global(*global))
        .chain(
            module
                .failed_locals()
                .iter()
                .map(|local| ConstKey::Local(*local)),
        )
        .collect()
}

impl Analyzer<'_> {
    pub(super) fn call_instantiations_mut(
        &mut self,
    ) -> &mut HashMap<Span, ConstGenericInstantiation> {
        &mut self
            .resolved_expr_facts
            .last_mut()
            .expect("const expression facts frame")
            .calls
    }

    pub(super) fn call_instantiations(&self) -> &HashMap<Span, ConstGenericInstantiation> {
        &self
            .resolved_expr_facts
            .last()
            .expect("const expression facts frame")
            .calls
    }

    pub(crate) fn symbol_name(&self, symbol: SymbolId) -> String {
        symbol_text_or_unresolved(self.input.symbols, symbol)
    }

    fn new<'a>(input: ConstInput<'a>) -> Analyzer<'a> {
        let internal_error = Arc::new(parking_lot::Mutex::new(None));
        Analyzer {
            input,
            values: HashMap::new(),
            symbolic_locals: HashMap::new(),
            symbolic_local_cache: HashMap::new(),
            active_symbolic_locals: HashSet::new(),
            open_reads: 0,
            term_bindings: Vec::new(),
            evaluation_roots: Vec::new(),
            symbolic_const_exprs: HashMap::new(),
            typed_values: HashMap::new(),
            external_typed_values: None,
            call_locals: Vec::new(),
            execution_module_overrides: Vec::new(),
            const_error_origin: None,
            const_error_function: None,
            enum_values: HashMap::new(),
            typed_enum_values: HashMap::new(),
            array_lengths: HashMap::new(),
            failed_const_exprs: HashSet::new(),
            diagnostics: ConstDiagnostics::default(),
            embedded_resources: HashSet::new(),
            provider_demands: HashSet::new(),
            active: HashSet::new(),
            failed: failed_lowering_keys(input.module),
            read_failed_const: false,
            typed_value_validation: None,
            program_type_normalizations: RefCell::new(HashMap::new()),
            instantiated_type_normalizations: RefCell::new(HashMap::new()),
            program_trait_impls: RefCell::new(HashMap::new()),
            program_global_initializers: RefCell::new(HashMap::new()),
            resolved_expr_facts: vec![ResolvedConstExprFacts::default()],
            const_eval_budget: nia_const_eval::ConstEvalBudget::default(),
            defer_const_bounds: 0,
            next_const_allocation_serial: 0,
            internal_error,
        }
    }

    fn for_typed_query(input: TypedConstQueryInput<'_>) -> Analyzer<'_> {
        let internal_error = Arc::new(parking_lot::Mutex::new(None));
        Analyzer {
            input: ConstInput {
                module: input.module,
                defs: input.defs,
                values: input.values,
                locals: input.locals,
                semantic_uses: input.semantic_uses,
                symbols: input.symbols,
                lowered: input.lowered,
                signatures: input.signatures,
                type_store: input.type_store,
                normalization: input.normalization,
                target: input.target,
                source_path: input.source_path,
                source_text: input.source_text,
                program: input.program,
            },
            values: HashMap::new(),
            symbolic_locals: HashMap::new(),
            symbolic_local_cache: HashMap::new(),
            active_symbolic_locals: HashSet::new(),
            open_reads: 0,
            term_bindings: Vec::new(),
            evaluation_roots: Vec::new(),
            symbolic_const_exprs: HashMap::new(),
            typed_values: HashMap::new(),
            external_typed_values: Some(input.typed_values),
            call_locals: input
                .frames
                .iter()
                .cloned()
                .map(ConstCallFrame::from)
                .collect(),
            execution_module_overrides: Vec::new(),
            const_error_origin: None,
            const_error_function: None,
            enum_values: HashMap::new(),
            typed_enum_values: HashMap::new(),
            array_lengths: input.array_lengths.clone(),
            failed_const_exprs: HashSet::new(),
            diagnostics: ConstDiagnostics::default(),
            embedded_resources: HashSet::new(),
            provider_demands: HashSet::new(),
            active: HashSet::new(),
            failed: failed_lowering_keys(input.module),
            read_failed_const: false,
            typed_value_validation: None,
            program_type_normalizations: RefCell::new(HashMap::new()),
            instantiated_type_normalizations: RefCell::new(HashMap::new()),
            program_trait_impls: RefCell::new(HashMap::new()),
            program_global_initializers: RefCell::new(HashMap::new()),
            resolved_expr_facts: vec![ResolvedConstExprFacts::default()],
            const_eval_budget: nia_const_eval::ConstEvalBudget::default(),
            defer_const_bounds: 0,
            next_const_allocation_serial: 0,
            internal_error,
        }
    }

    fn finish<T>(&self, value: T) -> nia_ice::IceResult<T> {
        match self.internal_error.lock().take() {
            Some(error) => Err(error.with_context(format!(
                "checking const semantics for module {:?}",
                self.input.defs.module_id
            ))),
            None => Ok(value),
        }
    }

    fn recover_internal<T>(&self, result: nia_ice::IceResult<T>) -> Option<T> {
        match result {
            Ok(value) => Some(value),
            Err(error) => {
                self.internal_error.lock().get_or_insert(error);
                None
            }
        }
    }

    fn record_internal_error(&self, error: nia_ice::Ice) {
        self.internal_error.lock().get_or_insert(error);
    }

    fn intern_type_for_module(&self, module_id: ModuleId, kind: TyKind) -> InternedTyId {
        // A module append capability is derived from the shared session store;
        // it does not require an active const execution frame. The context
        // map is reserved for frame-local substitution and evaluation state.
        let types = self.input.type_store.append_for_module(module_id);
        match types.intern(kind) {
            Ok(ty) => ty,
            Err(error) => {
                self.internal_error.lock().get_or_insert(error);
                self.input.type_store.error()
            }
        }
    }

    fn analyze_array_lengths(&mut self) {
        let mut needed = context::TypeConstSites::new();
        let mut seen = HashSet::new();
        let lowered_types = self
            .input
            .lowered
            .type_uses
            .values()
            .copied()
            .collect::<Vec<_>>();
        for ty in lowered_types {
            self.collect_array_len_const_exprs_in_ty_inner(ty, &mut needed, &mut seen);
        }
        for (id, site) in needed {
            self.eval_type_const_site(&id, site);
        }
    }

    fn analyze_enum_values(&mut self) {
        let enums = self.input.module.enums().to_vec();
        for item_enum in &enums {
            self.eval_enum(item_enum);
        }
    }

    fn analyze_values(&mut self) {
        let global_initializers = self
            .input
            .module
            .global_initializers()
            .keys()
            .copied()
            .collect::<Vec<_>>();
        for global_id in global_initializers {
            let span = self
                .input
                .defs
                .defs
                .get(global_id.def_id)
                .map(|def| def.span)
                .unwrap_or(Span::new(0, 0));
            let _ = self.eval_key(ConstKey::Global(global_id), span);
        }
        let local_initializers = self
            .input
            .module
            .local_initializers()
            .keys()
            .copied()
            .collect::<Vec<_>>();
        for local_id in local_initializers {
            // A symbolic initializer is a value of each instance. One that
            // cannot be a term is reported here and fails like any other
            // initializer, so its uses add nothing.
            match self.classify_local_initializer(local_id) {
                Ok(Some(_)) => continue,
                Err(symbolic::SymbolicReported) => {
                    self.failed.insert(ConstKey::Local(local_id));
                    continue;
                }
                Ok(None) => {}
            }
            let span = self
                .input
                .locals
                .locals
                .get(local_id)
                .map(|local| local.span)
                .unwrap_or(Span::new(0, 0));
            let _ = self.eval_key(ConstKey::Local(local_id), span);
        }
    }

    fn eval_enum(&mut self, item_enum: &ResolvedConstEnum) {
        let enum_id = item_enum.def_id();
        let range = self.enum_backing_range(enum_id.def_id);
        let mut next_value = IntConst::from_i128(0);
        for variant in item_enum.variants() {
            let value = if let Some(expr) = variant.value() {
                match self
                    .evaluate_root(|this| nia_const_eval::eval_resolved_const_int_expr(expr, this))
                {
                    Some(value) => value,
                    None => {
                        next_value = enum_next_value(next_value);
                        continue;
                    }
                }
            } else {
                next_value
            };
            if let Some((min, max)) = range
                && !int_const_in_i128_range(value, min, max)
            {
                self.diagnostics.push(Diagnostic::user_error_at(
                    codes::CONST,
                    variant.span(),
                    format!("enum variant value {value} is out of range for backing type"),
                ));
            }
            let variant_id = variant.def_id();
            self.enum_values
                .insert(variant_id.def_id, ConstValue::Int(value));
            let ty = self
                .input
                .signatures
                .enums
                .get(&enum_id.def_id)
                .map(|signature| signature.backing_type)
                .unwrap_or_else(|| {
                    self.intern_type_for_module(
                        self.input.defs.module_id,
                        TyKind::Primitive(PrimitiveTy::Isize),
                    )
                });
            self.typed_enum_values.insert(
                variant_id.def_id,
                TypedConstValue {
                    value: ConstValue::Int(value),
                    ty: ConstValueType::Runtime(ty),
                },
            );
            next_value = enum_next_value(value);
        }
    }

    fn enum_backing_range(&self, enum_id: DefId) -> Option<(i128, i128)> {
        let signature = self.input.signatures.enums.get(&enum_id)?;
        let Some(TyKind::Primitive(primitive)) = self.input.type_store.get(signature.backing_type)
        else {
            return None;
        };
        primitive_integer_range_for_target(*primitive, self.input.target.pointer_width())
    }

    fn eval_resolved_array_len_expr(&mut self, expr: &ResolvedConstExpr) -> Option<u64> {
        let usize_ty = self.current_runtime_primitive_type(PrimitiveTy::Usize);
        self.resolved_expr_facts
            .push(ResolvedConstExprFacts::default());
        let _ = self.resolved_const_expr_type(expr, Some(usize_ty));
        let result = self
            .evaluate_root(|this| nia_const_eval::eval_resolved_const_array_len_expr(expr, this));
        self.resolved_expr_facts.pop();
        result
    }

    /// Runs one evaluation root and reports its error. A failure reached by
    /// reading a constant that already failed is a consequence of that
    /// constant's reported root, so it is not reported again: a use of a
    /// failed constant reports nothing further.
    fn evaluate_root<T>(
        &mut self,
        evaluate: impl FnOnce(&mut Self) -> Result<T, nia_const_eval::ConstError>,
    ) -> Option<T> {
        let outer_read_failed_const = std::mem::replace(&mut self.read_failed_const, false);
        let result = evaluate(self);
        let read_failed_const =
            std::mem::replace(&mut self.read_failed_const, outer_read_failed_const);
        match result {
            Ok(value) => Some(value),
            Err(err) => {
                if !read_failed_const {
                    self.push_engine_error(err);
                }
                None
            }
        }
    }

    fn eval_key(&mut self, key: ConstKey, span: Span) -> Option<ConstValue> {
        if let Some(value) = self.values.get(&key).cloned() {
            return Some(value);
        }
        if self.failed.contains(&key) {
            self.read_failed_const = true;
            return None;
        }
        if let Some(value) = self
            .typed_value_for_key(key)
            .map(|typed| typed.value.clone())
        {
            self.values.insert(key, value.clone());
            return Some(value);
        }
        if !self.active.insert(key) {
            self.diagnostics.push(Diagnostic::user_error_at(
                codes::CONST,
                span,
                "cyclic const dependency",
            ));
            self.read_failed_const = true;
            return None;
        }
        let outer_read_failed_const = std::mem::replace(&mut self.read_failed_const, false);
        let diagnostic_start = self.diagnostics.len();
        self.evaluation_roots.push(diagnostic_start);
        let module_id = self.key_module_id(key);
        let mut type_mismatch = false;
        let result = self.initializer_for_key(key).and_then(|expr| {
            self.with_execution_module(module_id, |this| {
                let expected = this.explicit_type_for_key(key);
                this.resolved_expr_facts
                    .push(ResolvedConstExprFacts::default());
                let actual = this.resolved_const_expr_type(&expr, expected).or_else(|| {
                    (expected.is_some() && this.is_untyped_const_numeric_expr(&expr))
                        .then(|| this.resolved_const_expr_with_numeric_defaults(&expr))
                        .flatten()
                });
                type_mismatch = match (expected, actual) {
                    (Some(expected), Some(ConstValueType::Runtime(actual))) => {
                        !this.const_function_types_match(expected, actual)
                    }
                    _ => false,
                };
                // What typing found is a static error of this initializer;
                // dependencies checked meanwhile filed their own.
                this.diagnostics.file_static(diagnostic_start, key);
                // A typed operation is executable only after its operands pass
                // type/range checking. In particular, an invalid negative
                // literal must not become an unsigned negation in the engine.
                // Keep checking other initializer keys independently.
                if this.reported_errors_since(diagnostic_start) {
                    this.resolved_expr_facts.pop();
                    return None;
                }
                let result = nia_const_eval::eval_resolved_const_expr(&expr, this);
                this.resolved_expr_facts.pop();
                match result {
                    Ok(value) => {
                        if let Some(expected) = expected {
                            match this.implicit_readonly_address_value(
                                value,
                                expected,
                                expr.span(),
                                true,
                            ) {
                                Ok(value) => Some(value),
                                Err(err) => {
                                    this.push_engine_error(err);
                                    None
                                }
                            }
                        } else {
                            Some(value)
                        }
                    }
                    Err(err) => {
                        if !this.read_failed_const {
                            this.push_engine_error(err);
                        }
                        None
                    }
                }
            })
        });
        // A computed representation is not a valid constant until both typing
        // and value validation succeed. In particular, never publish a bool
        // declaration paired with an integer value to BIR or another constant.
        let result = result.filter(|_| !self.reported_errors_since(diagnostic_start));
        self.evaluation_roots.pop();
        let result =
            result.and_then(|value| self.insert_typed_key_value(key, value, type_mismatch));
        self.active.remove(&key);
        match &result {
            Some(value) => {
                self.values.insert(key, value.clone());
            }
            None => {
                self.typed_values.remove(&key);
                self.failed.insert(key);
            }
        }
        // A failed key is itself a failed read for the evaluation that asked.
        self.read_failed_const = outer_read_failed_const || result.is_none();
        // The rest was found evaluating the initializer.
        self.diagnostics.file_evaluation(diagnostic_start);
        result
    }

    /// Whether an error was reported since `start` in this evaluation.
    fn reported_errors_since(&self, start: usize) -> bool {
        self.diagnostics.has_errors_since(start)
    }

    /// The result of preparing a node for execution, whose typing reported
    /// from `start` on. A node that does not type is not executed: typing
    /// reported why, and executing would find the same error again, so the
    /// failure is marked as already reported.
    pub(super) fn prepared(
        &mut self,
        start: usize,
        span: Span,
    ) -> Result<(), nia_const_eval::ConstError> {
        if !self.reported_errors_since(start) {
            return Ok(());
        }
        self.read_failed_const = true;
        Err(nia_const_eval::ConstError {
            span,
            message: "const expression does not type".to_owned(),
        })
    }

    fn insert_typed_key_value(
        &mut self,
        key: ConstKey,
        value: ConstValue,
        type_mismatch: bool,
    ) -> Option<ConstValue> {
        let module_id = self.key_module_id(key);
        self.with_execution_module(module_id, |this| {
            let Some(ty) = this.const_value_type_for_key(key) else {
                return Some(value);
            };
            let initializer_span = this.initializer_span_for_key(key);
            let value = this.normalize_typed_const_value(value, &ty);
            let diagnostic_start = this.diagnostics.len();
            let mut has_value_type_mismatch = false;
            if let Some(span) = initializer_span {
                let previous = this.typed_value_validation.replace(TypedValueValidation {
                    report_type_mismatches: !type_mismatch,
                    found_type_mismatch: false,
                });
                this.validate_typed_value(span, &value, &ty);
                let validation = this
                    .typed_value_validation
                    .take()
                    .expect("typed value validation context");
                this.typed_value_validation = previous;
                has_value_type_mismatch = validation.found_type_mismatch;
            }
            if has_value_type_mismatch || this.diagnostics.len() != diagnostic_start {
                return None;
            }
            this.typed_values.insert(
                key,
                TypedConstValue {
                    value: value.clone(),
                    ty,
                },
            );
            Some(value)
        })
    }

    fn typed_value_for_key(&self, key: ConstKey) -> Option<&TypedConstValue> {
        self.typed_values.get(&key).or_else(|| {
            self.external_typed_values
                .and_then(|values| values.get(&key))
        })
    }

    fn body_type_check_cause(&self, span: Span) -> Box<nia_diagnostic::DiagnosticCause> {
        Box::new(nia_diagnostic::DiagnosticCause {
            source_path: self
                .current_execution_source_path()
                .unwrap_or_else(|| self.input.source_path.clone())
                .as_str()
                .to_owned(),
            code: codes::TYPE_CHECK.code.to_owned(),
            span,
        })
    }

    fn const_value_type_for_key(&mut self, key: ConstKey) -> Option<ConstValueType> {
        self.explicit_type_for_key(key)
            .map(ConstValueType::Runtime)
            .or_else(|| self.inferred_type_for_key(key))
    }

    fn inferred_type_for_key(&mut self, key: ConstKey) -> Option<ConstValueType> {
        let expr = self.initializer_for_key(key)?;
        let module_id = self.key_module_id(key);
        self.with_execution_module(module_id, |this| this.resolved_const_expr_type(&expr, None))
    }

    fn key_module_id(&self, key: ConstKey) -> ModuleId {
        match key {
            ConstKey::Global(global_id) => global_id.module_id,
            ConstKey::Local(_) => self.input.defs.module_id,
        }
    }

    fn initializer_span_for_key(&self, key: ConstKey) -> Option<Span> {
        self.initializer_for_key(key).map(|expr| expr.span())
    }

    fn validate_typed_value(&mut self, span: Span, value: &ConstValue, ty: &ConstValueType) {
        // A value only violates its type after the construct that produced it
        // was reported, such as an out-of-range literal. The constant fails
        // through that report; validating again at each boundary the value
        // crosses would report one root cause many times.
        if self
            .evaluation_roots
            .last()
            .is_some_and(|start| self.diagnostics.has_errors_since(*start))
        {
            return;
        }
        match ty {
            ConstValueType::Runtime(ty) => self.validate_runtime_typed_value(span, value, *ty),
            ConstValueType::Array { elem, .. } => {
                let ConstValue::Array(values) = value else {
                    self.push_const_type_mismatch(span, "array");
                    return;
                };
                if let ConstValueType::Array { len: Some(len), .. } = ty
                    && u64::try_from(values.len()) != Ok(*len)
                {
                    self.push_const_array_length_mismatch(span, values.len(), *len);
                }
                for value in values {
                    self.validate_typed_value(span, value, elem);
                }
            }
            ConstValueType::Int => {
                if !matches!(value, ConstValue::Int(_)) {
                    self.push_const_type_mismatch(span, "int");
                }
            }
            ConstValueType::Bool => {
                if !matches!(value, ConstValue::Bool(_)) {
                    self.push_const_type_mismatch(span, "bool");
                }
            }
            ConstValueType::String => {
                if !matches!(value, ConstValue::String(_)) {
                    self.push_const_type_mismatch(span, "string");
                }
            }
        }
    }

    fn normalize_typed_const_value(
        &mut self,
        value: ConstValue,
        ty: &ConstValueType,
    ) -> ConstValue {
        match ty {
            ConstValueType::Runtime(ty) => self.normalize_runtime_typed_const_value(value, *ty),
            ConstValueType::Array { elem, .. } => match value {
                ConstValue::Array(values) if self.const_value_needs_normalization(elem) => {
                    ConstValue::Array(
                        values
                            .into_iter()
                            .map(|value| self.normalize_typed_const_value(value, elem))
                            .collect(),
                    )
                }
                value => value,
            },
            ConstValueType::Int | ConstValueType::Bool | ConstValueType::String => value,
        }
    }

    fn const_value_needs_normalization(&self, ty: &ConstValueType) -> bool {
        match ty {
            ConstValueType::Runtime(ty) => self.runtime_value_needs_normalization(*ty),
            ConstValueType::Array { elem, .. } => self.const_value_needs_normalization(elem),
            ConstValueType::Int | ConstValueType::Bool | ConstValueType::String => false,
        }
    }

    fn runtime_value_needs_normalization(&self, ty: InternedTyId) -> bool {
        match self.ty_kind(ty) {
            Some(TyKind::Array { elem, .. }) => {
                self.ty_kind(elem) == Some(TyKind::Primitive(PrimitiveTy::Char))
                    || self.runtime_value_needs_normalization(elem)
            }
            Some(
                TyKind::Pointer { .. }
                | TyKind::Slice { .. }
                | TyKind::Optional { .. }
                | TyKind::ErrorUnion { .. }
                | TyKind::Nominal { .. },
            ) => true,
            _ => false,
        }
    }

    fn normalize_runtime_typed_const_value(
        &mut self,
        value: ConstValue,
        ty: InternedTyId,
    ) -> ConstValue {
        match self.ty_kind(ty) {
            Some(TyKind::Array { elem, .. }) => {
                if self.runtime_array_accepts_const_string(&value, ty)
                    && let ConstValue::String(value) = value
                {
                    return ConstValue::Array(const_string_to_char_array(&value));
                }
                match value {
                    ConstValue::Array(values) if self.runtime_value_needs_normalization(elem) => {
                        ConstValue::Array(
                            values
                                .into_iter()
                                .map(|value| self.normalize_runtime_typed_const_value(value, elem))
                                .collect(),
                        )
                    }
                    value => value,
                }
            }
            Some(TyKind::Pointer { elem, is_readonly }) => match value {
                ConstValue::Pointer(ConstPointerValue::Frozen {
                    origin,
                    is_readonly: source_readonly,
                    pointee,
                }) => ConstValue::Pointer(ConstPointerValue::Frozen {
                    origin,
                    is_readonly: is_readonly || source_readonly,
                    pointee: Box::new(self.normalize_runtime_typed_const_value(*pointee, elem)),
                }),
                ConstValue::Pointer(mut pointer) => {
                    pointer.restrict_readonly(is_readonly);
                    ConstValue::Pointer(pointer)
                }
                value => value,
            },
            Some(TyKind::Slice { is_readonly, .. }) => match value {
                ConstValue::Pointer(mut pointer) => {
                    pointer.restrict_readonly(is_readonly);
                    ConstValue::Pointer(pointer)
                }
                value => value,
            },
            Some(TyKind::Optional { elem }) => match value {
                ConstValue::Optional(Some(value)) => ConstValue::Optional(Some(Box::new(
                    self.normalize_runtime_typed_const_value(*value, elem),
                ))),
                value => value,
            },
            Some(TyKind::ErrorUnion { error, value: ok }) => match value {
                ConstValue::ErrorUnion(Ok(value)) => ConstValue::ErrorUnion(Ok(Box::new(
                    self.normalize_runtime_typed_const_value(*value, ok),
                ))),
                ConstValue::ErrorUnion(Err(value)) => ConstValue::ErrorUnion(Err(Box::new(
                    self.normalize_runtime_typed_const_value(*value, error),
                ))),
                value => value,
            },
            Some(TyKind::Nominal { .. }) => self.normalize_nominal_struct_value(value, ty),
            _ => value,
        }
    }

    fn normalize_nominal_struct_value(
        &mut self,
        value: ConstValue,
        ty: InternedTyId,
    ) -> ConstValue {
        let ConstValue::Struct(mut values) = value else {
            return value;
        };
        let Some((def_id, args, const_args)) = self.expected_nominal_parts(ty) else {
            return ConstValue::Struct(values);
        };
        if self.def_kind_of(def_id) != Some(DefKind::Struct) {
            return ConstValue::Struct(values);
        }
        let Some(signature) = self.struct_signature_for(def_id) else {
            return ConstValue::Struct(values);
        };
        let Some(field_tys) = self.const_struct_field_types(&signature, &args, &const_args) else {
            return ConstValue::Struct(values);
        };
        for (name, ty) in field_tys {
            if let Some(value) = values.remove(&name) {
                values.insert(name, self.normalize_runtime_typed_const_value(value, ty));
            }
        }
        ConstValue::Struct(values)
    }

    fn validate_runtime_typed_value(&mut self, span: Span, value: &ConstValue, ty: InternedTyId) {
        match self.ty_kind(ty) {
            Some(TyKind::Primitive(primitive)) => {
                self.validate_primitive_typed_value(span, value, primitive)
            }
            Some(TyKind::Tuple(types)) => {
                let ConstValue::Tuple(values) = value else {
                    self.push_const_type_mismatch(span, "tuple");
                    return;
                };
                if values.len() != types.len() {
                    self.push_const_type_mismatch(span, "tuple arity");
                }
                for (value, ty) in values.iter().zip(types) {
                    self.validate_runtime_typed_value(span, value, ty);
                }
            }
            Some(TyKind::Array { elem, .. }) => {
                if self.runtime_array_accepts_const_string(value, ty) {
                    return;
                }
                if let ConstValue::String(value) = value
                    && self.runtime_array_is_char_array(ty)
                    && let Some(expected_len) = self.runtime_array_len(ty)
                {
                    self.push_const_array_length_mismatch(
                        span,
                        value.chars().count(),
                        expected_len,
                    );
                    return;
                }
                let ConstValue::Array(values) = value else {
                    self.push_const_type_mismatch(span, "array");
                    return;
                };
                if let Some(expected_len) = self.runtime_array_len(ty)
                    && u64::try_from(values.len()) != Ok(expected_len)
                {
                    self.push_const_array_length_mismatch(span, values.len(), expected_len);
                }
                self.validate_runtime_array_elements(span, values, elem);
            }
            Some(TyKind::Vector { elem, lanes }) => {
                let ConstValue::Vector(values) = value else {
                    self.push_const_type_mismatch(span, "vector");
                    return;
                };
                if usize::try_from(lanes).ok() != Some(values.len()) {
                    self.diagnostics.push(Diagnostic::user_error_at(
                        codes::CONST,
                        span,
                        format!(
                            "const vector lane count {} does not match expected lane count {lanes}",
                            values.len()
                        ),
                    ));
                }
                for value in values {
                    self.validate_primitive_typed_value(span, value, elem);
                }
            }
            Some(TyKind::Pointer { elem, .. }) => {
                let ConstValue::Pointer(pointer) = value else {
                    self.push_const_type_mismatch(span, "pointer");
                    return;
                };
                if let ConstPointerValue::Frozen { pointee, .. } = pointer {
                    self.validate_runtime_typed_value(span, pointee, elem);
                }
            }
            Some(TyKind::Slice { elem, .. }) => {
                if matches!(value, ConstValue::String(_))
                    && matches!(
                        self.ty_kind(elem),
                        Some(TyKind::Primitive(PrimitiveTy::Char))
                    )
                {
                    return;
                }
                let ConstValue::Pointer(pointer) = value else {
                    self.push_const_type_mismatch(span, "slice");
                    return;
                };
                if let ConstPointerValue::Frozen { pointee, .. } = pointer {
                    let ConstValue::Array(values) = pointee.as_ref() else {
                        self.push_const_type_mismatch(span, "slice array");
                        return;
                    };
                    for value in values {
                        self.validate_runtime_typed_value(span, value, elem);
                    }
                }
            }
            Some(TyKind::Optional { elem }) => match value {
                ConstValue::Optional(Some(value)) => {
                    self.validate_runtime_typed_value(span, value, elem);
                }
                ConstValue::Optional(None) => {}
                _ => self.push_const_type_mismatch(span, "optional"),
            },
            Some(TyKind::ErrorUnion { error, value: ok }) => {
                let ConstValue::ErrorUnion(value) = value else {
                    self.push_const_type_mismatch(span, "error union");
                    return;
                };
                match value {
                    Ok(value) => self.validate_runtime_typed_value(span, value, ok),
                    Err(value) => self.validate_runtime_typed_value(span, value, error),
                }
            }
            Some(TyKind::Nominal { def_id, .. }) => match self.def_kind_of(def_id) {
                Some(DefKind::Struct) => self.validate_nominal_struct_value(span, value, ty),
                Some(DefKind::Union) => self.validate_nominal_union_value(span, value, ty),
                Some(DefKind::Enum) => self.validate_nominal_enum_value(span, value, def_id),
                _ => {}
            },
            _ => {}
        }
    }

    fn validate_runtime_array_elements(
        &mut self,
        span: Span,
        values: &[ConstValue],
        elem: InternedTyId,
    ) {
        if let Some(TyKind::Primitive(primitive)) = self.ty_kind(elem) {
            for value in values {
                self.validate_primitive_typed_value(span, value, primitive);
            }
        } else {
            for value in values {
                self.validate_runtime_typed_value(span, value, elem);
            }
        }
    }

    fn validate_nominal_struct_value(&mut self, span: Span, value: &ConstValue, ty: InternedTyId) {
        let ConstValue::Struct(values) = value else {
            self.push_const_type_mismatch(span, "struct");
            return;
        };
        let Some((def_id, args, const_args)) = self.expected_nominal_parts(ty) else {
            return;
        };
        if self.def_kind_of(def_id) != Some(DefKind::Struct) {
            return;
        }
        let Some(signature) = self.struct_signature_for(def_id) else {
            return;
        };
        let Some(field_tys) = self.const_struct_field_types(&signature, &args, &const_args) else {
            return;
        };
        let field_set: FieldSetCheck<SymbolId> =
            check_value_field_set(values.keys().cloned(), field_tys.keys().cloned());
        for (name, field_ty) in &field_tys {
            if let Some(value) = values.get(name) {
                self.validate_runtime_typed_value(span, value, *field_ty);
            }
        }
        for name in &field_set.missing_fields {
            self.push_const_missing_struct_field(span, name);
        }
        for field in &field_set.unknown_fields {
            self.push_const_extra_struct_field(span, &field.name);
        }
    }

    fn validate_nominal_union_value(&mut self, span: Span, value: &ConstValue, ty: InternedTyId) {
        let ConstValue::Union(value) = value else {
            self.push_const_type_mismatch(span, "union");
            return;
        };
        let Some((_def_id, _args, _const_args)) = self.expected_nominal_parts(ty) else {
            return;
        };
        let target = nia_layout::TargetDataLayout::for_target(*self.input.target);
        let Some((ConstAbiType::Union { fields, size }, _)) =
            self.const_union_abi_type(span, ty, target)
        else {
            self.push_const_type_mismatch(span, "union");
            return;
        };
        let endianness = const_endianness(self.input.target.endian());
        if let Err(message) = value.validate_abi(&fields, size, endianness) {
            self.diagnostics
                .push(Diagnostic::user_error_at(codes::CONST, span, message));
        }
    }

    fn validate_nominal_enum_value(
        &mut self,
        span: Span,
        value: &ConstValue,
        enum_id: GlobalDefId,
    ) {
        let Some(signature) = self
            .signatures_for_module(enum_id.module_id)
            .and_then(|signatures| signatures.as_ref().enums.get(&enum_id.def_id).cloned())
        else {
            self.push_const_type_mismatch(span, "enum");
            return;
        };
        if let ConstValue::Int(value) = value
            && signature.is_open
            && signature.variants.iter().all(|variant| {
                matches!(
                    variant.payload,
                    nia_item_signatures::EnumVariantPayloadSignature::Unit
                )
            })
        {
            self.validate_runtime_typed_value(
                span,
                &ConstValue::Int(*value),
                signature.backing_type,
            );
            return;
        }
        let ConstValue::Enum { variant, payload } = value else {
            self.push_const_type_mismatch(span, "enum");
            return;
        };
        let Some(defs) = self.global_defs(variant.module_id) else {
            self.push_const_type_mismatch(span, "enum");
            return;
        };
        let Some(owner) = defs
            .as_ref()
            .defs
            .get(variant.def_id)
            .and_then(|def| def.parent)
        else {
            self.push_const_type_mismatch(span, "enum");
            return;
        };
        if variant.module_id != enum_id.module_id || owner != enum_id.def_id {
            self.push_const_type_mismatch(span, "enum");
            return;
        }
        let Some(variant) = signature
            .variants
            .iter()
            .find(|candidate| candidate.def_id == variant.def_id)
        else {
            self.push_const_type_mismatch(span, "enum");
            return;
        };
        let current_module = self.current_execution_module_id();
        match (&variant.payload, payload) {
            (
                nia_item_signatures::EnumVariantPayloadSignature::Unit,
                nia_const_eval::ConstEnumPayload::Unit,
            ) => {}
            (
                nia_item_signatures::EnumVariantPayloadSignature::Tuple(field_tys),
                nia_const_eval::ConstEnumPayload::Tuple(values),
            ) if field_tys.len() == values.len() => {
                for (value, ty) in values.iter().zip(field_tys) {
                    let Some(ty) = self.type_for_module_or_none(*ty, current_module) else {
                        continue;
                    };
                    self.validate_runtime_typed_value(span, value, ty);
                }
            }
            (
                nia_item_signatures::EnumVariantPayloadSignature::Named(field_tys),
                nia_const_eval::ConstEnumPayload::Named(values),
            ) => {
                let field_set: FieldSetCheck<SymbolId> = check_value_field_set(
                    values.keys().copied(),
                    field_tys.iter().map(|field| field.name),
                );
                if !field_set.is_valid() {
                    self.push_const_type_mismatch(span, "enum payload");
                    return;
                }
                for field in field_tys {
                    let Some(value) = values.get(&field.name) else {
                        continue;
                    };
                    let Some(ty) = self.type_for_module_or_none(field.ty, current_module) else {
                        continue;
                    };
                    self.validate_runtime_typed_value(span, value, ty);
                }
            }
            _ => self.push_const_type_mismatch(span, "enum payload"),
        }
    }

    fn validate_primitive_typed_value(
        &mut self,
        span: Span,
        value: &ConstValue,
        primitive: PrimitiveTy,
    ) {
        match (value, primitive) {
            (ConstValue::Int(value), primitive) => {
                let fits = if primitive == PrimitiveTy::Char {
                    !value.is_signed()
                        && u32::try_from(value.bits())
                            .ok()
                            .and_then(char::from_u32)
                            .is_some()
                } else if primitive.is_integer() {
                    value.fits_primitive_int(primitive, self.input.target.pointer_width())
                } else {
                    self.push_const_primitive_mismatch(span, primitive);
                    return;
                };
                if !fits {
                    self.diagnostics.push(Diagnostic::user_error_at(
                        codes::CONST,
                        span,
                        format!(
                            "const integer value {value} is out of range for {}",
                            primitive.name()
                        ),
                    ));
                }
            }
            (ConstValue::Bool(_), PrimitiveTy::Bool) => {}
            (ConstValue::Float(value), PrimitiveTy::F32) => {
                let value = *value as f32;
                if !value.is_finite() {
                    self.diagnostics.push(Diagnostic::user_error_at(
                        codes::CONST,
                        span,
                        "const float value is out of range for f32",
                    ));
                }
            }
            (ConstValue::Float(value), PrimitiveTy::F64) => {
                if !value.is_finite() {
                    self.diagnostics.push(Diagnostic::user_error_at(
                        codes::CONST,
                        span,
                        "const float value is out of range for f64",
                    ));
                }
            }
            (_, primitive) => {
                self.push_const_primitive_mismatch(span, primitive);
            }
        }
    }

    fn runtime_array_len(&mut self, ty: InternedTyId) -> Option<u64> {
        let Some(TyKind::Array { len, .. }) = self.ty_kind(ty) else {
            return None;
        };
        self.array_len_const_value(len)
    }

    fn runtime_array_accepts_const_string(&mut self, value: &ConstValue, ty: InternedTyId) -> bool {
        let ConstValue::String(value) = value else {
            return false;
        };
        if !self.runtime_array_is_char_array(ty) {
            return false;
        }
        self.runtime_array_len(ty)
            .is_none_or(|len| u64::try_from(value.chars().count()) == Ok(len))
    }

    fn runtime_array_is_char_array(&self, ty: InternedTyId) -> bool {
        let Some(TyKind::Array { elem, .. }) = self.ty_kind(ty) else {
            return false;
        };
        matches!(
            self.ty_kind(elem),
            Some(TyKind::Primitive(PrimitiveTy::Char))
        )
    }

    fn push_const_type_mismatch(&mut self, span: Span, expected: &str) {
        if self.should_suppress_typed_value_type_mismatch() {
            return;
        }
        let summary = format!("const value does not match expected {expected} type");
        let diagnostic = Diagnostic::user_error(codes::CONST, summary.clone())
            .primary(span, summary)
            .help("change the constant expression to produce the expected value type")
            .finish();
        self.diagnostics.push(diagnostic);
    }

    fn should_suppress_typed_value_type_mismatch(&mut self) -> bool {
        let Some(validation) = &mut self.typed_value_validation else {
            return false;
        };
        validation.found_type_mismatch = true;
        !validation.report_type_mismatches
    }

    fn push_const_array_length_mismatch(&mut self, span: Span, actual: usize, expected: u64) {
        if self.should_suppress_typed_value_type_mismatch() {
            return;
        }
        self.diagnostics.push(Diagnostic::user_error_at(
            codes::CONST,
            span,
            format!("const array length {actual} does not match expected length {expected}"),
        ));
    }

    fn push_const_missing_struct_field(&mut self, span: Span, name: &SymbolId) {
        let name = self.symbol_name(*name);
        self.diagnostics.push(Diagnostic::user_error_at(
            codes::CONST,
            span,
            format!("const struct value is missing field `{name}`"),
        ));
    }

    fn push_const_extra_struct_field(&mut self, span: Span, name: &SymbolId) {
        let name = self.symbol_name(*name);
        self.diagnostics.push(Diagnostic::user_error_at(
            codes::CONST,
            span,
            format!("const struct value has extra field `{name}`"),
        ));
    }

    fn push_const_primitive_mismatch(&mut self, span: Span, primitive: PrimitiveTy) {
        if self.should_suppress_typed_value_type_mismatch() {
            return;
        }
        let summary = format!(
            "const value does not match primitive type {}",
            primitive.name()
        );
        let diagnostic = Diagnostic::user_error(codes::CONST, summary.clone())
            .primary(span, summary)
            .help("change the constant expression to produce the expected primitive type")
            .finish();
        self.diagnostics.push(diagnostic);
    }
}

/// Byte order used to encode compile-time storage for the artifact target.
pub(crate) fn const_endianness(endian: nia_target::Endian) -> ConstEndianness {
    match endian {
        nia_target::Endian::Little => ConstEndianness::Little,
        nia_target::Endian::Big => ConstEndianness::Big,
    }
}
