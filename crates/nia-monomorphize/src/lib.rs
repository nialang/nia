// SPDX-License-Identifier: GPL-3.0-or-later
//! Reachability-driven monomorphization planning.
//!
//! The collector starts from concrete generic roots and expands recorded body
//! instantiation edges with the caller's type and const substitutions. A
//! `MonoInstanceKey` is the identity of a concrete function instance; the
//! `seen` set is updated before queueing so recursive calls reuse an existing
//! instance instead of growing forever. Type-depth and instance-count limits
//! turn genuinely non-converging generic recursion into diagnostics.
//!
//! Type and const arguments are stored in separate vectors throughout the
//! semantic IR. Every substitution record therefore carries two maps, rebuilt
//! from declaration-kind metadata, so an interleaved declaration such as
//! `N: usize, T` cannot bind `N` to `T`'s type argument. The same substitution
//! is applied to array lengths, nominal arguments, trait objects, and
//! associated-type projections. Projection expansion has an independent
//! active-set guard: a recursive projection remains symbolic rather than
//! recursing indefinitely.
//!
//! Instantiations are pre-indexed by source definition, and mangled type
//! symbols are cached during collection. Nested type arguments discovered
//! while expanding generic bodies are published through the canonical type
//! store and memoized by a substitution-id cache, so a recursive shape is
//! instantiated once per substitution map.
#![warn(missing_docs)]

use std::cell::RefCell;
use std::collections::{HashMap, HashSet, VecDeque};

use nia_ast::GenericParamKind;
use nia_const_check::ConstCheck;
use nia_defs::{DefCollection, DefKind};
use nia_diagnostic::{Diagnostic, codes};
use nia_ice::{Ice, IceResult};
use nia_ids::{DefId, GlobalConstExprId, GlobalDefId, InternedTyId, ModuleId};
use nia_item_signatures::{
    EnumSignature, ProgramEnumSignature, ProgramTraitImplIndex, ProgramTraitImplSignature,
};
use nia_layout::{Layouts, TargetDataLayout};
use nia_mangle::{
    MangleModuleId, MangleResolvers, MangleSymbolKind, StableSymbolKey, mangle_stable_symbol,
    mangle_symbol_id, mangle_type_with, stable_definition_key,
};
use nia_sema_ir::GenericInstantiation;
use nia_source::SourceIdentity;
use nia_span::Span;
use nia_symbol::{SymbolId, SymbolMap};
use nia_trait_solve::TraitSolverContext;
#[cfg(test)]
use nia_ty::TypeStoreAppend;
use nia_ty::{
    ArrayLenTy, AssociatedTypeBindingTy, ConstExprSummary, ConstGenericArg, ConstGenericValue,
    TyKind, TypeEquivalence, TypeStore,
};
use nia_type_normalize::TypeNormalization;

#[derive(Debug, Clone, PartialEq)]
/// Concrete generic instances and diagnostics produced for a program.
pub struct Monomorphization {
    /// Instances in deterministic discovery order.
    pub instances: Vec<MonoInstance>,
    /// Errors such as non-converging recursive instantiation or unresolved
    /// array lengths encountered while constructing symbols.
    pub diagnostics: Vec<Diagnostic>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
/// One concrete function or trait-method instance planned for lowering.
pub struct MonoInstance {
    /// Definition being instantiated.
    pub def_id: GlobalDefId,
    /// Module whose type store owns `self_arg` and `args`.
    pub arg_module_id: ModuleId,
    /// Concrete receiver type for an extension or trait method.
    pub self_arg: Option<InternedTyId>,
    /// Concrete type arguments in declaration type-parameter order.
    pub args: Vec<InternedTyId>,
    /// Concrete const arguments in declaration const-parameter order.
    pub const_args: Vec<ConstGenericArg>,
    /// Mangled backend symbol for this instance.
    pub symbol: String,
    /// Source span that requested the instance.
    pub span: Span,
}

#[derive(Debug, Clone, PartialEq)]
/// Module-local facts required to collect program-wide generic instances.
pub struct MonomorphizeModuleInput<'a> {
    /// Module owning the semantic facts.
    pub module_id: ModuleId,
    /// Stable source identity used by symbol mangling.
    pub source_identity: SourceIdentity,
    /// Stable package namespace used by canonical linkage symbols.
    pub symbol_package_identity: String,
    /// Definitions used to recover generic parameter kinds and names.
    pub defs: &'a DefCollection,
    /// Effective generic parameter names recovered from source definitions.
    pub generic_params: &'a HashMap<GlobalDefId, Vec<SymbolId>>,
    /// Type normalization product for this module.
    pub normalization: &'a TypeNormalization,
    /// Evaluated const expressions used by array-length symbol generation.
    pub const_eval: &'a ConstCheck,
    /// Source summaries used to report unresolved array lengths.
    pub const_expr_summaries: &'a HashMap<GlobalConstExprId, ConstExprSummary>,
    /// Layout facts used by trait projection resolution.
    pub layouts: Option<&'a Layouts>,
    /// Enums local to this module.
    pub local_enums: &'a HashMap<nia_ids::DefId, EnumSignature>,
    /// Program-wide enum signatures.
    pub program_enums: &'a HashMap<GlobalDefId, ProgramEnumSignature>,
    /// All visible trait impl signatures.
    pub trait_impls: &'a [ProgramTraitImplSignature],
    /// Acceleration index for `trait_impls`.
    pub trait_impl_index: &'a ProgramTraitImplIndex,
    /// Body-recorded generic calls and method instantiations.
    pub instantiations: &'a [GenericInstantiation],
}

/// Deferred value obligations and their semantic execution service.
#[derive(Default)]
pub struct ConstInstantiationContext<'a> {
    /// Evaluates closed const computations before they become instance identities.
    pub evaluate: Option<&'a nia_layout::ConstArgumentEvaluator<'a>>,
    /// Checked-once const uses indexed by their lexical function owner.
    pub obligations: Option<&'a HashMap<GlobalDefId, Vec<ConstGenericArg>>>,
}

/// Collects concrete instances reachable from all supplied module roots.
pub fn collect_monomorphizations(
    inputs: &[MonomorphizeModuleInput<'_>],
    source_identities: impl IntoIterator<Item = (ModuleId, SourceIdentity)>,
    type_store: &TypeStore,
    target_layout: TargetDataLayout,
    const_context: ConstInstantiationContext<'_>,
) -> IceResult<Monomorphization> {
    let target_pointer_width = target_layout
        .pointer_size
        .checked_mul(8)
        .and_then(|bits| u32::try_from(bits).ok())
        .filter(|bits| matches!(bits, 32 | 64))
        .ok_or_else(|| Ice::new("monomorphization requires a supported target pointer width"))?;
    for input in inputs {
        if let Some(layouts) = input.layouts {
            if layouts.module_id != input.module_id {
                return Err(Ice::new(format!(
                    "monomorphization layout owner {:?} does not match input module {:?}",
                    layouts.module_id, input.module_id
                )));
            }
            if layouts.target != target_layout {
                return Err(Ice::new(format!(
                    "monomorphization layout for module {:?} does not match the artifact target",
                    input.module_id
                )));
            }
        }
    }
    let empty_trait_impl_index = ProgramTraitImplIndex::default();
    let mut collector = MonoCollector {
        type_store,
        target_pointer_width,
        const_context,
        const_evaluations: HashMap::new(),
        const_evaluation_failures: 0,
        source_identities: source_identities.into_iter().collect(),
        symbol_package_identities: inputs
            .iter()
            .map(|input| (input.module_id, input.symbol_package_identity.clone()))
            .collect(),
        defs_by_module: inputs
            .iter()
            .map(|input| (input.module_id, input.defs))
            .collect(),
        generic_params_by_def: inputs
            .iter()
            .flat_map(|input| {
                input
                    .generic_params
                    .iter()
                    .map(|(def, params)| (*def, params.clone()))
            })
            .collect(),
        normalizations_by_module: inputs
            .iter()
            .map(|input| (input.module_id, input.normalization))
            .collect(),
        const_by_module: inputs
            .iter()
            .map(|input| (input.module_id, input.const_eval))
            .collect(),
        const_expr_summaries_by_module: inputs
            .iter()
            .map(|input| (input.module_id, input.const_expr_summaries))
            .collect(),
        layouts_by_module: inputs
            .iter()
            .filter_map(|input| input.layouts.map(|layouts| (input.module_id, layouts)))
            .collect(),
        local_enums_by_module: inputs
            .iter()
            .map(|input| (input.module_id, input.local_enums))
            .collect(),
        program_enums: inputs
            .first()
            .map(|input| input.program_enums)
            .unwrap_or(&EMPTY_PROGRAM_ENUMS),
        trait_impls: inputs.first().map(|input| input.trait_impls).unwrap_or(&[]),
        trait_impl_index: inputs
            .first()
            .map(|input| input.trait_impl_index)
            .unwrap_or(&empty_trait_impl_index),
        instantiations_by_source: collect_instantiations_by_source(inputs),
        source_instantiation_edges: collect_source_instantiation_edges(inputs),
        recorded_generics_by_def: collect_recorded_generics_by_def(inputs),
        instances: Vec::new(),
        seen: HashSet::new(),
        type_symbols: HashMap::new(),
        def_names: HashMap::new(),
        type_instantiations: HashMap::new(),
        type_substitutions: Vec::new(),
        type_substitution_ids: HashMap::new(),
        effective_generics: HashMap::new(),
        effective_const_generics: HashMap::new(),
        missing_array_len_diagnostics: HashSet::new(),
        missing_source_identity_diagnostics: HashSet::new(),
        diagnostics: Vec::new(),
        internal_error: None,
    };
    for input in inputs {
        collector.collect_module(input);
    }
    let product = Monomorphization {
        instances: collector.instances,
        diagnostics: collector.diagnostics,
    };
    match collector.internal_error {
        Some(error) => Err(error.with_context("collecting monomorphized instances")),
        None => Ok(product),
    }
}

struct MonoCollector<'a> {
    const_context: ConstInstantiationContext<'a>,
    const_evaluations: HashMap<(ModuleId, Span, ConstGenericArg), Result<ConstGenericArg, ()>>,
    const_evaluation_failures: usize,
    type_store: &'a TypeStore,
    target_pointer_width: u32,
    source_identities: HashMap<ModuleId, SourceIdentity>,
    symbol_package_identities: HashMap<ModuleId, String>,
    defs_by_module: HashMap<ModuleId, &'a DefCollection>,
    generic_params_by_def: HashMap<GlobalDefId, Vec<SymbolId>>,
    normalizations_by_module: HashMap<ModuleId, &'a TypeNormalization>,
    const_by_module: HashMap<ModuleId, &'a ConstCheck>,
    const_expr_summaries_by_module:
        HashMap<ModuleId, &'a HashMap<GlobalConstExprId, ConstExprSummary>>,
    layouts_by_module: HashMap<ModuleId, &'a Layouts>,
    local_enums_by_module: HashMap<ModuleId, &'a HashMap<nia_ids::DefId, EnumSignature>>,
    program_enums: &'a HashMap<GlobalDefId, ProgramEnumSignature>,
    trait_impls: &'a [ProgramTraitImplSignature],
    trait_impl_index: &'a ProgramTraitImplIndex,
    instantiations_by_source: HashMap<GlobalDefId, Vec<usize>>,
    source_instantiation_edges: Vec<SourceInstantiationEdge>,
    recorded_generics_by_def: HashMap<GlobalDefId, Vec<SymbolId>>,
    instances: Vec<MonoInstance>,
    seen: HashSet<MonoInstanceKey>,
    type_symbols: HashMap<(ModuleId, InternedTyId), String>,
    def_names: HashMap<GlobalDefId, SymbolId>,
    type_instantiations: HashMap<TypeInstantiationKey, InternedTyId>,
    type_substitutions: Vec<TypeSubstitution>,
    type_substitution_ids: HashMap<TypeSubstitutionKey, TypeSubstitutionId>,
    effective_generics: HashMap<GlobalDefId, Vec<SymbolId>>,
    effective_const_generics: HashMap<GlobalDefId, Vec<SymbolId>>,
    missing_array_len_diagnostics: HashSet<GlobalConstExprId>,
    missing_source_identity_diagnostics: HashSet<ModuleId>,
    diagnostics: Vec<Diagnostic>,
    internal_error: Option<Ice>,
}

static EMPTY_PROGRAM_ENUMS: std::sync::LazyLock<HashMap<GlobalDefId, ProgramEnumSignature>> =
    std::sync::LazyLock::new(HashMap::new);
static EMPTY_LOCAL_ENUMS: std::sync::LazyLock<HashMap<DefId, EnumSignature>> =
    std::sync::LazyLock::new(HashMap::new);
#[cfg(test)]
static EMPTY_GENERIC_PARAMS: std::sync::LazyLock<HashMap<GlobalDefId, Vec<SymbolId>>> =
    std::sync::LazyLock::new(HashMap::new);
#[cfg(test)]
static EMPTY_PROGRAM_TRAIT_IMPL_INDEX: std::sync::LazyLock<ProgramTraitImplIndex> =
    std::sync::LazyLock::new(ProgramTraitImplIndex::default);

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct MonoInstanceKey {
    def_id: GlobalDefId,
    arg_module_id: ModuleId,
    self_arg: Option<InternedTyId>,
    args: Vec<InternedTyId>,
    const_args: Vec<ConstGenericArg>,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct TypeInstantiationKey {
    module_id: ModuleId,
    ty: InternedTyId,
    substitutions: TypeSubstitutionId,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ProjectionInstantiationKey {
    self_ty: InternedTyId,
    trait_id: nia_ty::TraitId,
    trait_args: Vec<InternedTyId>,
    trait_const_args: Vec<ConstGenericArg>,
    name: SymbolId,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
struct TypeSubstitutionId(usize);

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct TypeSubstitutionKey {
    self_arg: Option<InternedTyId>,
    substitutions: Vec<(SymbolId, InternedTyId)>,
    const_substitutions: Vec<(SymbolId, ConstGenericArg)>,
}

#[derive(Debug, Clone, Default)]
struct TypeSubstitution {
    self_arg: Option<InternedTyId>,
    substitutions: SymbolMap<InternedTyId>,
    const_substitutions: SymbolMap<ConstGenericArg>,
}

#[derive(Debug, Default)]
struct GenericSubstitutions {
    types: Vec<(SymbolId, InternedTyId)>,
    consts: Vec<(SymbolId, ConstGenericArg)>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct SourceInstantiationEdge {
    source_module_id: ModuleId,
    def_id: GlobalDefId,
    self_arg: Option<InternedTyId>,
    args: Vec<InternedTyId>,
    const_args: Vec<ConstGenericArg>,
    span: Span,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct PendingMonoInstance {
    key: MonoInstanceKey,
    span: Span,
}

// These limits are compiler resource guards, not semantic restrictions: a
// repeated concrete key is deduplicated before either limit is charged.
const MAX_MONOMORPHIZED_INSTANCES: usize = 1024;
const MAX_MONOMORPHIZED_INSTANCE_TYPE_DEPTH: usize = 256;

impl MonoCollector<'_> {
    fn collect_module(&mut self, input: &MonomorphizeModuleInput<'_>) {
        let mut pending = VecDeque::new();
        for instantiation in input.instantiations {
            if !self.is_generic_def(instantiation.def_id) {
                continue;
            }
            if instantiation
                .source_def_id
                .is_some_and(|source_def_id| self.is_generic_def(source_def_id))
                && (self.args_contain_generic_param(&instantiation.args)
                    || self.const_args_contain_generic_param(&instantiation.const_args))
            {
                continue;
            }
            let key = MonoInstanceKey {
                def_id: instantiation.def_id,
                arg_module_id: input.module_id,
                self_arg: instantiation.self_arg,
                args: instantiation.args.clone(),
                const_args: instantiation.const_args.clone(),
            };
            self.enqueue_instance(&mut pending, key, instantiation.span);
        }
        self.expand_pending_instances(pending);
    }

    fn is_generic_def(&mut self, def_id: GlobalDefId) -> bool {
        if self.has_recorded_generics(def_id) {
            return true;
        }
        if self.generic_params_by_def.contains_key(&def_id) {
            return true;
        }
        let Some(defs) = self.defs_by_module.get(&def_id.module_id) else {
            return false;
        };
        let Some(def) = defs.defs.get(def_id.def_id) else {
            return false;
        };
        if !matches!(
            def.kind,
            DefKind::Function | DefKind::Method | DefKind::TraitMethod
        ) {
            return false;
        }
        !self.effective_generics_for(def_id).is_empty()
    }

    fn compute_effective_generics(&self, def_id: GlobalDefId) -> Vec<SymbolId> {
        if let Some(generics) = self.recorded_generics(def_id) {
            return generics.to_vec();
        }
        if let Some(generics) = self.generic_params_by_def.get(&def_id) {
            return generics.clone();
        }
        let Some(defs) = self.defs_by_module.get(&def_id.module_id) else {
            return Vec::new();
        };
        let Some(def) = defs.defs.get(def_id.def_id) else {
            return Vec::new();
        };
        if def.kind == DefKind::TraitMethod {
            let mut generics = def
                .parent
                .and_then(|parent| defs.defs.get(parent))
                .map(|parent| parent.generics.clone())
                .unwrap_or_default();
            generics.extend(def.generics.clone());
            return generics;
        }
        let mut generics = def
            .parent
            .and_then(|parent| defs.defs.get(parent))
            .map(|parent| parent.generics.clone())
            .unwrap_or_default();
        generics.extend(def.generics.clone());
        generics
    }

    fn effective_generics_for(&mut self, def_id: GlobalDefId) -> &[SymbolId] {
        if !self.effective_generics.contains_key(&def_id) {
            let generics = self.compute_effective_generics(def_id);
            self.effective_generics.insert(def_id, generics);
        }
        self.effective_generics
            .get(&def_id)
            .map(Vec::as_slice)
            .unwrap_or(&[])
    }

    fn compute_effective_const_generics(&self, def_id: GlobalDefId) -> Vec<SymbolId> {
        let Some(defs) = self.defs_by_module.get(&def_id.module_id) else {
            return Vec::new();
        };
        let Some(def) = defs.defs.get(def_id.def_id) else {
            return Vec::new();
        };
        let inherited = def
            .parent
            .and_then(|parent| defs.defs.get(parent))
            .into_iter()
            .flat_map(|parent| &parent.generic_params);
        inherited
            .chain(&def.generic_params)
            .filter_map(|param| {
                matches!(param.kind, GenericParamKind::Const { .. }).then_some(param.name)
            })
            .collect()
    }

    fn effective_const_generics_for(&mut self, def_id: GlobalDefId) -> &[SymbolId] {
        if !self.effective_const_generics.contains_key(&def_id) {
            let generics = self.compute_effective_const_generics(def_id);
            self.effective_const_generics.insert(def_id, generics);
        }
        self.effective_const_generics
            .get(&def_id)
            .map(Vec::as_slice)
            .unwrap_or(&[])
    }

    fn has_recorded_generics(&self, def_id: GlobalDefId) -> bool {
        self.recorded_generics_by_def.contains_key(&def_id)
    }

    fn args_contain_generic_param(&self, args: &[InternedTyId]) -> bool {
        args.iter()
            .copied()
            .any(|arg| self.ty_contains_generic_param(arg))
    }

    fn const_args_contain_generic_param(&self, args: &[ConstGenericArg]) -> bool {
        args.iter()
            .any(|arg| arg.contains_generic(|ty| self.ty_contains_generic_param(ty)))
    }

    fn ty_contains_generic_param(&self, ty: InternedTyId) -> bool {
        let Some(kind) = self.type_kind(ty) else {
            return false;
        };
        match kind {
            TyKind::GenericParam(_) | TyKind::SelfParam => true,
            TyKind::Tuple(elems) => elems
                .iter()
                .any(|elem| self.ty_contains_generic_param(*elem)),
            TyKind::ClosureState {
                owner_instance,
                captures,
                params,
                return_type,
                ..
            } => {
                owner_instance.is_some_and(|owner| {
                    owner
                        .self_arg
                        .is_some_and(|ty| self.ty_contains_generic_param(ty))
                        || owner
                            .args
                            .iter()
                            .any(|ty| self.ty_contains_generic_param(*ty))
                        || owner.const_args.iter().any(|arg| {
                            arg.contains_generic(|ty| self.ty_contains_generic_param(ty))
                        })
                }) || captures
                    .iter()
                    .chain(params.iter())
                    .any(|ty| self.ty_contains_generic_param(*ty))
                    || self.ty_contains_generic_param(return_type)
            }
            TyKind::Pointer { elem, .. }
            | TyKind::VolatilePointer { elem, .. }
            | TyKind::Slice { elem, .. }
            | TyKind::SlicePointee { elem } => self.ty_contains_generic_param(elem),
            TyKind::Array { len, elem } => {
                (match &len {
                    ArrayLenTy::GenericParam(_) => true,
                    ArrayLenTy::Builtin { ty, .. } => self.ty_contains_generic_param(*ty),
                    ArrayLenTy::Computation(expr) => {
                        expr.contains_generic(&mut |ty| self.ty_contains_generic_param(ty))
                    }
                    _ => false,
                }) || self.ty_contains_generic_param(elem)
            }
            TyKind::Range { bound, .. } => {
                bound.is_some_and(|bound| self.ty_contains_generic_param(bound))
            }
            TyKind::FunctionPointer {
                params,
                return_type,
                ..
            }
            | TyKind::Callable {
                params,
                return_type,
                ..
            }
            | TyKind::CallablePointee {
                params,
                return_type,
            } => {
                params
                    .iter()
                    .any(|param| self.ty_contains_generic_param(*param))
                    || self.ty_contains_generic_param(return_type)
            }
            TyKind::FunctionItem {
                self_arg,
                args,
                const_args,
                params,
                return_type,
                ..
            } => {
                self_arg.is_some_and(|ty| self.ty_contains_generic_param(ty))
                    || args.iter().any(|arg| self.ty_contains_generic_param(*arg))
                    || self.const_args_contain_generic_param(&const_args)
                    || params
                        .iter()
                        .any(|param| self.ty_contains_generic_param(*param))
                    || self.ty_contains_generic_param(return_type)
            }
            TyKind::Optional { elem } => self.ty_contains_generic_param(elem),
            TyKind::ErrorUnion { error, value } => {
                self.ty_contains_generic_param(error) || self.ty_contains_generic_param(value)
            }
            TyKind::Nominal {
                args, const_args, ..
            } => {
                args.iter().any(|arg| self.ty_contains_generic_param(*arg))
                    || self.const_args_contain_generic_param(&const_args)
            }
            TyKind::BuiltinTrait { args, .. } => {
                args.iter().any(|arg| self.ty_contains_generic_param(*arg))
            }
            TyKind::TraitObject {
                trait_args,
                trait_const_args,
                associated_type_bindings,
                ..
            }
            | TyKind::TraitObjectPointee {
                trait_args,
                trait_const_args,
                associated_type_bindings,
                ..
            } => {
                trait_args
                    .iter()
                    .any(|arg| self.ty_contains_generic_param(*arg))
                    || self.const_args_contain_generic_param(&trait_const_args)
                    || associated_type_bindings.iter().any(|binding| {
                        binding
                            .trait_args
                            .iter()
                            .any(|arg| self.ty_contains_generic_param(*arg))
                            || self.const_args_contain_generic_param(&binding.trait_const_args)
                            || self.ty_contains_generic_param(binding.ty)
                    })
            }
            TyKind::Projection {
                self_ty,
                trait_args,
                trait_const_args,
                ..
            } => {
                self.ty_contains_generic_param(self_ty)
                    || trait_args
                        .iter()
                        .any(|arg| self.ty_contains_generic_param(*arg))
                    || self.const_args_contain_generic_param(&trait_const_args)
            }
            TyKind::Primitive(_)
            | TyKind::Opaque
            | TyKind::BuiltinType(_)
            | TyKind::Vector { .. }
            | TyKind::ConstOnly
            | TyKind::Error => false,
        }
    }

    fn recorded_generics(&self, def_id: GlobalDefId) -> Option<&[SymbolId]> {
        self.recorded_generics_by_def
            .get(&def_id)
            .map(Vec::as_slice)
    }

    fn expand_pending_instances(&mut self, mut pending: VecDeque<PendingMonoInstance>) {
        let mut expanded = HashSet::new();
        while let Some(pending_instance) = pending.pop_front() {
            if !expanded.insert(pending_instance.key.clone()) {
                continue;
            }

            // Edges were recorded in the generic source body. Instantiate both
            // argument vectors with the current concrete caller before adding
            // the callee key to the queue.
            let substitutions = self.generic_substitutions_for_instance(&pending_instance.key);
            let self_arg = pending_instance.key.self_arg;
            let substitution_id = self.intern_ordered_substitutions(
                self_arg,
                substitutions.types,
                substitutions.consts,
            );
            if let Some(obligations) = self
                .const_context
                .obligations
                .and_then(|all| all.get(&pending_instance.key.def_id))
                .cloned()
            {
                for arg in obligations {
                    self.instantiate_const_arg(
                        pending_instance.key.def_id.module_id,
                        &arg,
                        substitution_id,
                    );
                }
            }
            let edge_indices = self
                .instantiations_by_source
                .get(&pending_instance.key.def_id)
                .cloned()
                .unwrap_or_default();
            for edge_index in edge_indices {
                let Some(edge) = self.source_instantiation_edges.get(edge_index) else {
                    continue;
                };
                let source_module_id = edge.source_module_id;
                let edge_def_id = edge.def_id;
                let edge_span = edge.span;
                let edge_self_arg = edge.self_arg;
                let edge_args = edge.args.clone();
                let edge_const_args = edge.const_args.clone();
                if !self.is_generic_def(edge_def_id) {
                    continue;
                }
                let self_arg = edge_self_arg.map(|self_arg| {
                    self.instantiate_ty(source_module_id, self_arg, substitution_id)
                });
                let args = self.instantiate_args(source_module_id, &edge_args, substitution_id);
                let const_args = self.instantiate_const_args(
                    source_module_id,
                    &edge_const_args,
                    substitution_id,
                );
                let edge_key = MonoInstanceKey {
                    def_id: edge_def_id,
                    arg_module_id: source_module_id,
                    self_arg,
                    args,
                    const_args,
                };
                self.enqueue_instance(&mut pending, edge_key, edge_span);
            }
        }
    }

    fn enqueue_instance(
        &mut self,
        pending: &mut VecDeque<PendingMonoInstance>,
        mut key: MonoInstanceKey,
        span: Span,
    ) {
        if key
            .self_arg
            .is_some_and(|self_arg| self.ty_contains_generic_param(self_arg))
            || self.args_contain_generic_param(&key.args)
            || self.const_args_contain_generic_param(&key.const_args)
        {
            return;
        }
        let substitutions = self.intern_ordered_substitutions(None, vec![], vec![]);
        let failure_count = self.const_evaluation_failures;
        key.self_arg = key
            .self_arg
            .map(|ty| self.instantiate_ty(key.arg_module_id, ty, substitutions));
        key.args = self.instantiate_args(key.arg_module_id, &key.args, substitutions);
        key.const_args =
            self.instantiate_const_args(key.arg_module_id, &key.const_args, substitutions);
        if self.internal_error.is_some()
            || self.const_evaluation_failures != failure_count
            || !self.seen.insert(key.clone())
        {
            return;
        }
        if self.instances.len() >= MAX_MONOMORPHIZED_INSTANCES {
            self.report_instance_limit(span, &key);
            return;
        }
        if key.self_arg.is_some_and(|self_arg| {
            self.ty_exceeds_instance_depth(self_arg, MAX_MONOMORPHIZED_INSTANCE_TYPE_DEPTH)
        }) || key
            .args
            .iter()
            .any(|arg| self.ty_exceeds_instance_depth(*arg, MAX_MONOMORPHIZED_INSTANCE_TYPE_DEPTH))
            || key.const_args.iter().any(|arg| {
                arg.any_type(|ty| {
                    self.ty_exceeds_instance_depth(ty, MAX_MONOMORPHIZED_INSTANCE_TYPE_DEPTH)
                })
            })
        {
            self.report_instance_type_depth_limit(span, &key);
            return;
        }
        let Some(symbol) = self.instance_symbol(&key) else {
            return;
        };
        self.instances.push(MonoInstance {
            def_id: key.def_id,
            arg_module_id: key.arg_module_id,
            self_arg: key.self_arg,
            args: key.args.clone(),
            const_args: key.const_args.clone(),
            symbol,
            span,
        });
        pending.push_back(PendingMonoInstance { key, span });
    }

    fn report_instance_limit(&mut self, span: Span, key: &MonoInstanceKey) {
        let name = mangle_symbol_id(self.def_name(key.def_id));
        self.diagnostics.push(
            Diagnostic::user_error(codes::LLVM_CODEGEN,
                "generic instantiation did not converge before the instance limit",
            )
            .primary(
                span,
                format!(
                    "instantiating `{name}` would exceed the monomorphization instance limit"
                ),
            )
            .note(
                "recursive calls to an already-seen concrete generic instance are allowed and reuse the existing monomorphized function",
            )
            .note(
                "this usually means a recursive generic call keeps producing new type arguments, such as T, &T, &&T, ...",
            )
            .help("move the recursion behind a runtime representation or make the recursive call reuse a finite set of concrete type arguments")
            .debug("limit", MAX_MONOMORPHIZED_INSTANCES)
            .debug("known_instances", self.instances.len())
            .debug("def_id", key.def_id)
            .debug("arg_module_id", key.arg_module_id)
            .finish(),
        );
    }

    fn report_instance_type_depth_limit(&mut self, span: Span, key: &MonoInstanceKey) {
        let name = mangle_symbol_id(self.def_name(key.def_id));
        self.diagnostics.push(
            Diagnostic::user_error(codes::LLVM_CODEGEN,
                "generic instantiation did not converge before the type depth limit",
            )
            .primary(
                span,
                format!(
                    "instantiating `{name}` would exceed the monomorphization type depth limit"
                ),
            )
            .note(
                "recursive calls to an already-seen concrete generic instance are allowed and reuse the existing monomorphized function",
            )
            .note(
                "this usually means a recursive generic call keeps growing a type argument, such as T, &T, &&T, ...",
            )
            .help("move the recursion behind a runtime representation or make the recursive call reuse a finite set of concrete type arguments")
            .debug("type_depth_limit", MAX_MONOMORPHIZED_INSTANCE_TYPE_DEPTH)
            .debug("known_instances", self.instances.len())
            .debug("def_id", key.def_id)
            .debug("arg_module_id", key.arg_module_id)
            .finish(),
        );
    }

    fn ty_exceeds_instance_depth(&self, ty: InternedTyId, remaining: usize) -> bool {
        if remaining == 0 {
            return true;
        }
        let Some(kind) = self.type_kind(ty) else {
            return false;
        };
        let next = remaining - 1;
        match kind {
            TyKind::Tuple(elems) => elems
                .iter()
                .any(|elem| self.ty_exceeds_instance_depth(*elem, next)),
            TyKind::ClosureState {
                owner_instance,
                captures,
                params,
                return_type,
                ..
            } => {
                owner_instance.is_some_and(|owner| {
                    owner
                        .self_arg
                        .is_some_and(|ty| self.ty_exceeds_instance_depth(ty, next))
                        || owner
                            .args
                            .iter()
                            .any(|ty| self.ty_exceeds_instance_depth(*ty, next))
                        || owner
                            .const_args
                            .iter()
                            .any(|arg| arg.any_type(|ty| self.ty_exceeds_instance_depth(ty, next)))
                }) || captures
                    .iter()
                    .chain(params.iter())
                    .any(|ty| self.ty_exceeds_instance_depth(*ty, next))
                    || self.ty_exceeds_instance_depth(return_type, next)
            }
            TyKind::Pointer { elem, .. }
            | TyKind::VolatilePointer { elem, .. }
            | TyKind::Slice { elem, .. }
            | TyKind::SlicePointee { elem } => self.ty_exceeds_instance_depth(elem, next),
            TyKind::Array { len, elem } => {
                self.ty_exceeds_instance_depth(elem, next)
                    || matches!(len, ArrayLenTy::Builtin { ty, .. }
                        if self.ty_exceeds_instance_depth(ty, next))
            }
            TyKind::Range { bound, .. } => {
                bound.is_some_and(|bound| self.ty_exceeds_instance_depth(bound, next))
            }
            TyKind::FunctionPointer {
                params,
                return_type,
                ..
            }
            | TyKind::Callable {
                params,
                return_type,
                ..
            }
            | TyKind::CallablePointee {
                params,
                return_type,
            } => {
                params
                    .iter()
                    .any(|param| self.ty_exceeds_instance_depth(*param, next))
                    || self.ty_exceeds_instance_depth(return_type, next)
            }
            TyKind::FunctionItem {
                self_arg,
                args,
                const_args,
                params,
                return_type,
                ..
            } => {
                self_arg.is_some_and(|ty| self.ty_exceeds_instance_depth(ty, next))
                    || args
                        .iter()
                        .any(|arg| self.ty_exceeds_instance_depth(*arg, next))
                    || const_args
                        .iter()
                        .any(|arg| arg.any_type(|ty| self.ty_exceeds_instance_depth(ty, next)))
                    || params
                        .iter()
                        .any(|param| self.ty_exceeds_instance_depth(*param, next))
                    || self.ty_exceeds_instance_depth(return_type, next)
            }
            TyKind::Optional { elem } => self.ty_exceeds_instance_depth(elem, next),
            TyKind::ErrorUnion { error, value } => {
                self.ty_exceeds_instance_depth(error, next)
                    || self.ty_exceeds_instance_depth(value, next)
            }
            TyKind::Nominal {
                args, const_args, ..
            } => {
                args.iter()
                    .any(|arg| self.ty_exceeds_instance_depth(*arg, next))
                    || const_args
                        .iter()
                        .any(|arg| arg.any_type(|ty| self.ty_exceeds_instance_depth(ty, next)))
            }
            TyKind::BuiltinTrait { args, .. } => args
                .iter()
                .any(|arg| self.ty_exceeds_instance_depth(*arg, next)),
            TyKind::TraitObject {
                trait_args,
                trait_const_args,
                associated_type_bindings,
                ..
            }
            | TyKind::TraitObjectPointee {
                trait_args,
                trait_const_args,
                associated_type_bindings,
                ..
            } => {
                trait_args
                    .iter()
                    .any(|arg| self.ty_exceeds_instance_depth(*arg, next))
                    || trait_const_args
                        .iter()
                        .any(|arg| arg.any_type(|ty| self.ty_exceeds_instance_depth(ty, next)))
                    || associated_type_bindings.iter().any(|binding| {
                        binding
                            .trait_args
                            .iter()
                            .any(|arg| self.ty_exceeds_instance_depth(*arg, next))
                            || binding.trait_const_args.iter().any(|arg| {
                                arg.any_type(|ty| self.ty_exceeds_instance_depth(ty, next))
                            })
                            || self.ty_exceeds_instance_depth(binding.ty, next)
                    })
            }
            TyKind::Projection {
                self_ty,
                trait_args,
                trait_const_args,
                ..
            } => {
                self.ty_exceeds_instance_depth(self_ty, next)
                    || trait_args
                        .iter()
                        .any(|arg| self.ty_exceeds_instance_depth(*arg, next))
                    || trait_const_args
                        .iter()
                        .any(|arg| arg.any_type(|ty| self.ty_exceeds_instance_depth(ty, next)))
            }
            TyKind::GenericParam(_)
            | TyKind::SelfParam
            | TyKind::Opaque
            | TyKind::Primitive(_)
            | TyKind::BuiltinType(_)
            | TyKind::Vector { .. }
            | TyKind::ConstOnly
            | TyKind::Error => false,
        }
    }

    fn generic_substitutions_for_instance(
        &mut self,
        key: &MonoInstanceKey,
    ) -> GenericSubstitutions {
        // Semantic IR stores type and const arguments separately, while the
        // declaration list is mixed. Filter by kind before zipping each map.
        let generics = self.effective_generics_for(key.def_id).to_vec();
        let const_generics = self.effective_const_generics_for(key.def_id).to_vec();
        let const_generic_set = const_generics.iter().copied().collect::<HashSet<_>>();
        let substitutions = generics
            .into_iter()
            .filter(|name| !const_generic_set.contains(name))
            .zip(key.args.iter().copied())
            .collect();
        let const_substitutions = const_generics
            .into_iter()
            .zip(key.const_args.iter().cloned())
            .collect();
        GenericSubstitutions {
            types: substitutions,
            consts: const_substitutions,
        }
    }

    fn instantiate_args(
        &mut self,
        module_id: ModuleId,
        args: &[InternedTyId],
        substitutions: TypeSubstitutionId,
    ) -> Vec<InternedTyId> {
        args.iter()
            .map(|arg| self.instantiate_ty(module_id, *arg, substitutions))
            .collect()
    }

    fn instantiate_const_args(
        &mut self,
        module_id: ModuleId,
        args: &[ConstGenericArg],
        substitutions: TypeSubstitutionId,
    ) -> Vec<ConstGenericArg> {
        args.iter()
            .map(|arg| self.instantiate_const_arg(module_id, arg, substitutions))
            .collect()
    }

    fn instantiate_const_arg(
        &mut self,
        module_id: ModuleId,
        arg: &ConstGenericArg,
        substitutions: TypeSubstitutionId,
    ) -> ConstGenericArg {
        let const_substitutions = self
            .type_substitutions
            .get(substitutions.0)
            .map(|substitutions| substitutions.const_substitutions.clone())
            .unwrap_or_default();
        let this = std::cell::RefCell::new(&mut *self);
        let substituted: Result<ConstGenericArg, std::convert::Infallible> =
            nia_ty::substitute_const_generic_arg(
                arg,
                &|name| const_substitutions.get(name).cloned(),
                &|ty| {
                    Ok(this
                        .borrow_mut()
                        .instantiate_ty(module_id, ty, substitutions))
                },
            );
        match substituted {
            Ok(arg) => {
                let arg = self.canonicalize_const_arg(arg);
                let evaluated = self.evaluate_closed_const_arg(arg);
                self.canonicalize_const_arg(evaluated)
            }
        }
    }

    /// Canonicalizes closed scalar identities before they become instance keys.
    /// Layout queries and evaluated const expressions denote values, so their
    /// form must follow the declared primitive type rather than whichever
    /// evaluator path produced the value. The type itself is normalized, so an
    /// alias such as `type Len = usize` is the same carrier as `usize`. This
    /// keeps `4`, `3 + 1`, and `size[u32]()` on one linkage identity.
    fn canonicalize_const_arg(&mut self, mut arg: ConstGenericArg) -> ConstGenericArg {
        arg.ty = self.normalized_carrier(arg.ty);
        let Some(TyKind::Primitive(primitive)) = self.type_store.get(arg.ty) else {
            return arg;
        };
        let primitive = *primitive;
        let folded = match arg.value.clone() {
            ConstGenericValue::ConstExpr(id) => self
                .const_by_module
                .get(&id.module_id)
                .and_then(|check| check.array_lengths.get(&id))
                .map(|value| ConstGenericValue::Int(nia_ty::IntConst::unsigned((*value).into()))),
            ConstGenericValue::Layout { builtin, ty } => self
                .layouts_by_module
                .values()
                .find_map(|layouts| layouts.types.get(&ty))
                .map(|layout| {
                    ConstGenericValue::Int(nia_ty::IntConst::unsigned(
                        layout.builtin_value(builtin).into(),
                    ))
                }),
            value => Some(value),
        };
        if let Some(value) = folded {
            match value.canonical_for(primitive, self.target_pointer_width) {
                Ok(value) => arg.value = value,
                Err(error) => self.record_internal_error(Ice::new(format!(
                    "checked const argument is not a value of its type: {error}"
                ))),
            }
        }
        arg
    }

    /// The normalized form of a const argument's type. Type identities are
    /// program-wide, and the module that lowered the type normalized it as a
    /// signature root.
    fn normalized_carrier(&self, ty: InternedTyId) -> InternedTyId {
        self.normalizations_by_module
            .values()
            .find_map(|normalization| normalization.normalized.get(&ty).copied())
            .unwrap_or(ty)
    }

    fn evaluate_closed_const_arg(&mut self, arg: ConstGenericArg) -> ConstGenericArg {
        if !matches!(arg.value, ConstGenericValue::Computation(_))
            || arg.contains_generic(|ty| self.ty_contains_generic_param(ty))
        {
            return arg;
        }
        let Some(evaluate) = self.const_context.evaluate else {
            self.record_internal_error(Ice::new(
                "closed instance computation has no semantic evaluator",
            ));
            return arg;
        };
        let ConstGenericValue::Computation(term) = &arg.value else {
            unreachable!()
        };
        // Provenance is outside term identity, but failed obligations belong to
        // source sites. Repeated visits to one substituted site share its cause.
        let key = (term.module_id, term.span, arg.clone());
        if let Some(cached) = self.const_evaluations.get(&key) {
            return match cached {
                Ok(value) => value.clone(),
                Err(()) => {
                    self.const_evaluation_failures += 1;
                    arg
                }
            };
        }
        match evaluate(&arg) {
            Ok(Ok(value)) => {
                self.const_evaluations.insert(key, Ok(value.clone()));
                value
            }
            Ok(Err(diagnostics)) => {
                self.const_evaluation_failures += 1;
                self.const_evaluations.insert(key, Err(()));
                self.diagnostics.extend(diagnostics);
                arg
            }
            Err(error) => {
                self.record_internal_error(error);
                arg
            }
        }
    }

    fn instantiate_array_len(
        &mut self,
        module_id: ModuleId,
        len: &ArrayLenTy,
        substitutions: TypeSubstitutionId,
    ) -> ArrayLenTy {
        match len {
            ArrayLenTy::Computation(expr) => {
                let arg = ConstGenericArg {
                    ty: self.intern_working_ty(
                        module_id,
                        TyKind::Primitive(nia_ty::PrimitiveTy::Usize),
                    ),
                    value: ConstGenericValue::Computation(expr.clone()),
                };
                nia_ty::array_len_from_const_arg(&self.instantiate_const_arg(
                    module_id,
                    &arg,
                    substitutions,
                ))
                .unwrap_or_else(|| len.clone())
            }
            ArrayLenTy::GenericParam(name) => self
                .type_substitutions
                .get(substitutions.0)
                .and_then(|substitutions| substitutions.const_substitutions.get(name))
                .and_then(nia_ty::array_len_from_const_arg)
                .unwrap_or_else(|| len.clone()),
            ArrayLenTy::Builtin { builtin, ty } => ArrayLenTy::Builtin {
                builtin: *builtin,
                ty: self.instantiate_ty(module_id, *ty, substitutions),
            },
            ArrayLenTy::Infer | ArrayLenTy::ConstValue(_) | ArrayLenTy::ConstExpr(_) => len.clone(),
        }
    }

    fn instantiate_ty(
        &mut self,
        module_id: ModuleId,
        ty: InternedTyId,
        substitutions: TypeSubstitutionId,
    ) -> InternedTyId {
        self.instantiate_ty_inner(module_id, ty, substitutions, &mut Vec::new())
    }

    fn instantiate_ty_inner(
        &mut self,
        module_id: ModuleId,
        ty: InternedTyId,
        substitutions: TypeSubstitutionId,
        active_projections: &mut Vec<ProjectionInstantiationKey>,
    ) -> InternedTyId {
        let key = TypeInstantiationKey {
            module_id,
            ty,
            substitutions,
        };
        let can_use_cache = active_projections.is_empty();
        let const_failure_count = self.const_evaluation_failures;
        if can_use_cache && let Some(cached) = self.type_instantiations.get(&key).copied() {
            return cached;
        }
        let Some(kind) = self.type_kind(ty) else {
            return ty;
        };
        let instantiated = match kind {
            TyKind::GenericParam(name) => self
                .type_substitutions
                .get(substitutions.0)
                .and_then(|substitutions| substitutions.substitutions.get(&name))
                .copied()
                .unwrap_or(ty),
            TyKind::SelfParam => self
                .type_substitutions
                .get(substitutions.0)
                .and_then(|substitutions| substitutions.self_arg)
                .unwrap_or(ty),
            TyKind::Opaque | TyKind::BuiltinType(_) => ty,
            TyKind::Tuple(elems) => {
                let elems = elems
                    .iter()
                    .map(|elem| {
                        self.instantiate_ty_inner(
                            module_id,
                            *elem,
                            substitutions,
                            active_projections,
                        )
                    })
                    .collect();
                self.intern_working_ty(module_id, TyKind::Tuple(elems))
            }
            TyKind::ClosureState {
                closure_id,
                captures,
                params,
                return_type,
                owner_instance,
            } => {
                let owner_instance = owner_instance.map(|owner| nia_ty::ClosureOwnerInstance {
                    arg_module_id: owner.arg_module_id,
                    self_arg: owner.self_arg.map(|ty| {
                        self.instantiate_ty_inner(module_id, ty, substitutions, active_projections)
                    }),
                    args: owner
                        .args
                        .iter()
                        .map(|ty| {
                            self.instantiate_ty_inner(
                                module_id,
                                *ty,
                                substitutions,
                                active_projections,
                            )
                        })
                        .collect(),
                    const_args: owner
                        .const_args
                        .iter()
                        .map(|arg| self.instantiate_const_arg(module_id, arg, substitutions))
                        .collect(),
                });
                let captures = captures
                    .iter()
                    .map(|ty| {
                        self.instantiate_ty_inner(module_id, *ty, substitutions, active_projections)
                    })
                    .collect();
                let params = params
                    .iter()
                    .map(|ty| {
                        self.instantiate_ty_inner(module_id, *ty, substitutions, active_projections)
                    })
                    .collect();
                let return_type = self.instantiate_ty_inner(
                    module_id,
                    return_type,
                    substitutions,
                    active_projections,
                );
                self.intern_working_ty(
                    module_id,
                    TyKind::ClosureState {
                        closure_id,
                        owner_instance,
                        captures,
                        params,
                        return_type,
                    },
                )
            }
            TyKind::Pointer { is_readonly, elem } => {
                let elem =
                    self.instantiate_ty_inner(module_id, elem, substitutions, active_projections);
                self.intern_working_ty(module_id, TyKind::Pointer { is_readonly, elem })
            }
            TyKind::VolatilePointer { is_readonly, elem } => {
                let elem =
                    self.instantiate_ty_inner(module_id, elem, substitutions, active_projections);
                self.intern_working_ty(module_id, TyKind::VolatilePointer { is_readonly, elem })
            }
            TyKind::Slice { is_readonly, elem } => {
                let elem =
                    self.instantiate_ty_inner(module_id, elem, substitutions, active_projections);
                self.intern_working_ty(module_id, TyKind::Slice { is_readonly, elem })
            }
            TyKind::SlicePointee { elem } => {
                let elem =
                    self.instantiate_ty_inner(module_id, elem, substitutions, active_projections);
                self.intern_working_ty(module_id, TyKind::SlicePointee { elem })
            }
            TyKind::Array { len, elem } => {
                let len = self.instantiate_array_len(module_id, &len, substitutions);
                let elem =
                    self.instantiate_ty_inner(module_id, elem, substitutions, active_projections);
                self.intern_working_ty(module_id, TyKind::Array { len, elem })
            }
            TyKind::Nominal {
                def_id,
                args,
                const_args,
            } => {
                let args = args
                    .iter()
                    .map(|arg| {
                        self.instantiate_ty_inner(
                            module_id,
                            *arg,
                            substitutions,
                            active_projections,
                        )
                    })
                    .collect();
                let const_args = const_args
                    .iter()
                    .map(|arg| self.instantiate_const_arg(module_id, arg, substitutions))
                    .collect();
                self.intern_working_ty(
                    module_id,
                    TyKind::Nominal {
                        def_id,
                        args,
                        const_args,
                    },
                )
            }
            TyKind::Projection {
                self_ty,
                trait_id,
                trait_args,
                trait_const_args,
                name,
            } => {
                let self_ty = self.instantiate_ty_inner(
                    module_id,
                    self_ty,
                    substitutions,
                    active_projections,
                );
                let trait_args: Vec<InternedTyId> = trait_args
                    .iter()
                    .map(|arg| {
                        self.instantiate_ty_inner(
                            module_id,
                            *arg,
                            substitutions,
                            active_projections,
                        )
                    })
                    .collect();
                let trait_const_args: Vec<ConstGenericArg> = trait_const_args
                    .iter()
                    .map(|arg| self.instantiate_const_arg(module_id, arg, substitutions))
                    .collect();
                let projection_key = ProjectionInstantiationKey {
                    self_ty,
                    trait_id,
                    trait_args: trait_args.clone(),
                    trait_const_args: trait_const_args.clone(),
                    name,
                };
                let projection = self.intern_working_ty(
                    module_id,
                    TyKind::Projection {
                        self_ty,
                        trait_id,
                        trait_args: trait_args.clone(),
                        trait_const_args: trait_const_args.clone(),
                        name,
                    },
                );
                if active_projections.iter().any(|active| {
                    projection_keys_match_semantic(
                        self.type_store,
                        &self.const_by_module,
                        active,
                        &projection_key,
                    )
                }) {
                    projection
                } else {
                    active_projections.push(projection_key.clone());
                    let resolved = self
                        .resolve_associated_type_projection(
                            module_id,
                            self_ty,
                            trait_id,
                            &trait_args,
                            &trait_const_args,
                            &name,
                        )
                        .map(|resolved| {
                            self.instantiate_ty_inner(
                                module_id,
                                resolved,
                                substitutions,
                                active_projections,
                            )
                        });
                    active_projections.pop();
                    resolved.unwrap_or(projection)
                }
            }
            TyKind::Range { kind, bound } => {
                let bound = bound.map(|bound| {
                    self.instantiate_ty_inner(module_id, bound, substitutions, active_projections)
                });
                self.intern_working_ty(module_id, TyKind::Range { kind, bound })
            }
            TyKind::FunctionPointer {
                params,
                return_type,
                is_variadic,
                abi,
            } => {
                let params = params
                    .iter()
                    .map(|param| {
                        self.instantiate_ty_inner(
                            module_id,
                            *param,
                            substitutions,
                            active_projections,
                        )
                    })
                    .collect();
                let return_type = self.instantiate_ty_inner(
                    module_id,
                    return_type,
                    substitutions,
                    active_projections,
                );
                self.intern_working_ty(
                    module_id,
                    TyKind::FunctionPointer {
                        params,
                        return_type,
                        is_variadic,
                        abi,
                    },
                )
            }
            TyKind::FunctionItem {
                def_id,
                arg_module_id,
                self_arg,
                args,
                const_args,
                params,
                return_type,
                is_variadic,
            } => {
                let self_arg = self_arg.map(|ty| {
                    self.instantiate_ty_inner(module_id, ty, substitutions, active_projections)
                });
                let args = args
                    .iter()
                    .map(|arg| {
                        self.instantiate_ty_inner(
                            module_id,
                            *arg,
                            substitutions,
                            active_projections,
                        )
                    })
                    .collect();
                let const_args = const_args
                    .iter()
                    .map(|arg| self.instantiate_const_arg(module_id, arg, substitutions))
                    .collect();
                let params = params
                    .iter()
                    .map(|param| {
                        self.instantiate_ty_inner(
                            module_id,
                            *param,
                            substitutions,
                            active_projections,
                        )
                    })
                    .collect();
                let return_type = self.instantiate_ty_inner(
                    module_id,
                    return_type,
                    substitutions,
                    active_projections,
                );
                self.intern_working_ty(
                    module_id,
                    TyKind::FunctionItem {
                        def_id,
                        arg_module_id,
                        self_arg,
                        args,
                        const_args,
                        params,
                        return_type,
                        is_variadic,
                    },
                )
            }
            TyKind::Callable {
                is_readonly,
                params,
                return_type,
            } => {
                let params = params
                    .iter()
                    .map(|param| {
                        self.instantiate_ty_inner(
                            module_id,
                            *param,
                            substitutions,
                            active_projections,
                        )
                    })
                    .collect();
                let return_type = self.instantiate_ty_inner(
                    module_id,
                    return_type,
                    substitutions,
                    active_projections,
                );
                self.intern_working_ty(
                    module_id,
                    TyKind::Callable {
                        is_readonly,
                        params,
                        return_type,
                    },
                )
            }
            TyKind::CallablePointee {
                params,
                return_type,
            } => {
                let params = params
                    .iter()
                    .map(|param| {
                        self.instantiate_ty_inner(
                            module_id,
                            *param,
                            substitutions,
                            active_projections,
                        )
                    })
                    .collect();
                let return_type = self.instantiate_ty_inner(
                    module_id,
                    return_type,
                    substitutions,
                    active_projections,
                );
                self.intern_working_ty(
                    module_id,
                    TyKind::CallablePointee {
                        params,
                        return_type,
                    },
                )
            }
            TyKind::Optional { elem } => {
                let elem =
                    self.instantiate_ty_inner(module_id, elem, substitutions, active_projections);
                self.intern_working_ty(module_id, TyKind::Optional { elem })
            }
            TyKind::ErrorUnion { error, value } => {
                let error =
                    self.instantiate_ty_inner(module_id, error, substitutions, active_projections);
                let value =
                    self.instantiate_ty_inner(module_id, value, substitutions, active_projections);
                self.intern_working_ty(module_id, TyKind::ErrorUnion { error, value })
            }
            TyKind::BuiltinTrait { trait_id, args } => {
                let args = args
                    .iter()
                    .map(|arg| {
                        self.instantiate_ty_inner(
                            module_id,
                            *arg,
                            substitutions,
                            active_projections,
                        )
                    })
                    .collect();
                self.intern_working_ty(module_id, TyKind::BuiltinTrait { trait_id, args })
            }
            TyKind::TraitObject {
                trait_id,
                trait_args,
                trait_const_args,
                associated_type_bindings,
                is_readonly,
            } => {
                let trait_args = trait_args
                    .iter()
                    .map(|arg| {
                        self.instantiate_ty_inner(
                            module_id,
                            *arg,
                            substitutions,
                            active_projections,
                        )
                    })
                    .collect();
                let trait_const_args = trait_const_args
                    .iter()
                    .map(|arg| self.instantiate_const_arg(module_id, arg, substitutions))
                    .collect();
                let associated_type_bindings = associated_type_bindings
                    .iter()
                    .map(|binding| AssociatedTypeBindingTy {
                        trait_id: binding.trait_id,
                        trait_args: binding
                            .trait_args
                            .iter()
                            .map(|arg| {
                                self.instantiate_ty_inner(
                                    module_id,
                                    *arg,
                                    substitutions,
                                    active_projections,
                                )
                            })
                            .collect(),
                        trait_const_args: binding
                            .trait_const_args
                            .iter()
                            .map(|arg| self.instantiate_const_arg(module_id, arg, substitutions))
                            .collect(),
                        name: binding.name,
                        ty: self.instantiate_ty_inner(
                            module_id,
                            binding.ty,
                            substitutions,
                            active_projections,
                        ),
                    })
                    .collect();
                self.intern_working_ty(
                    module_id,
                    TyKind::TraitObject {
                        trait_id,
                        trait_args,
                        trait_const_args,
                        associated_type_bindings,
                        is_readonly,
                    },
                )
            }
            TyKind::TraitObjectPointee {
                trait_id,
                trait_args,
                trait_const_args,
                associated_type_bindings,
            } => {
                let trait_args = trait_args
                    .iter()
                    .map(|arg| {
                        self.instantiate_ty_inner(
                            module_id,
                            *arg,
                            substitutions,
                            active_projections,
                        )
                    })
                    .collect();
                let trait_const_args = trait_const_args
                    .iter()
                    .map(|arg| self.instantiate_const_arg(module_id, arg, substitutions))
                    .collect();
                let associated_type_bindings = associated_type_bindings
                    .iter()
                    .map(|binding| AssociatedTypeBindingTy {
                        trait_id: binding.trait_id,
                        trait_args: binding
                            .trait_args
                            .iter()
                            .map(|arg| {
                                self.instantiate_ty_inner(
                                    module_id,
                                    *arg,
                                    substitutions,
                                    active_projections,
                                )
                            })
                            .collect(),
                        trait_const_args: binding
                            .trait_const_args
                            .iter()
                            .map(|arg| self.instantiate_const_arg(module_id, arg, substitutions))
                            .collect(),
                        name: binding.name,
                        ty: self.instantiate_ty_inner(
                            module_id,
                            binding.ty,
                            substitutions,
                            active_projections,
                        ),
                    })
                    .collect();
                self.intern_working_ty(
                    module_id,
                    TyKind::TraitObjectPointee {
                        trait_id,
                        trait_args,
                        trait_const_args,
                        associated_type_bindings,
                    },
                )
            }
            TyKind::Primitive(_) | TyKind::Vector { .. } | TyKind::ConstOnly | TyKind::Error => ty,
        };
        if can_use_cache && self.const_evaluation_failures == const_failure_count {
            self.type_instantiations.insert(key, instantiated);
        }
        instantiated
    }

    fn resolve_associated_type_projection(
        &mut self,
        module_id: ModuleId,
        self_ty: InternedTyId,
        trait_id: nia_ty::TraitId,
        trait_args: &[InternedTyId],
        trait_const_args: &[ConstGenericArg],
        name: &SymbolId,
    ) -> Option<InternedTyId> {
        let normalization = *self.normalizations_by_module.get(&module_id)?;
        let local_enums = self
            .local_enums_by_module
            .get(&module_id)
            .copied()
            .unwrap_or(&EMPTY_LOCAL_ENUMS);
        let layouts = self.layouts_by_module.get(&module_id).copied();
        let program_fieldless_enum = |def_id| {
            self.program_enums
                .get(&def_id)
                .is_some_and(|enum_| enum_.signature.is_fieldless())
        };
        let context = TraitSolverContext {
            type_store: self.type_store,
            normalization,
            trait_impls: self.trait_impls,
            trait_impl_index: Some(self.trait_impl_index),
            layouts: layouts.map(|layouts| layouts as &dyn nia_layout::LocalLayouts),
            program_layouts: None,
            type_layout: None,
            local_module_id: module_id,
            local_enums,
            program_fieldless_enum: Some(&program_fieldless_enum),
            const_expr_value: None,
            impl_is_visible: None,
        };
        let mut solver = context.solver_with_associated_type_assumptions(&[], &[]);
        match solver.resolve_associated_type(self_ty, trait_id, trait_args, trait_const_args, name)
        {
            Ok(resolved) => resolved,
            Err(error) => {
                self.record_internal_error(error);
                None
            }
        }
    }

    fn intern_working_ty(&mut self, module_id: ModuleId, kind: TyKind) -> InternedTyId {
        match self.type_store.append_for_module(module_id).intern(kind) {
            Ok(ty) => ty,
            Err(error) => {
                self.record_internal_error(error);
                self.type_store.error()
            }
        }
    }

    fn record_internal_error(&mut self, error: Ice) {
        if self.internal_error.is_none() {
            self.internal_error = Some(error);
        }
    }

    fn type_kind(&self, ty: InternedTyId) -> Option<TyKind> {
        self.type_store.get(ty).cloned()
    }

    fn intern_ordered_substitutions(
        &mut self,
        self_arg: Option<InternedTyId>,
        substitutions: Vec<(SymbolId, InternedTyId)>,
        const_substitutions: Vec<(SymbolId, ConstGenericArg)>,
    ) -> TypeSubstitutionId {
        self.intern_type_substitution_key(TypeSubstitutionKey {
            self_arg,
            substitutions,
            const_substitutions,
        })
    }

    fn intern_type_substitution_key(&mut self, key: TypeSubstitutionKey) -> TypeSubstitutionId {
        if let Some(id) = self.type_substitution_ids.get(&key) {
            return *id;
        }
        let id = TypeSubstitutionId(self.type_substitutions.len());
        self.type_substitutions.push(TypeSubstitution {
            self_arg: key.self_arg,
            substitutions: key.substitutions.iter().cloned().collect(),
            const_substitutions: key.const_substitutions.iter().cloned().collect(),
        });
        self.type_substitution_ids.insert(key, id);
        id
    }

    fn instance_symbol(&mut self, key: &MonoInstanceKey) -> Option<String> {
        let mut args = Vec::new();
        if let Some(self_arg) = key.self_arg {
            args.push(self.type_symbol(key.arg_module_id, self_arg));
        }
        args.extend(
            key.args
                .iter()
                .map(|arg| self.type_symbol(key.arg_module_id, *arg)),
        );
        args.extend(
            key.const_args
                .iter()
                .map(|arg| self.const_arg_symbol(key.arg_module_id, arg)),
        );
        args.push(format!(
            "context:{:016x}",
            self.module_mangle_id(key.arg_module_id).raw()
        ));
        let name = mangle_symbol_id(self.def_name(key.def_id));
        let package = self
            .symbol_package_identities
            .get(&key.def_id.module_id)
            .cloned()
            .or_else(|| {
                self.record_internal_error(Ice::new(
                    "monomorphized definition is missing package symbol identity",
                ));
                None
            })?;
        let symbol_key = match StableSymbolKey::new(
            package,
            self.module_mangle_id(key.def_id.module_id),
            stable_definition_key(key.def_id),
            name,
            MangleSymbolKind::Function,
            args,
        ) {
            Ok(key) => key,
            Err(error) => {
                self.record_internal_error(error);
                return None;
            }
        };
        Some(mangle_stable_symbol(&symbol_key))
    }

    fn const_arg_symbol(&mut self, module_id: ModuleId, arg: &ConstGenericArg) -> String {
        let ty = self.type_symbol(module_id, arg.ty);
        let value = match &arg.value {
            ConstGenericValue::Computation(expr) => {
                let store = self.type_store;
                let this = RefCell::new(&mut *self);
                nia_mangle::mangle_const_computation(
                    store,
                    expr,
                    &mut |module| this.borrow_mut().module_mangle_id(module),
                    &mut |def| mangle_symbol_id(this.borrow_mut().def_name(def)),
                    &mut |_| None,
                )
            }
            ConstGenericValue::GenericParam(name) => {
                format!("g{}", mangle_symbol_id(*name))
            }
            ConstGenericValue::ConstExpr(id) => {
                format!(
                    "expr__s{:016x}__c{}",
                    self.module_mangle_id(id.module_id).raw(),
                    id.const_expr_id.stable_label()
                )
            }
            ConstGenericValue::Int(value) => {
                let sign = if value.is_signed() { "i" } else { "u" };
                format!("{sign}{}", value.bits())
            }
            ConstGenericValue::Bool(value) => format!("b{}", u8::from(*value)),
            ConstGenericValue::Char(value) => format!("c{}", *value as u32),
            ConstGenericValue::Layout { builtin, ty } => {
                format!(
                    "builtin_{}_{}",
                    builtin.name(),
                    self.type_symbol(module_id, *ty)
                )
            }
        };
        format!("c_{ty}_{value}")
    }

    fn def_name(&mut self, def_id: GlobalDefId) -> SymbolId {
        if let Some(name) = self.def_names.get(&def_id) {
            return *name;
        }
        let name = def_name(&self.defs_by_module, def_id);
        self.def_names.insert(def_id, name);
        name
    }

    fn type_symbol(&mut self, module_id: ModuleId, ty: InternedTyId) -> String {
        if let Some(symbol) = self.type_symbols.get(&(module_id, ty)) {
            return symbol.clone();
        }
        let defs_by_module = &self.defs_by_module;
        let def_names = &mut self.def_names;
        let const_by_module = &self.const_by_module;
        let const_expr_summaries_by_module = &self.const_expr_summaries_by_module;
        let missing_array_len_diagnostics = &mut self.missing_array_len_diagnostics;
        let diagnostics = RefCell::new(Vec::new());
        let missing_source_identity_diagnostics =
            RefCell::new(&mut self.missing_source_identity_diagnostics);
        let source_identities = &self.source_identities;
        let symbol = mangle_type_with(
            self.type_store,
            ty,
            MangleResolvers::new(
                |module_id| {
                    module_mangle_id_or_diagnose(
                        source_identities,
                        module_id,
                        &mut missing_source_identity_diagnostics.borrow_mut(),
                        &mut diagnostics.borrow_mut(),
                    )
                },
                |def_id| cached_def_name(defs_by_module, def_names, def_id),
                |id| {
                    array_len(
                        const_by_module,
                        const_expr_summaries_by_module,
                        missing_array_len_diagnostics,
                        &mut diagnostics.borrow_mut(),
                        id,
                    )
                },
            ),
        );
        self.diagnostics.extend(diagnostics.into_inner());
        self.type_symbols.insert((module_id, ty), symbol.clone());
        symbol
    }

    fn module_mangle_id(&mut self, module_id: ModuleId) -> MangleModuleId {
        module_mangle_id_or_diagnose(
            &self.source_identities,
            module_id,
            &mut self.missing_source_identity_diagnostics,
            &mut self.diagnostics,
        )
    }
}

struct MonoTypeEquivalence<'a> {
    type_store: &'a TypeStore,
    const_by_module: &'a HashMap<ModuleId, &'a ConstCheck>,
}

impl TypeEquivalence for MonoTypeEquivalence<'_> {
    fn ty_kind_for_equiv(&self, ty: InternedTyId) -> Option<&TyKind> {
        self.type_store.get(ty)
    }

    fn same_array_len_for_equiv(&self, left: &ArrayLenTy, right: &ArrayLenTy) -> bool {
        match (left, right) {
            (
                ArrayLenTy::Builtin {
                    builtin: left_builtin,
                    ty: left_ty,
                },
                ArrayLenTy::Builtin {
                    builtin: right_builtin,
                    ty: right_ty,
                },
            ) => left_builtin == right_builtin && self.same_type_for_equiv(*left_ty, *right_ty),
            (ArrayLenTy::ConstValue(left), ArrayLenTy::ConstExpr(right))
            | (ArrayLenTy::ConstExpr(right), ArrayLenTy::ConstValue(left)) => self
                .const_by_module
                .get(&right.module_id)
                .and_then(|const_check| const_check.array_lengths.get(right).copied())
                .is_some_and(|right| left == &right),
            (ArrayLenTy::ConstExpr(left), ArrayLenTy::ConstExpr(right)) => {
                left == right
                    || self
                        .const_by_module
                        .get(&left.module_id)
                        .and_then(|const_check| const_check.array_lengths.get(left).copied())
                        .zip(
                            self.const_by_module
                                .get(&right.module_id)
                                .and_then(|const_check| {
                                    const_check.array_lengths.get(right).copied()
                                }),
                        )
                        .is_some_and(|(left, right)| left == right)
            }
            _ => left == right,
        }
    }

    fn same_type_for_equiv(&self, left: InternedTyId, right: InternedTyId) -> bool {
        left == right || self.compute_same_type_for_equiv(left, right)
    }

    fn same_const_generic_args_for_equiv(
        &self,
        left: &[ConstGenericArg],
        right: &[ConstGenericArg],
    ) -> bool {
        left.len() == right.len()
            && left.iter().zip(right).all(|(left, right)| {
                self.same_type_for_equiv(left.ty, right.ty)
                    && match (&left.value, &right.value) {
                        (ConstGenericValue::Int(left), ConstGenericValue::Int(right)) => {
                            left.bits() == right.bits()
                        }
                        (ConstGenericValue::Int(left), ConstGenericValue::ConstExpr(right))
                        | (ConstGenericValue::ConstExpr(right), ConstGenericValue::Int(left)) => {
                            self.const_by_module
                                .get(&right.module_id)
                                .and_then(|const_check| {
                                    const_check.array_lengths.get(right).copied()
                                })
                                .is_some_and(|right| left.bits() == u128::from(right))
                        }
                        (
                            ConstGenericValue::ConstExpr(left),
                            ConstGenericValue::ConstExpr(right),
                        ) => {
                            left == right
                                || self
                                    .const_by_module
                                    .get(&left.module_id)
                                    .and_then(|const_check| {
                                        const_check.array_lengths.get(left).copied()
                                    })
                                    .zip(self.const_by_module.get(&right.module_id).and_then(
                                        |const_check| const_check.array_lengths.get(right).copied(),
                                    ))
                                    .is_some_and(|(left, right)| left == right)
                        }
                        (left, right) => left == right,
                    }
            })
    }
}

fn projection_keys_match_semantic(
    type_store: &TypeStore,
    const_by_module: &HashMap<ModuleId, &ConstCheck>,
    left: &ProjectionInstantiationKey,
    right: &ProjectionInstantiationKey,
) -> bool {
    let equivalence = MonoTypeEquivalence {
        type_store,
        const_by_module,
    };
    left.trait_id == right.trait_id
        && left.name == right.name
        && equivalence.same_type_for_equiv(left.self_ty, right.self_ty)
        && left.trait_args.len() == right.trait_args.len()
        && left
            .trait_args
            .iter()
            .zip(&right.trait_args)
            .all(|(left, right)| equivalence.same_type_for_equiv(*left, *right))
        && equivalence
            .same_const_generic_args_for_equiv(&left.trait_const_args, &right.trait_const_args)
}

fn module_mangle_id_or_diagnose(
    source_identities: &HashMap<ModuleId, SourceIdentity>,
    module_id: ModuleId,
    missing_source_identity_diagnostics: &mut HashSet<ModuleId>,
    diagnostics: &mut Vec<Diagnostic>,
) -> MangleModuleId {
    if let Some(source_identity) = source_identities.get(&module_id) {
        return MangleModuleId::from_normalized_source_path(source_identity.normalized_path());
    }
    if missing_source_identity_diagnostics.insert(module_id) {
        diagnostics.push(Diagnostic::internal_error_at(
            codes::INVALID_BACKEND_IR,
            Span::default(),
            format!("missing source identity for monomorphized module {module_id:?}"),
        ));
    }
    MangleModuleId::from_normalized_source_path(&format!(
        "<missing-module-{}>",
        module_id.local_index()
    ))
}

fn array_len(
    const_by_module: &HashMap<ModuleId, &ConstCheck>,
    const_expr_summaries_by_module: &HashMap<
        ModuleId,
        &HashMap<GlobalConstExprId, ConstExprSummary>,
    >,
    missing_array_len_diagnostics: &mut HashSet<GlobalConstExprId>,
    diagnostics: &mut Vec<Diagnostic>,
    id: GlobalConstExprId,
) -> Option<u64> {
    let value = const_by_module
        .get(&id.module_id)
        .and_then(|const_eval| const_eval.array_lengths.get(&id).copied());
    if value.is_none() && missing_array_len_diagnostics.insert(id.clone()) {
        let span = const_expr_summaries_by_module
            .get(&id.module_id)
            .and_then(|summaries| summaries.get(&id))
            .map(|summary| summary.span)
            .unwrap_or_default();
        diagnostics.push(
            Diagnostic::user_error(
                codes::LLVM_CODEGEN,
                "array length was not evaluated before monomorphization symbol generation",
            )
            .primary(span, "array length expression has no evaluated value")
            .note(
                "monomorphization needs the concrete element count to produce a stable instance symbol",
            )
            .help("make the length expression a valid compile-time constant")
            .debug("const_expr", id)
            .finish(),
        );
    }
    value
}

fn def_name(defs_by_module: &HashMap<ModuleId, &DefCollection>, def_id: GlobalDefId) -> SymbolId {
    defs_by_module
        .get(&def_id.module_id)
        .and_then(|defs| defs.defs.get(def_id.def_id))
        .map(|def| def.name)
        .unwrap_or_else(|| SymbolId::from_stable_hash(def_id.def_id.0))
}

fn cached_def_name(
    defs_by_module: &HashMap<ModuleId, &DefCollection>,
    def_names: &mut HashMap<GlobalDefId, SymbolId>,
    def_id: GlobalDefId,
) -> String {
    if let Some(name) = def_names.get(&def_id) {
        return mangle_symbol_id(*name);
    }
    let name = def_name(defs_by_module, def_id);
    def_names.insert(def_id, name);
    mangle_symbol_id(name)
}

fn collect_instantiations_by_source(
    inputs: &[MonomorphizeModuleInput<'_>],
) -> HashMap<GlobalDefId, Vec<usize>> {
    let mut by_source: HashMap<GlobalDefId, Vec<usize>> = HashMap::new();
    let mut edge_index = 0;
    for input in inputs {
        for instantiation in input.instantiations {
            let Some(source_def_id) = instantiation.source_def_id else {
                continue;
            };
            by_source.entry(source_def_id).or_default().push(edge_index);
            edge_index += 1;
        }
    }
    by_source
}

fn collect_source_instantiation_edges(
    inputs: &[MonomorphizeModuleInput<'_>],
) -> Vec<SourceInstantiationEdge> {
    let mut edges = Vec::new();
    for input in inputs {
        for instantiation in input.instantiations {
            let Some(source_def_id) = instantiation.source_def_id else {
                continue;
            };
            edges.push(SourceInstantiationEdge {
                source_module_id: source_def_id.module_id,
                def_id: instantiation.def_id,
                self_arg: instantiation.self_arg,
                args: instantiation.args.clone(),
                const_args: instantiation.const_args.clone(),
                span: instantiation.span,
            });
        }
    }
    edges
}

fn collect_recorded_generics_by_def(
    inputs: &[MonomorphizeModuleInput<'_>],
) -> HashMap<GlobalDefId, Vec<SymbolId>> {
    let mut generics = HashMap::<GlobalDefId, Vec<SymbolId>>::new();
    for input in inputs {
        for instantiation in input.instantiations {
            if !instantiation.generics.is_empty() {
                generics
                    .entry(instantiation.def_id)
                    .or_insert_with(|| instantiation.generics.clone());
            }
        }
    }
    generics
}

#[cfg(test)]
mod tests {
    use super::*;
    use nia_defs::{ModuleId, collect_module_defs};
    use nia_ids::{ConstExprId, ModuleIdAllocator};
    use nia_parser::parse_module;
    use nia_sema_ir::GenericInstantiation;
    use nia_span::Span;
    use nia_symbol::stable_hash;
    use nia_ty::{ArrayLenTy, ConstGenericValue, IntConst, PrimitiveTy};
    use std::sync::Arc;

    trait TestTypeStoreAppend {
        fn test_intern(&self, kind: TyKind) -> InternedTyId;
        fn test_primitive(&self, primitive: PrimitiveTy) -> InternedTyId;
    }

    impl TestTypeStoreAppend for nia_ty::TypeStoreAppend {
        fn test_intern(&self, kind: TyKind) -> InternedTyId {
            self.intern(kind)
                .expect("intern monomorphization test type")
        }

        fn test_primitive(&self, primitive: PrimitiveTy) -> InternedTyId {
            self.primitive(primitive)
                .expect("intern primitive monomorphization test type")
        }
    }

    include!("tests/monomorphize/test_support.rs");

    #[path = "monomorphize/instance_expansion.rs"]
    mod instance_expansion;

    #[path = "monomorphize/recursive_instances.rs"]
    mod recursive_instances;

    #[path = "monomorphize/array_length_symbols.rs"]
    mod array_length_symbols;

    #[path = "monomorphize/collector_caches.rs"]
    mod collector_caches;

    #[test]
    fn projection_guard_matches_rebuilt_const_arguments_semantically() {
        let module_ids = ModuleIdAllocator::new().expect("create module ID allocator");
        let left_module = module_ids.allocate().expect("allocate module ID");
        let right_module = module_ids.allocate().expect("allocate module ID");
        let type_store = TypeStore::new().expect("create type store");
        let left = type_store.append_for_module(left_module);
        let right = type_store.append_for_module(right_module);
        let left_ty = left.test_primitive(PrimitiveTy::U32);
        let right_ty = right.test_primitive(PrimitiveTy::U32);
        let trait_id = nia_ty::TraitId::Source(GlobalDefId {
            module_id: left_module,
            def_id: DefId(1),
        });
        let left_key = ProjectionInstantiationKey {
            self_ty: left_ty,
            trait_id,
            trait_args: vec![left_ty],
            trait_const_args: vec![ConstGenericArg {
                ty: left_ty,
                value: ConstGenericValue::Int(nia_ty::IntConst::signed(5)),
            }],
            name: sym("Output"),
        };
        let right_key = ProjectionInstantiationKey {
            self_ty: right_ty,
            trait_id,
            trait_args: vec![right_ty],
            trait_const_args: vec![ConstGenericArg {
                ty: right_ty,
                value: ConstGenericValue::Int(nia_ty::IntConst::unsigned(5)),
            }],
            name: left_key.name,
        };
        assert!(projection_keys_match_semantic(
            &type_store,
            &HashMap::new(),
            &left_key,
            &right_key
        ));
    }

    #[test]
    fn projection_guard_matches_structural_array_layout_operands() {
        let module_ids = ModuleIdAllocator::new().expect("create module ID allocator");
        let module_id = module_ids.allocate().expect("allocate module ID");
        let type_store = TypeStore::new().expect("create type store");
        let append = type_store.append_for_module(module_id);
        let u8_ty = append.test_primitive(PrimitiveTy::U8);
        let i32_ty = append.test_primitive(PrimitiveTy::I32);
        let usize_ty = append.test_primitive(PrimitiveTy::Usize);
        let nominal_def = GlobalDefId {
            module_id,
            def_id: DefId(2),
        };
        let nominal = |value| {
            append.test_intern(TyKind::Nominal {
                def_id: nominal_def,
                args: vec![i32_ty],
                const_args: vec![ConstGenericArg {
                    ty: usize_ty,
                    value,
                }],
            })
        };
        let array = |operand| {
            append.test_intern(TyKind::Array {
                len: ArrayLenTy::Builtin {
                    builtin: nia_ty::LayoutBuiltin::Size,
                    ty: operand,
                },
                elem: u8_ty,
            })
        };
        let left_key = ProjectionInstantiationKey {
            self_ty: array(nominal(ConstGenericValue::Int(IntConst::signed_bits(7)))),
            trait_id: nia_ty::TraitId::Source(nominal_def),
            trait_args: vec![i32_ty],
            trait_const_args: vec![],
            name: sym("Output"),
        };
        let right_key = ProjectionInstantiationKey {
            self_ty: array(nominal(ConstGenericValue::Int(IntConst::unsigned(7)))),
            trait_id: left_key.trait_id,
            trait_args: vec![i32_ty],
            trait_const_args: vec![],
            name: left_key.name,
        };
        assert!(projection_keys_match_semantic(
            &type_store,
            &HashMap::new(),
            &left_key,
            &right_key
        ));
    }

    #[test]
    fn projection_guard_matches_evaluated_const_expression_array_lengths() {
        let module_ids = ModuleIdAllocator::new().expect("create module ID allocator");
        let left_module = module_ids.allocate().expect("allocate module ID");
        let right_module = module_ids.allocate().expect("allocate module ID");
        let type_store = TypeStore::new().expect("create type store");
        let left = type_store.append_for_module(left_module);
        let right = type_store.append_for_module(right_module);
        let left_u8 = left.test_primitive(PrimitiveTy::U8);
        let right_u8 = right.test_primitive(PrimitiveTy::U8);
        let left_expr = GlobalConstExprId {
            module_id: left_module,
            const_expr_id: nia_ids::ConstExprId::synthetic(1),
        };
        let right_expr = GlobalConstExprId {
            module_id: right_module,
            const_expr_id: nia_ids::ConstExprId::synthetic(2),
        };
        let left_array = left.test_intern(TyKind::Array {
            len: ArrayLenTy::ConstExpr(left_expr.clone()),
            elem: left_u8,
        });
        let right_array = right.test_intern(TyKind::Array {
            len: ArrayLenTy::ConstExpr(right_expr.clone()),
            elem: right_u8,
        });
        let trait_id = nia_ty::TraitId::Source(GlobalDefId {
            module_id: left_module,
            def_id: DefId(3),
        });
        let left_key = ProjectionInstantiationKey {
            self_ty: left_array,
            trait_id,
            trait_args: Vec::new(),
            trait_const_args: Vec::new(),
            name: sym("Output"),
        };
        let right_key = ProjectionInstantiationKey {
            self_ty: right_array,
            trait_id,
            trait_args: Vec::new(),
            trait_const_args: Vec::new(),
            name: left_key.name,
        };
        let mut left_check = ConstCheck::default();
        Arc::make_mut(&mut left_check.array_lengths).insert(left_expr.clone(), 4);
        let mut right_check = ConstCheck::default();
        Arc::make_mut(&mut right_check.array_lengths).insert(right_expr.clone(), 4);
        let const_by_module =
            HashMap::from([(left_module, &left_check), (right_module, &right_check)]);

        assert!(projection_keys_match_semantic(
            &type_store,
            &const_by_module,
            &left_key,
            &right_key,
        ));

        let left_const = ConstGenericArg {
            ty: left_u8,
            value: ConstGenericValue::ConstExpr(left_expr.clone()),
        };
        let right_const = ConstGenericArg {
            ty: right_u8,
            value: ConstGenericValue::ConstExpr(right_expr.clone()),
        };
        let mut left_key_with_const = left_key.clone();
        left_key_with_const.trait_const_args = vec![left_const];
        let mut right_key_with_const = right_key.clone();
        right_key_with_const.trait_const_args = vec![right_const];
        assert!(projection_keys_match_semantic(
            &type_store,
            &const_by_module,
            &left_key_with_const,
            &right_key_with_const,
        ));
        let unresolved_expr = GlobalConstExprId {
            module_id: right_module,
            const_expr_id: nia_ids::ConstExprId::synthetic(3),
        };
        right_key_with_const.trait_const_args[0].value =
            ConstGenericValue::ConstExpr(unresolved_expr);
        assert!(!projection_keys_match_semantic(
            &type_store,
            &const_by_module,
            &left_key_with_const,
            &right_key_with_const,
        ));
    }
}
