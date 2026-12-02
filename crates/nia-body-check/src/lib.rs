// SPDX-License-Identifier: GPL-3.0-or-later
//! Typed body checking, semantic-fact production, and Body IR validation.
//!
//! The checker consumes resolved frontend products and emits diagnostics plus
//! independently reusable typed facts, static initializers, and Body IR. Query
//! callers select a product/filter explicitly so reachability and cache reuse
//! cannot silently alter which semantic work is performed.
//!
//! Function bodies, methods, globals, and static initializers are checked
//! here. The `SemanticFacts` product is the semantic surface: expression
//! types, call targets, coercions, and generic instantiations. `BodyIr` is the
//! runtime checked body with typed function bodies and static initializers.
//! Later phases consume these products explicitly instead of reading checker
//! side tables or rediscovering expression semantics from AST shape.
//!
//! Receiver call chains use contextual method goals when the receiver cannot
//! be typed independently and the call has an expected result. Candidate
//! discovery is restricted to visible extension methods and source-trait
//! implementations indexed by method name. Each candidate is instantiated from
//! the expected result and call arguments in an isolated checker snapshot,
//! then validated through the ordinary method and trait solvers. A failed
//! snapshot cannot publish diagnostics, semantic facts, generic instances, or
//! provider demands. A unique receiver type is confirmed by rerunning normal
//! checking in the owning checker; several receiver types produce an
//! ambiguity diagnostic. Reverse matching is equality-based and does not
//! invert coercions or associated projections.
//!
//! This probe/confirm layer handles bidirectional constraints inside one
//! expression chain. The function-local union-find pass is responsible for
//! structural equality and closure constraints across statements; it does not
//! duplicate nominal method lookup or generic candidate search.

use nia_ice::{Ice, IceResult};
use parking_lot::Mutex;
use std::cell::{OnceCell, RefCell};
use std::fmt;
use std::{
    collections::{HashMap, HashSet, VecDeque},
    rc::Rc,
    sync::Arc,
};

mod aggregates;
mod bir;
mod branches;
mod callable_views;
mod calls;
mod expr;
mod extension_lookup;
mod filter;
mod helpers;
mod inference;
mod inputs;
mod literals;
mod orchestration;
mod patterns;
mod pipeline;
mod places;
mod products;
mod projection_obligations;
mod projection_uses;
mod provider;
mod semantic_facts;
mod signature_scope;
mod stack_escapes;
mod statements;
mod static_init;
mod symbols;
mod trait_objects;
mod type_support;

use nia_ast::{
    Attribute, AttributeKind, BindingStmt, Block, Expr, ExprKind, FunctionItem, Stmt, StmtKind,
};
use nia_ast_walk::Visitor;
use nia_body_ir::BodyIr;
use nia_const_check::{ConstArrayLengths, ConstKey, ConstValue, ConstValues, TypedConstValue};
use nia_const_ir::ResolvedConstModule;
use nia_defs::{
    DefCollection, DefId, DefKind, ExtensionMethod, ExtensionMethods, VisibleExtensionMethod,
    VisibleExtensionMethods,
};
use nia_diagnostic::{Diagnostic, codes};
use nia_hash::FastHashMap;
use nia_ids::{
    BuiltinTraitMethod, GlobalDefId, InternedTyId, LocalId, ModuleId, ReceiverKind, Visibility,
};
use nia_item_signatures::{
    ConstSignature, EnumSignature, FunctionSignature, GlobalSignature, ItemSignatures,
    ProgramConstSignature, ProgramEnumSignature, ProgramFunctionSignature, ProgramGlobalSignature,
    ProgramStructSignature, ProgramTraitImplIndex, ProgramTraitImplSignature,
    ProgramTraitSignature, ProgramTypeAliasSignature, ProgramUnionSignature, StructSignature,
    TraitImplSignature, TraitSignature, TypeAliasSignature, UnionSignature,
};
use nia_item_tree::{ActiveModuleItemTree, ItemTreeNode, ItemTreeNodeKind};
use nia_layout::{Layouts, LocalLayouts};
use nia_local_resolve::LocalResolution;
use nia_mangle::mangle_symbol_id;
use nia_node_id::{NodeOriginTable, VersionedNodeKey};
use nia_program_signatures::{ProgramSignatureContext, ProgramSignatureLookup};
use nia_sema_ir::{
    AddressOfCoercion, AssociatedConstProjection, BracketSuffixResolution, BuiltinValue,
    ExprAdjustment, ExprAdjustmentPlan, FunctionPointerToCallableCoercion, FunctionReference,
    FunctionSemanticFactsBuilder, GenericInstantiation, MutableToReadonlyCoercion,
    PointerArrayToSliceCoercion, ResolvedCall, SemanticFacts, SemanticFactsBuilder,
    SemanticTraitMethodRef, SemanticUseTable, SemanticValueUse, TraitObjectCoercion,
    TraitObjectUpcast,
};
use nia_source::{SourcePath, SourceVersion};
use nia_span::Span;
use nia_symbol::{SymbolId, SymbolMap, ToSymbolId, known};
use nia_symbol_table::SymbolTable;
use nia_target::TargetConfig;
use nia_ty::{ArrayLenTy, ConstGenericArg, PrimitiveTy, TyKind, TypeStoreAppend};
use nia_type_lower::TypeLowering;
use nia_type_normalize::TypeNormalization;
use nia_value_resolve::ValueResolution;

use crate::projection_obligations::TraitObligation;
use extension_lookup::{BodyVisibleExtensionSource, ExtensionMethodLookup};
use filter::ActiveBodyCheckFilter;
use signature_scope::ProgramSignatureScope;

pub use inputs::{
    BodyCheckFilter, BodyCheckInput, BodyCheckSeed, BodyCheckWithProgramSignaturesInput, BodyConst,
    BodyLocalSignatures, BodyProgramContext, BodyVisibleExtensions, EditorMemberLookup,
    EditorMethodCandidate, EditorMethodProbe, EditorReceiver, FunctionCheckScope, ProgramConstMaps,
};
pub use orchestration::{
    check_editor_methods, check_module_bodies_with_layouts,
    check_module_bodies_with_program_signatures,
    check_module_bodies_with_program_signatures_and_layouts,
    check_module_bodies_with_program_signatures_and_layouts_with_timings,
};
use orchestration::{time_body_stage, time_body_stage_if_slow};
pub use products::{BodyCheck, BodyCheckProduct, PrecheckedBodyCheck};
pub use provider::{
    ProviderDemand, ProviderFactRevision, ProviderFactRevisionTransition, ProviderRequest,
    ProviderTypeArgument,
};

#[derive(Clone)]
struct BodyFailure {
    internal_error: Arc<Mutex<Option<Ice>>>,
}

impl BodyFailure {
    fn new() -> Self {
        Self {
            internal_error: Arc::new(Mutex::new(None)),
        }
    }

    fn record(&self, error: Ice) {
        let mut slot = self.internal_error.lock();
        if slot.is_none() {
            *slot = Some(error);
        }
    }

    fn internal_error(&self) -> Option<Ice> {
        self.internal_error.lock().clone()
    }
}

struct BodyTypeCx<'a> {
    store: &'a nia_ty::TypeStore,
    append: TypeStoreAppend,
    failure: BodyFailure,
}

impl<'a> BodyTypeCx<'a> {
    fn new(store: &'a nia_ty::TypeStore, module_id: ModuleId, failure: BodyFailure) -> Self {
        Self {
            store,
            append: store.append_for_module(module_id),
            failure,
        }
    }

    fn get(&self, ty: InternedTyId) -> Option<&TyKind> {
        self.store.get(ty)
    }

    fn intern(&self, kind: TyKind) -> InternedTyId {
        match self.append.intern(kind) {
            Ok(ty) => ty,
            Err(error) => {
                self.failure.record(error);
                self.store.error()
            }
        }
    }

    fn primitive(&self, primitive: PrimitiveTy) -> InternedTyId {
        self.intern(TyKind::Primitive(primitive))
    }

    fn error(&self) -> InternedTyId {
        self.intern(TyKind::Error)
    }
}

struct BodyChecker<'a> {
    editor_methods: Option<&'a EditorMethodProbe<'a>>,
    failure: BodyFailure,
    type_store: &'a nia_ty::TypeStore,
    active_item_tree: &'a ActiveModuleItemTree,
    defs: &'a DefCollection,
    program: BodyProgramContext<'a>,
    values: &'a ValueResolution,
    locals: &'a LocalResolution,
    semantic_uses: &'a SemanticUseTable,
    const_semantic_uses: OnceCell<SemanticUseTable>,
    type_resolution: &'a nia_type_resolve::TypeResolution,
    interner: BodyTypeCx<'a>,
    type_lowering: &'a TypeLowering,
    signatures: BodyLocalSignatures<'a>,
    const_signatures: &'a ItemSignatures,
    normalization: &'a TypeNormalization,
    dynamic_normalized_types: FastHashMap<InternedTyId, InternedTyId>,
    target: &'a TargetConfig,
    cpu_features: nia_target::CpuFeatures,
    const_eval: BodyConst<'a>,
    const_module: &'a ResolvedConstModule,
    layouts: &'a dyn LocalLayouts,
    extensions: BodyVisibleExtensionSource<'a>,
    program_extension_methods: &'a ExtensionMethods,
    program_signature_scope: ProgramSignatureScope<'a>,
    program_trait_impls: &'a [ProgramTraitImplSignature],
    program_trait_impl_index: Option<&'a ProgramTraitImplIndex>,
    program_const_values: &'a dyn Fn(ModuleId) -> Option<Arc<ConstValues>>,
    program_const_array_lengths: &'a dyn Fn(ModuleId) -> Option<Arc<ConstArrayLengths>>,
    program_const_module: &'a dyn Fn(ModuleId) -> Option<Arc<ResolvedConstModule>>,
    source_path: &'a SourcePath,
    source_text: &'a str,
    source_lines: std::cell::OnceCell<nia_source::SourceLineIndex>,
    symbols: &'a SymbolTable,
    extension_methods_by_id: Arc<HashMap<GlobalDefId, ExtensionMethodLookup>>,
    extension_method_lookup_cache: FastHashMap<GlobalDefId, ExtensionMethodLookup>,
    callable_extension_methods_by_name: SymbolMap<CallableExtensionMethods>,
    unowned_provider_demands: Rc<RefCell<HashSet<ProviderDemand>>>,
    provider_demands_by_function: Rc<RefCell<HashMap<GlobalDefId, HashSet<ProviderDemand>>>>,
    node_expr_types: FastHashMap<VersionedNodeKey, InternedTyId>,
    // Local validation evidence follows this checker's diagnostics. Probes
    // start empty; this is not a reusable semantic product or a type cache.
    checked_integer_literals: HashSet<(VersionedNodeKey, PrimitiveTy)>,
    node_bracket_suffix_resolutions: FastHashMap<VersionedNodeKey, BracketSuffixResolution>,
    node_expr_adjustments: FastHashMap<VersionedNodeKey, ExprAdjustmentPlan>,
    node_builtin_values: FastHashMap<VersionedNodeKey, BuiltinValue>,
    node_associated_const_projections: FastHashMap<VersionedNodeKey, AssociatedConstProjection>,
    node_array_repeat_counts: FastHashMap<VersionedNodeKey, ArrayLenTy>,
    node_pattern_values: FastHashMap<VersionedNodeKey, i128>,
    node_omitted_variants: FastHashMap<VersionedNodeKey, GlobalDefId>,
    node_resolved_calls: FastHashMap<VersionedNodeKey, ResolvedCall>,
    node_function_references: FastHashMap<VersionedNodeKey, FunctionReference>,
    inferred_closures: FastHashMap<VersionedNodeKey, inference::InferredClosureSignature>,
    inferred_local_closures: FastHashMap<LocalId, inference::InferredClosureSignature>,
    // Concrete contextual evidence only; ordinary checking still owns the
    // expression's actual type, callee selection, and instantiation facts.
    inferred_call_results: FastHashMap<VersionedNodeKey, InternedTyId>,
    generic_instantiations: Vec<GenericInstantiation>,
    function_facts: HashMap<GlobalDefId, FunctionSemanticFactsBuilder>,
    function_bodies: HashMap<GlobalDefId, Arc<nia_body_ir::TypedBody>>,
    global_inits: HashMap<GlobalDefId, Arc<nia_static_ir::StaticInit>>,
    static_init_refs: HashMap<GlobalDefId, nia_function_ir::FunctionBodyRefs>,
    local_types: HashMap<LocalId, InternedTyId>,
    global_types: HashMap<DefId, InternedTyId>,
    global_type_issues: HashMap<GlobalDefId, nia_item_signatures::ProgramGlobalTypeIssue>,
    /// Constant initializers whose checking reported an error. Body checking
    /// owns their typing; evaluating them only observes that error again.
    body_check_rejections: nia_const_check::BodyCheckRejections,
    const_types: HashMap<DefId, InternedTyId>,
    method_receiver_kinds: HashMap<GlobalDefId, Option<ReceiverKind>>,
    traits_by_method_name: SymbolMap<Vec<GlobalDefId>>,
    local_and_witness_traits_by_method: Option<Arc<SymbolMap<Vec<GlobalDefId>>>>,
    trait_impls_by_trait: FastHashMap<nia_ty::TraitId, Vec<usize>>,
    def_trait_obligations_cache: FastHashMap<DefId, Vec<TraitObligation>>,
    trait_obligation_resolution_cache:
        FastHashMap<TraitObligationResolutionKey, nia_trait_solve::TraitObligationResolution>,
    type_match_cache: FastHashMap<(InternedTyId, InternedTyId), bool>,
    diagnostics: Vec<Diagnostic>,
    diagnostic_owners: Vec<Option<GlobalDefId>>,
    timing: bool,
    timing_module_id: ModuleId,
    current_return: InternedTyId,
    current_def_id: Option<GlobalDefId>,
    current_global_def_id: Option<GlobalDefId>,
    // A naked function's body is its inline assembly alone.
    current_naked: bool,
    closure_ordinals: FastHashMap<VersionedNodeKey, u32>,
    current_param_locals: Vec<LocalId>,
    local_starts: std::cell::OnceCell<Vec<(usize, LocalId)>>,
    const_context_depth: usize,
    body_filter: ActiveBodyCheckFilter<'a>,
    /// Syntax-level control-flow facts for the function currently lowered.
    flow_summary: Option<HashMap<*const Block, bool>>,
    product: BodyCheckProduct,
    checked_functions: HashSet<GlobalDefId>,
    pending_functions: VecDeque<GlobalDefId>,
    profile: nia_timing::TimingAccumulator,
}

impl BodyChecker<'_> {
    fn record_internal(&self, error: Ice) {
        self.failure.record(error);
    }

    fn error_count(&self) -> usize {
        self.diagnostics
            .iter()
            .filter(|diagnostic| diagnostic.severity() == nia_diagnostic::Severity::Error)
            .count()
    }
}

struct CheckedStaticInitVisitor<'checker, 'context> {
    checker: &'checker mut BodyChecker<'context>,
}

impl<'ast> Visitor<'ast> for CheckedStaticInitVisitor<'_, '_> {
    fn visit_stmt(&mut self, stmt: &'ast Stmt) {
        if let StmtKind::Static(binding) = &stmt.kind {
            self.checker.lower_checked_static_init(stmt.span, binding);
        }
        nia_ast_walk::walk_stmt(self, stmt);
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct TraitObligationResolutionKey {
    current_def_id: Option<GlobalDefId>,
    self_ty: InternedTyId,
    trait_id: nia_ty::TraitId,
    trait_args: Vec<InternedTyId>,
    trait_const_args: Vec<ConstGenericArg>,
}

struct FunctionItemRef<'a> {
    item_span: Span,
    kind: DefKind,
    function: &'a FunctionItem,
}

#[derive(Debug, Clone, PartialEq)]
struct ReceiverBase {
    def_id: GlobalDefId,
    args: Vec<InternedTyId>,
    const_args: Vec<ConstGenericArg>,
    from_pointer: bool,
    has_readonly_pointer: bool,
}

/// How a method receiver value reaches the storage the method works on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ReceiverAccess {
    /// The value is the storage.
    Place,
    /// The value is a writable pointer, slice, or trait object to it.
    WritablePointer,
    /// The value is a read-only pointer, slice, or trait object to it.
    ReadOnlyPointer,
}

#[derive(Debug, Clone)]
struct CallableExtensionMethod {
    target_ty: InternedTyId,
    method: VisibleExtensionMethod,
    inaccessible_visibility: Option<Visibility>,
}

#[derive(Debug, Clone, Default)]
struct CallableExtensionMethods {
    methods: Vec<CallableExtensionMethod>,
    unbased_methods: Vec<usize>,
    methods_by_base: HashMap<GlobalDefId, Vec<usize>>,
    owner_targets: HashSet<GlobalDefId>,
}

pub(crate) fn generic_inst_base(expr: &Expr) -> &Expr {
    match &expr.kind {
        ExprKind::BracketSuffix { callee, .. } => callee,
        _ => expr,
    }
}

#[cfg(test)]
mod tests;
