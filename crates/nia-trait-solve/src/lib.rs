// SPDX-License-Identifier: GPL-3.0-or-later
//! Trait selection, associated-item projection, and intrinsic trait semantics.
//!
//! User implementations are matched structurally and filtered by specificity;
//! compiler-provided implementations are considered only after assumptions and
//! visible user implementations. Projection and type equivalence share the same
//! normalization rules so selection cannot observe a different type identity.
//!
//! Resolution uses the following priority:
//!
//! | Candidate source | Meaning |
//! | --- | --- |
//! | Assumption | A bound supplied by the current generic environment |
//! | User impl | A visible impl whose target, arguments, and where-clauses match |
//! | Intrinsic | Compiler semantics for builtin traits such as `Sized` or `Add` |
//!
//! Matching a user impl produces both type and const substitutions. Those maps
//! are applied together to where-clauses and associated types; separating them
//! would leave types such as `[T; N]` partially instantiated. If several impls
//! match, selection keeps the maximal elements of the structural specificity
//! partial order. Multiple incomparable maxima are ambiguous.
//!
//! Where-clause proof is recursive but inductive: an impl cycle without an
//! assumption or finite base impl proves nothing. The solver tracks active
//! normalized goals to implement this least-fixed-point interpretation. Type
//! projection has a separate cycle guard because recursive associated types
//! likewise have no finite normal form.
//!
//! Solver inputs are canonical type handles and explicit signature facts
//! supplied by the caller; the solver never borrows a module interner.
//! Synthesized goal and projection types are published through the
//! module-scoped store capability.
#![warn(missing_docs)]

mod equivalence;
mod layout;
mod overlap;
mod resolution;
mod selection;
mod substitution;

pub use overlap::IntrinsicOverlap;

use std::collections::{HashMap, HashSet};

use nia_ids::{
    BuiltinAssociatedType, BuiltinTrait, DefId, GlobalConstExprId, GlobalDefId, InternedTyId,
    ModuleId, TraitId, TraitImplId,
};
use nia_item_signatures::{EnumSignature, ProgramTraitImplIndex, ProgramTraitImplSignature};
use nia_layout::{Layouts, LocalLayouts};
use nia_symbol::{SymbolId, SymbolMap, known};
use nia_ty::{
    ArrayLenTy, ConstGenericArg, ConstGenericValue, PrimitiveTy, RangeTyKind, TyKind,
    TypeEquivalence, TypeStore, TypeStoreAppend,
};
use nia_type_normalize::TypeNormalization;

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
/// A fully applied trait proposition, before or after normalization.
pub struct TraitGoal {
    /// Type on the left-hand side of the trait relation.
    pub self_ty: InternedTyId,
    /// Source or builtin trait being requested.
    pub trait_id: TraitId,
    /// Type arguments supplied to the trait.
    pub trait_args: Vec<InternedTyId>,
    /// Const arguments supplied to the trait.
    pub trait_const_args: Vec<ConstGenericArg>,
}

/// A callable bound `F: Fun(A) R` that the current generic environment
/// assumes: `F` may be called as `callable`, a callable pointee, states.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct CallableAssumption {
    /// The bounded type, usually a generic parameter.
    pub self_ty: InternedTyId,
    /// The callable shape it satisfies.
    pub callable: InternedTyId,
}

impl CallableAssumption {
    /// The callable bounds among `predicates`. `normalize` canonicalizes a
    /// bound type and `kind` reads it, so a bound written through an alias
    /// is found like one written directly.
    pub fn from_where_predicates(
        predicates: &[nia_item_signatures::WherePredicateSignature],
        mut normalize: impl FnMut(InternedTyId) -> InternedTyId,
        kind: impl Fn(InternedTyId) -> Option<TyKind>,
    ) -> Vec<Self> {
        let mut assumptions = Vec::new();
        for predicate in predicates {
            for bound in &predicate.bounds {
                let callable = normalize(bound.trait_ty);
                if matches!(kind(callable), Some(TyKind::CallablePointee { .. })) {
                    assumptions.push(Self {
                        self_ty: normalize(predicate.ty),
                        callable,
                    });
                }
            }
        }
        assumptions
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
/// Equality for an associated-type projection supplied by a generic context.
pub struct AssociatedTypeProjectionEq {
    /// Trait proposition owning the projected item.
    pub goal: TraitGoal,
    /// Associated type name.
    pub name: SymbolId,
    /// Type known to equal the projection.
    pub ty: InternedTyId,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
/// One associated-type equality required of a selected trait implementation.
pub struct AssociatedTypeRequirement {
    /// Required associated member.
    pub name: SymbolId,
    /// Type the selected member must equal.
    pub ty: InternedTyId,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct AssociatedTypeProjectionKey {
    goal: TraitGoal,
    name: SymbolId,
}

#[derive(Debug, Clone, PartialEq, Eq)]
/// Complete result of resolving a trait goal.
pub enum TraitResolution {
    /// The compiler supplies the implementation.
    Intrinsic(IntrinsicImpl),
    /// A visible source impl was selected.
    User(UserImpl),
    /// The current generic environment states the goal directly.
    Assumed(TraitGoal),
    /// No finite proof exists.
    Unsatisfied,
    /// Multiple incomparable user impls remain.
    Ambiguous,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
/// Why a trait obligation could not be discharged by the current solver scope.
///
/// This is deliberately semantic data rather than a diagnostic string. The
/// body checker, const checker, and tooling can choose their own wording while
/// preserving the solver's distinction between a missing implementation,
/// hidden implementation, and ambiguity.
pub enum TraitObligationFailure {
    /// No applicable implementation header or intrinsic rule exists.
    NoImplementation,
    /// An implementation exists, but the current module cannot see it.
    NotVisible,
    /// More than one equally specific implementation is applicable.
    Ambiguous,
    /// A matching implementation exists, but one of its prerequisite
    /// obligations is not proven in the current generic environment.
    AdditionalConstraint,
    /// The selected implementation lacks a required associated type.
    AssociatedTypeMissing {
        /// Associated member that could not be resolved.
        name: SymbolId,
    },
    /// The selected implementation provides an incompatible associated type.
    AssociatedTypeMismatch {
        /// Associated member whose equality failed.
        name: SymbolId,
        /// Type required by the obligation.
        expected: InternedTyId,
        /// Type provided by the selected implementation.
        actual: InternedTyId,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
/// Structured result of checking one trait obligation.
pub enum TraitObligationResolution {
    /// The obligation was proved, with the ordinary selected resolution.
    Satisfied(TraitResolution),
    /// The obligation was rejected with a stable semantic reason.
    Failed(TraitObligationFailure),
    /// Resolution could not produce a semantic answer. A prerequisite query or
    /// internal compiler diagnostic owns this failure; it is not evidence
    /// that an implementation is missing.
    Unavailable,
}

impl TraitObligationResolution {
    /// Returns the ordinary resolution when the obligation is proven.
    pub fn satisfied_resolution(&self) -> Option<&TraitResolution> {
        match self {
            Self::Satisfied(resolution) => Some(resolution),
            Self::Failed(_) | Self::Unavailable => None,
        }
    }

    /// Returns the proof-selection result without diagnostic evidence.
    pub fn into_resolution(self) -> TraitResolution {
        match self {
            Self::Satisfied(resolution) => resolution,
            Self::Failed(TraitObligationFailure::Ambiguous) => TraitResolution::Ambiguous,
            Self::Failed(_) | Self::Unavailable => TraitResolution::Unsatisfied,
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
/// Counters collected by one trait-solver session.
pub struct TraitSolverStats {
    /// Number of normalized goals passed through resolution.
    pub goals: u64,
    /// Number of indexed implementation positions considered.
    pub candidate_indexes: u64,
    /// Number of implementation headers structurally matched.
    pub match_attempts: u64,
    /// Number of implementation headers that satisfied all constraints.
    pub matched_impls: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
/// Result of considering source impls without assumptions or intrinsics.
pub enum TraitSelection {
    /// Exactly one maximal source impl remains.
    User(UserImpl),
    /// No source impl matches and proves its where-clauses.
    Unsatisfied,
    /// Multiple incomparable maximal source impls remain.
    Ambiguous,
}

#[derive(Debug, Clone, PartialEq, Eq)]
/// Evidence that a normalized goal is implemented by compiler semantics.
pub struct IntrinsicImpl {
    /// Goal accepted by the intrinsic rules.
    pub goal: TraitGoal,
}

#[derive(Debug, Clone, PartialEq, Eq)]
/// A selected source impl and the instantiation inferred while matching it.
pub struct UserImpl {
    /// Normalized goal satisfied by this impl.
    pub goal: TraitGoal,
    /// Position in the `ProgramTraitImplSignature` slice supplied to the solver.
    pub impl_index: usize,
    /// Impl type parameters inferred from the goal.
    pub substitutions: SymbolMap<InternedTyId>,
    /// Impl const parameters inferred from the goal.
    pub const_substitutions: SymbolMap<ConstGenericArg>,
}

#[derive(Debug, Clone)]
/// Resolved source for an associated const projection.
pub enum AssociatedConstResolution {
    /// A source declaration that must be evaluated with the returned instance maps.
    User(Box<UserAssociatedConst>),
    /// A value supplied directly by compiler intrinsic semantics.
    Const(ConstGenericArg),
}

#[derive(Debug, Clone)]
/// Source associated const plus the impl instance needed to evaluate it.
pub struct UserAssociatedConst {
    /// Global definition of the associated const declaration.
    pub def_id: GlobalDefId,
    /// Inferred impl type arguments.
    pub substitutions: SymbolMap<InternedTyId>,
    /// Inferred impl const arguments.
    pub const_substitutions: SymbolMap<ConstGenericArg>,
    /// Module whose type context owns the impl declaration.
    pub impl_module_id: ModuleId,
}

/// Stateful resolver created from a [`TraitSolverContext`].
///
/// A solver owns per-session cycle state and appends synthesized types to the
/// local module's canonical type store. Create a fresh solver for each logical
/// set of assumptions.
pub struct TraitSolver<'a> {
    interner: TraitSolverTypeCx<'a>,
    active_goals: Vec<TraitGoal>,
    /// Concrete source-trait prerequisites encountered while checking impl
    /// where-clauses. The outer query is intentionally never recorded here.
    unresolved_dependencies: Vec<TraitGoal>,
    normalization: &'a TypeNormalization,
    trait_impls: &'a [ProgramTraitImplSignature],
    trait_impl_index: Option<&'a ProgramTraitImplIndex>,
    assumptions: &'a [TraitGoal],
    associated_type_assumptions: &'a [AssociatedTypeProjectionEq],
    callable_assumptions: &'a [CallableAssumption],
    layouts: Option<&'a dyn LocalLayouts>,
    program_layouts: Option<&'a dyn Fn(ModuleId) -> Option<std::sync::Arc<Layouts>>>,
    type_layout: Option<&'a dyn Fn(InternedTyId) -> bool>,
    const_expr_value:
        Option<&'a dyn Fn(GlobalConstExprId, InternedTyId) -> Option<ConstGenericValue>>,
    local_module_id: ModuleId,
    local_enums: &'a HashMap<DefId, EnumSignature>,
    program_fieldless_enum: Option<&'a dyn Fn(GlobalDefId) -> bool>,
    impl_is_visible: &'a dyn Fn(ModuleId, TraitImplId) -> bool,
    stats: TraitSolverStats,
}

impl<'a> TraitSolver<'a> {
    /// This solver, also assuming the callable bounds of the generic
    /// environment, so that an implementation whose where clause requires
    /// `F: Fun(A) R` applies to the environment's own `F`.
    pub fn with_callable_assumptions(mut self, assumptions: &'a [CallableAssumption]) -> Self {
        self.callable_assumptions = assumptions;
        self
    }
}

impl TraitSolver<'_> {
    /// Returns the provider facts needed to complete candidate selection.
    pub fn unresolved_dependencies(&self) -> &[TraitGoal] {
        &self.unresolved_dependencies
    }

    /// Returns the current session counters without changing solver state.
    pub fn stats(&self) -> TraitSolverStats {
        self.stats
    }
}

/// Immutable program facts from which solver sessions are created.
pub struct TraitSolverContext<'a> {
    /// Canonical program type store.
    pub type_store: &'a TypeStore,
    /// Alias and projection-independent type normalization product.
    pub normalization: &'a TypeNormalization,
    /// Source impls visible to the compilation pipeline.
    pub trait_impls: &'a [ProgramTraitImplSignature],
    /// Optional trait-to-impl acceleration index for `trait_impls`.
    pub trait_impl_index: Option<&'a ProgramTraitImplIndex>,
    /// Concrete layouts used by `Sized` and layout-backed const matching.
    pub layouts: Option<&'a dyn LocalLayouts>,
    /// Loads layout facts from a nominal type's defining module on demand.
    /// A missing local root is not evidence that a foreign type is unsized.
    pub program_layouts: Option<&'a dyn Fn(ModuleId) -> Option<std::sync::Arc<Layouts>>>,
    /// Lays out a concrete type that no layout product holds. Products root
    /// the types their module names; checking creates more, such as `W[u8]`
    /// from `where W[T]: Sized` at a call with `T = u8`, or an array whose
    /// length is still a const expression. Layout is the one definition of
    /// `Sized` for these: the products above cache it for their roots, and
    /// this computes it for the rest.
    pub type_layout: Option<&'a dyn Fn(InternedTyId) -> bool>,
    /// Module that owns synthesized type identities for this session.
    pub local_module_id: ModuleId,
    /// Enum signatures owned by `local_module_id`.
    pub local_enums: &'a HashMap<DefId, EnumSignature>,
    /// Cross-module enum classifier.
    pub program_fieldless_enum: Option<&'a dyn Fn(GlobalDefId) -> bool>,
    /// Evaluates const-expression identities when const arguments are compared.
    pub const_expr_value:
        Option<&'a dyn Fn(GlobalConstExprId, InternedTyId) -> Option<ConstGenericValue>>,
    /// Restricts source impls according to module visibility.
    pub impl_is_visible: Option<&'a dyn Fn(ModuleId, TraitImplId) -> bool>,
}

struct TraitSolverTypeCx<'a> {
    store: &'a TypeStore,
    append: TypeStoreAppend,
    internal_error: parking_lot::Mutex<Option<nia_ice::Ice>>,
}

impl TraitSolverTypeCx<'_> {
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

    fn primitive(&self, primitive: PrimitiveTy) -> InternedTyId {
        self.intern(TyKind::Primitive(primitive))
    }
}

fn builtin_associated_type_from_symbol(name: SymbolId) -> Option<BuiltinAssociatedType> {
    match name {
        known::OUTPUT => Some(BuiltinAssociatedType::Output),
        known::TARGET => Some(BuiltinAssociatedType::Target),
        known::ITEM => Some(BuiltinAssociatedType::Item),
        known::ITER => Some(BuiltinAssociatedType::Iter),
        known::LANE => Some(BuiltinAssociatedType::Lane),
        known::BITS => Some(BuiltinAssociatedType::Bits),
        _ => None,
    }
}

fn builtin_associated_const_from_symbol(name: SymbolId) -> Option<nia_ids::BuiltinAssociatedConst> {
    match name {
        known::LANES => Some(nia_ids::BuiltinAssociatedConst::Lanes),
        _ => None,
    }
}

fn trait_impl_visible_by_default(_: ModuleId, _: TraitImplId) -> bool {
    true
}

impl<'a> TraitSolverContext<'a> {
    /// Creates a solver with trait goals assumed by the current generic scope.
    pub fn solver<'b>(&'b self, assumptions: &'b [TraitGoal]) -> TraitSolver<'b> {
        TraitSolver {
            interner: TraitSolverTypeCx {
                store: self.type_store,
                append: self.type_store.append_for_module(self.local_module_id),
                internal_error: parking_lot::Mutex::new(None),
            },
            active_goals: Vec::new(),
            unresolved_dependencies: Vec::new(),
            normalization: self.normalization,
            trait_impls: self.trait_impls,
            trait_impl_index: self.trait_impl_index,
            assumptions,
            associated_type_assumptions: &[],
            callable_assumptions: &[],
            layouts: self.layouts,
            program_layouts: self.program_layouts,
            type_layout: self.type_layout,
            const_expr_value: self.const_expr_value,
            local_module_id: self.local_module_id,
            local_enums: self.local_enums,
            program_fieldless_enum: self.program_fieldless_enum,
            impl_is_visible: self
                .impl_is_visible
                .unwrap_or(&trait_impl_visible_by_default),
            stats: TraitSolverStats::default(),
        }
    }

    /// Creates a solver with trait and associated-projection assumptions.
    pub fn solver_with_associated_type_assumptions<'b>(
        &'b self,
        assumptions: &'b [TraitGoal],
        associated_type_assumptions: &'b [AssociatedTypeProjectionEq],
    ) -> TraitSolver<'b> {
        TraitSolver {
            interner: TraitSolverTypeCx {
                store: self.type_store,
                append: self.type_store.append_for_module(self.local_module_id),
                internal_error: parking_lot::Mutex::new(None),
            },
            active_goals: Vec::new(),
            unresolved_dependencies: Vec::new(),
            normalization: self.normalization,
            trait_impls: self.trait_impls,
            trait_impl_index: self.trait_impl_index,
            assumptions,
            associated_type_assumptions,
            callable_assumptions: &[],
            layouts: self.layouts,
            program_layouts: self.program_layouts,
            type_layout: self.type_layout,
            const_expr_value: self.const_expr_value,
            local_module_id: self.local_module_id,
            local_enums: self.local_enums,
            program_fieldless_enum: self.program_fieldless_enum,
            impl_is_visible: self
                .impl_is_visible
                .unwrap_or(&trait_impl_visible_by_default),
            stats: TraitSolverStats::default(),
        }
    }
}

/// Reports whether two implementation headers describe the same pattern,
/// including renamed parameters. Strict specializations and incomparable
/// headers are left to normal trait selection.
pub fn trait_impl_headers_are_equivalent(
    type_store: &TypeStore,
    normalization: &TypeNormalization,
    local_module_id: ModuleId,
    local_enums: &HashMap<DefId, EnumSignature>,
    left: &ProgramTraitImplSignature,
    right: &ProgramTraitImplSignature,
) -> bool {
    if left.trait_id != right.trait_id
        || left.trait_args.len() != right.trait_args.len()
        || left.trait_const_args.len() != right.trait_const_args.len()
    {
        return false;
    }
    let context = TraitSolverContext {
        type_store,
        normalization,
        trait_impls: &[],
        trait_impl_index: None,
        layouts: None,
        program_layouts: None,
        type_layout: None,
        local_module_id,
        local_enums,
        program_fieldless_enum: None,
        const_expr_value: None,
        impl_is_visible: None,
    };
    let mut solver = context.solver(&[]);
    let left_subsumes_right = solver.impl_header_subsumes_signatures(left, right);
    let right_subsumes_left = solver.impl_header_subsumes_signatures(right, left);
    left_subsumes_right && right_subsumes_left
}

#[cfg(test)]
#[path = "tests.rs"]
mod tests;
