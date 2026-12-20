// SPDX-License-Identifier: GPL-3.0-or-later
//! Computes concrete storage layouts for Nia types and nominal aggregates.
//!
//! This crate is the representation boundary between semantic types and
//! consumers such as const evaluation, backend lowering, and ABI validation.
//! Layout computation is demand-driven and memoized by the complete nominal
//! identity: definition, type arguments, and const arguments. Open generic and
//! inferred-length roots are deliberately skipped until a consumer provides a
//! concrete instantiation.
//!
//! Native Nia structs may reorder fields by alignment and size. `extern`
//! structs preserve declaration order, unions overlap every field at offset
//! zero, and payload enums use a tag followed by an aligned union payload.
//! Arithmetic helpers return `None` on overflow so malformed or target-sized
//! inputs become diagnostics rather than wrapped layouts.
//!
//! Every compiler layout provider derives its target data layout from the
//! artifact's compiler target query, so all layouts share one pointer size and
//! alignment. Callable pointees are unsized and have no layout; a callable
//! view is sized, two target pointer words wide, with target pointer
//! alignment.
//!
//! Closure state layout uses the capture fields. Before a root layout is
//! published, open-generic detection also checks the closure owner's receiver,
//! type arguments, and const arguments, even when those arguments occur in
//! neither the captures nor the call signature; the root becomes eligible only
//! once that context is concrete.

use std::{
    cell::LazyCell,
    collections::{HashMap, HashSet},
    sync::Arc,
};

use nia_defs::{DefCollection, DefId};
use nia_diagnostic::{Diagnostic, codes};
use nia_ids::{GlobalConstExprId, GlobalDefId, InternedTyId, ModuleId};
use nia_item_signatures::{
    EnumSignature, EnumVariantPayloadSignature, ItemSignatures, ProgramEnumSignature,
    ProgramStructSignature, ProgramTypeAliasSignature, ProgramUnionSignature, StructSignature,
    TypeAliasSignature, UnionSignature, generic_argument_substitutions,
};
use nia_span::Span;
use nia_symbol::{SymbolId, SymbolMap, SymbolText, symbol_text_from_optional_resolver};
use nia_ty::{
    ArrayLenTy, BuiltinTrait, ConstGenericArg, LayoutBuiltin, PrimitiveTy, RangeTyKind, TyKind,
};

mod abi;
mod aggregate;

pub use abi::{
    SequentialLayout, array_layout, fat_pointer_layout, primitive_layout, range_layout,
    sequential_layout, tagged_union_layout, union_layout_from_fields, vector_layout,
};
use abi::{align_to, tagged_union_layout_with_tag};
use aggregate::{
    PendingEnumFieldLayout, PendingFieldLayout, place_enum_fields, place_struct_fields,
};

/// Pointer representation parameters used by target-dependent layouts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TargetDataLayout {
    /// Pointer storage width in bytes.
    pub pointer_size: u64,
    /// Required pointer alignment in bytes.
    pub pointer_align: u64,
    /// Alignment of the 8-byte scalars `i64`, `u64` and `f64`. The i386
    /// System V data model aligns them to 4, every other maintained target to
    /// 8, so Nia and C aggregates share one placement rule on every target.
    pub wide_scalar_align: u64,
}

impl TargetDataLayout {
    /// The conventional 64-bit pointer layout used by LP64 targets.
    pub const LP64: Self = Self {
        pointer_size: 8,
        pointer_align: 8,
        wide_scalar_align: 8,
    };

    /// The data layout of a maintained target.
    pub fn for_target(target: nia_target::TargetConfig) -> Self {
        let pointer_size = u64::from(target.pointer_width() / 8);
        Self {
            pointer_size,
            pointer_align: pointer_size,
            wide_scalar_align: if target.arch() == nia_target::Arch::X86 {
                4
            } else {
                8
            },
        }
    }
}

/// Size and ABI alignment of one concrete type, measured in bytes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TypeLayout {
    /// Storage occupied by the type, including tail padding.
    pub size: u64,
    /// Required starting alignment. Valid computed layouts always use a
    /// positive value.
    pub align: u64,
}

impl TypeLayout {
    /// Selects the numeric value exposed by a layout builtin.
    pub fn builtin_value(&self, builtin: LayoutBuiltin) -> u64 {
        match builtin {
            LayoutBuiltin::Size => self.size,
            LayoutBuiltin::Align => self.align,
        }
    }
}

/// Concrete aggregate layout and the physical placement of its fields.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StructLayout {
    /// Overall size and alignment.
    pub layout: TypeLayout,
    /// Fields in physical order. For native structs this may differ from source
    /// order; use each field's `def_id` rather than its vector position.
    pub fields: Vec<FieldLayout>,
}

/// Cache key for a local struct or union instantiation.
///
/// Const arguments are representation evidence just like type arguments and
/// must never be omitted when querying this key.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct StructLayoutKey {
    /// Local nominal definition identity.
    pub def_id: DefId,
    /// Concrete type arguments of the instance.
    pub args: Vec<InternedTyId>,
    /// Concrete const arguments of the instance.
    pub const_args: Vec<ConstGenericArg>,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct GlobalStructLayoutKey {
    pub def_id: GlobalDefId,
    pub args: Vec<InternedTyId>,
    pub const_args: Vec<ConstGenericArg>,
}

/// Physical placement of one nominal aggregate field.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FieldLayout {
    /// Source field definition identity.
    pub def_id: DefId,
    /// Byte offset from the aggregate start.
    pub offset: u64,
    /// Concrete field representation.
    pub layout: TypeLayout,
}

/// Concrete representation of a payload or fieldless enum.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EnumLayout {
    /// Overall enum storage representation.
    pub layout: TypeLayout,
    /// Tag storage representation.
    pub tag: TypeLayout,
    /// Offset of the payload after the tag, when variants carry payloads.
    pub payload_offset: Option<u64>,
    /// Per-variant payload and field placements.
    pub variants: Vec<EnumVariantLayout>,
}

/// Layout of one enum variant's payload.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EnumVariantLayout {
    /// Source variant definition identity.
    pub def_id: DefId,
    /// Aggregate payload representation for this variant.
    pub payload: TypeLayout,
    /// Physical payload field placements.
    pub fields: Vec<EnumFieldLayout>,
}

/// Physical placement of one tuple or named enum payload field.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EnumFieldLayout {
    /// Named field identity, or `None` for tuple payload positions.
    pub def_id: Option<DefId>,
    /// Byte offset within the variant payload.
    pub offset: u64,
    /// Concrete field representation.
    pub layout: TypeLayout,
}

/// Access to a module's layout product during semantic checking.
pub trait LocalLayouts {
    /// The module's layout product, if available.
    fn get(&self) -> Option<&Layouts>;
}

impl LocalLayouts for Layouts {
    fn get(&self) -> Option<&Layouts> {
        Some(self)
    }
}

impl<F: FnOnce() -> Option<Arc<Layouts>>> LocalLayouts for LazyCell<Option<Arc<Layouts>>, F> {
    fn get(&self) -> Option<&Layouts> {
        LazyCell::force(self).as_deref()
    }
}

/// Module-local layout product consumed by semantic and backend queries.
///
/// The nominal maps use local `DefId`s. Callers resolving a foreign
/// `GlobalDefId` must first obtain the `Layouts` product for its owner module.
#[derive(Debug, Clone, PartialEq)]
pub struct Layouts {
    /// Module that owns every local definition key in this product.
    pub module_id: ModuleId,
    /// Target pointer width and alignment used for all computed layouts.
    pub target: TargetDataLayout,
    /// Layouts of normalized type identities.
    pub types: HashMap<InternedTyId, TypeLayout>,
    /// Local struct layouts keyed by definition.
    pub structs: HashMap<DefId, StructLayout>,
    /// Local union layouts keyed by definition.
    pub unions: HashMap<DefId, StructLayout>,
    /// Local enum layouts keyed by definition.
    pub enums: HashMap<DefId, EnumLayout>,
    /// Concrete generic enum instances.
    pub enum_instances: HashMap<StructLayoutKey, EnumLayout>,
    /// Concrete generic enum layouts owned by foreign modules.
    pub external_enum_instances: HashMap<GlobalStructLayoutKey, EnumLayout>,
    /// Concrete generic struct instances.
    pub struct_instances: HashMap<StructLayoutKey, StructLayout>,
    /// Concrete generic union instances.
    pub union_instances: HashMap<StructLayoutKey, StructLayout>,
    /// Diagnostics emitted during layout computation.
    pub diagnostics: Vec<Diagnostic>,
}

/// What const analysis found for an array length written as a const
/// expression.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ArrayLengthValue {
    /// The evaluated length.
    Known(u64),
    /// Evaluating it failed, and the failure was reported at its root; a
    /// type using it has no layout, and nothing more is reported.
    Failed,
}

/// Supplies evaluated values for array lengths backed by const expressions.
///
/// The global expression identity prevents equal local indices in different
/// modules from sharing a value accidentally.
pub trait ArrayLengthValues {
    /// What const analysis found for `id`, or `None` when it never
    /// evaluated it.
    fn array_len(&self, id: GlobalConstExprId) -> Option<ArrayLengthValue>;
}

/// Array-length provider used when no const evaluation product is available.
#[derive(Clone, Copy, Default)]
pub struct NoArrayLengthValues;

impl ArrayLengthValues for NoArrayLengthValues {
    fn array_len(&self, _id: GlobalConstExprId) -> Option<ArrayLengthValue> {
        None
    }
}

impl<F> ArrayLengthValues for F
where
    F: Fn(GlobalConstExprId) -> Option<ArrayLengthValue>,
{
    fn array_len(&self, id: GlobalConstExprId) -> Option<ArrayLengthValue> {
        self(id)
    }
}

impl Layouts {
    /// Looks up a nominal layout with no const-generic arguments.
    pub fn nominal_type_layout(
        &self,
        def_id: GlobalDefId,
        args: &[InternedTyId],
    ) -> Option<TypeLayout> {
        self.nominal_type_layout_with_const_args(def_id, args, &[])
    }

    /// Looks up a nominal layout by its complete concrete instantiation.
    ///
    /// This returns `None` for an open generic or for an instance that was not
    /// among this module product's roots.
    pub fn nominal_type_layout_with_const_args(
        &self,
        def_id: GlobalDefId,
        args: &[InternedTyId],
        const_args: &[ConstGenericArg],
    ) -> Option<TypeLayout> {
        if def_id.module_id != self.module_id {
            return None;
        }
        if args.is_empty() && const_args.is_empty() {
            self.structs
                .get(&def_id.def_id)
                .map(|layout| layout.layout.clone())
                .or_else(|| {
                    self.unions
                        .get(&def_id.def_id)
                        .map(|layout| layout.layout.clone())
                })
                .or_else(|| {
                    self.enums
                        .get(&def_id.def_id)
                        .map(|layout| layout.layout.clone())
                })
        } else {
            let key = StructLayoutKey {
                def_id: def_id.def_id,
                args: args.to_vec(),
                const_args: const_args.to_vec(),
            };
            self.struct_instances
                .get(&key)
                .map(|layout| layout.layout.clone())
                .or_else(|| {
                    self.union_instances
                        .get(&key)
                        .map(|layout| layout.layout.clone())
                })
                .or_else(|| {
                    self.enum_instances
                        .get(&key)
                        .map(|layout| layout.layout.clone())
                })
        }
    }

    /// Looks up a field offset for a nominal type with no const arguments.
    pub fn field_offset(
        &self,
        def_id: GlobalDefId,
        args: &[InternedTyId],
        field: GlobalDefId,
    ) -> Option<u64> {
        self.field_offset_with_const_args(def_id, args, &[], field)
    }

    /// Looks up a field offset using the complete nominal instantiation key.
    pub fn field_offset_with_const_args(
        &self,
        def_id: GlobalDefId,
        args: &[InternedTyId],
        const_args: &[ConstGenericArg],
        field: GlobalDefId,
    ) -> Option<u64> {
        if field.module_id != self.module_id {
            return None;
        }
        self.nominal_struct_layout_with_const_args(def_id, args, const_args)
            .and_then(|layout| {
                layout
                    .fields
                    .iter()
                    .find(|candidate| candidate.def_id == field.def_id)
                    .map(|field| field.offset)
            })
    }

    /// Returns detailed struct or union layout without const arguments.
    pub fn nominal_struct_layout(
        &self,
        def_id: GlobalDefId,
        args: &[InternedTyId],
    ) -> Option<&StructLayout> {
        self.nominal_struct_layout_with_const_args(def_id, args, &[])
    }

    /// Returns detailed struct or union layout for a concrete instantiation.
    pub fn nominal_struct_layout_with_const_args(
        &self,
        def_id: GlobalDefId,
        args: &[InternedTyId],
        const_args: &[ConstGenericArg],
    ) -> Option<&StructLayout> {
        if def_id.module_id != self.module_id {
            return None;
        }
        if args.is_empty() && const_args.is_empty() {
            self.structs
                .get(&def_id.def_id)
                .or_else(|| self.unions.get(&def_id.def_id))
        } else {
            let key = StructLayoutKey {
                def_id: def_id.def_id,
                args: args.to_vec(),
                const_args: const_args.to_vec(),
            };
            self.struct_instances
                .get(&key)
                .or_else(|| self.union_instances.get(&key))
        }
    }

    /// Returns the local enum layout for `def_id`.
    pub fn nominal_enum_layout(&self, def_id: GlobalDefId) -> Option<&EnumLayout> {
        if def_id.module_id != self.module_id {
            return None;
        }
        self.enums.get(&def_id.def_id)
    }
}

/// Computes all layouts reachable from a module's signature roots.
pub fn compute_layouts(
    type_store: &nia_ty::TypeStore,
    defs: &DefCollection,
    signatures: &ItemSignatures,
    target: TargetDataLayout,
) -> nia_ice::IceResult<Layouts> {
    let normalized = HashMap::new();
    let empty_lengths = NoArrayLengthValues;
    let root_types = signatures.type_roots();
    compute_layouts_with_program_context(LayoutComputationInput {
        type_store,
        defs,
        signatures,
        root_types: &root_types,
        normalized: &normalized,
        array_lengths: &empty_lengths,
        target,
        program: ProgramLayoutContext::default(),
    })
}

/// Cross-module facts and lazy queries used while laying out foreign types.
///
/// Eager maps and lazy callbacks are alternatives. Query-driven clients use
/// callbacks to avoid collecting a duplicate program snapshot, while tests and
/// batch clients can provide maps.
#[derive(Clone, Copy, Default)]
pub struct ProgramLayoutContext<'a> {
    /// Evaluates closed typed terms using the caller's semantic const engine.
    pub const_argument: Option<&'a ConstArgumentEvaluator<'a>>,
    /// Optional symbol text provider for diagnostics.
    pub symbols: Option<&'a dyn SymbolText>,
    /// Lazy lookup of layouts owned by another module.
    pub layouts: Option<&'a dyn Fn(ModuleId) -> Option<Arc<Layouts>>>,
    /// Lazy lookup of evaluated global const-expression lengths.
    pub array_lengths: Option<&'a dyn Fn(GlobalConstExprId) -> Option<ArrayLengthValue>>,
    /// Eager imported struct signatures.
    pub structs: Option<&'a HashMap<GlobalDefId, ProgramStructSignature>>,
    /// Eager imported union signatures.
    pub unions: Option<&'a HashMap<GlobalDefId, ProgramUnionSignature>>,
    /// Eager imported enum signatures.
    pub enums: Option<&'a HashMap<GlobalDefId, ProgramEnumSignature>>,
    /// Eager imported type aliases.
    pub type_aliases: Option<&'a HashMap<GlobalDefId, ProgramTypeAliasSignature>>,
    /// Lazy imported struct signature lookup.
    pub struct_: Option<&'a dyn Fn(GlobalDefId) -> Option<ProgramStructSignature>>,
    /// Lazy imported union signature lookup.
    pub union: Option<&'a dyn Fn(GlobalDefId) -> Option<ProgramUnionSignature>>,
    /// Lazy imported enum signature lookup.
    pub enum_: Option<&'a dyn Fn(GlobalDefId) -> Option<ProgramEnumSignature>>,
    /// Lazy imported type-alias lookup.
    pub type_alias: Option<&'a dyn Fn(GlobalDefId) -> Option<ProgramTypeAliasSignature>>,
    /// Resolves the const expressions written in a declaration's type, of
    /// any module, to their values or terms. A declaration type is resolved
    /// before its generic arguments are substituted: a source site alone has
    /// no binders, and substituting into it would lose them.
    pub resolve_const_sites: Option<&'a dyn Fn(InternedTyId) -> InternedTyId>,
}

/// Semantic evaluation service. User failures retain all originating diagnostics;
/// absence of executable semantic metadata is an internal error, not a value.
pub type ConstArgumentEvaluator<'a> =
    dyn Fn(&ConstGenericArg) -> nia_ice::IceResult<Result<ConstGenericArg, Vec<Diagnostic>>> + 'a;

/// Request for the detailed layout of one struct or union instantiation.
#[derive(Clone, Copy)]
pub struct InstanceLayoutRequest<'a> {
    /// Nominal definition being instantiated.
    pub def_id: GlobalDefId,
    /// Concrete type arguments.
    pub args: &'a [InternedTyId],
    /// Concrete const arguments.
    pub const_args: &'a [ConstGenericArg],
}

/// Complete input required for one module-local layout computation.
pub struct LayoutComputationInput<'a> {
    /// Canonical store containing input types.
    pub type_store: &'a nia_ty::TypeStore,
    /// Local definitions for the module.
    pub defs: &'a DefCollection,
    /// Local item signatures.
    pub signatures: &'a ItemSignatures,
    /// Explicit type roots to compute.
    pub root_types: &'a [InternedTyId],
    /// Previously normalized type identities.
    pub normalized: &'a HashMap<InternedTyId, InternedTyId>,
    /// Array-length evaluation provider.
    pub array_lengths: &'a dyn ArrayLengthValues,
    /// Target pointer and ABI parameters.
    pub target: TargetDataLayout,
    /// Cross-module signatures and lazy providers.
    pub program: ProgramLayoutContext<'a>,
}

impl LayoutComputationInput<'_> {
    fn reborrow(&self) -> LayoutComputationInput<'_> {
        LayoutComputationInput {
            type_store: self.type_store,
            defs: self.defs,
            signatures: self.signatures,
            root_types: self.root_types,
            normalized: self.normalized,
            array_lengths: self.array_lengths,
            target: self.target,
            program: self.program,
        }
    }
}

/// Explicit roots for a demand-driven partial layout product.
#[derive(Clone, Copy, Default)]
pub struct LayoutRoots<'a> {
    /// Type identities to lay out.
    pub types: &'a [InternedTyId],
    /// Local struct definitions to lay out.
    pub structs: &'a [DefId],
    /// Local union definitions to lay out.
    pub unions: &'a [DefId],
}

/// Computes layouts for every root carried by `input`.
pub fn compute_layouts_with_program_context(
    input: LayoutComputationInput<'_>,
) -> nia_ice::IceResult<Layouts> {
    LayoutComputer::new(input).compute()
}

/// Computes only the explicitly requested type and aggregate roots.
pub fn compute_layouts_for_roots_with_program_context(
    input: LayoutComputationInput<'_>,
    roots: LayoutRoots<'_>,
) -> nia_ice::IceResult<Layouts> {
    LayoutComputer::new(input).compute_roots(roots)
}

/// Computes detailed layout for one local or foreign struct instantiation.
pub fn compute_struct_instance_layout_with_program_context(
    input: &LayoutComputationInput<'_>,
    request: InstanceLayoutRequest<'_>,
) -> nia_ice::IceResult<Option<StructLayout>> {
    let local_module_id = input.defs.module_id;
    let mut computer = LayoutComputer::new(input.reborrow());
    computer.detailed_struct_layout(
        Span::default(),
        request.def_id,
        request.args,
        request.const_args,
    );
    if let Some(error) = computer.internal_error.take() {
        return Err(error);
    }
    if request.def_id.module_id != local_module_id {
        return Ok(computer
            .external_struct_instances
            .get(&GlobalStructLayoutKey {
                def_id: request.def_id,
                args: request.args.to_vec(),
                const_args: request.const_args.to_vec(),
            })
            .cloned());
    }
    Ok(computer
        .struct_instances
        .get(&StructLayoutKey {
            def_id: request.def_id.def_id,
            args: request.args.to_vec(),
            const_args: request.const_args.to_vec(),
        })
        .cloned())
}

/// Computes detailed layout for one local or foreign union instantiation.
pub fn compute_union_instance_layout_with_program_context(
    input: &LayoutComputationInput<'_>,
    request: InstanceLayoutRequest<'_>,
) -> nia_ice::IceResult<Option<StructLayout>> {
    let local_module_id = input.defs.module_id;
    let mut computer = LayoutComputer::new(input.reborrow());
    computer.detailed_union_layout(
        Span::default(),
        request.def_id,
        request.args,
        request.const_args,
    );
    if let Some(error) = computer.internal_error.take() {
        return Err(error);
    }
    if request.def_id.module_id != local_module_id {
        return Ok(computer
            .external_union_instances
            .get(&GlobalStructLayoutKey {
                def_id: request.def_id,
                args: request.args.to_vec(),
                const_args: request.const_args.to_vec(),
            })
            .cloned());
    }
    Ok(computer
        .union_instances
        .get(&StructLayoutKey {
            def_id: request.def_id.def_id,
            args: request.args.to_vec(),
            const_args: request.const_args.to_vec(),
        })
        .cloned())
}

struct LayoutTypeCx<'a> {
    store: &'a nia_ty::TypeStore,
    append: nia_ty::TypeStoreAppend,
}

impl LayoutTypeCx<'_> {
    fn get(&self, ty: InternedTyId) -> Option<&TyKind> {
        self.store.get(ty)
    }
}

struct LayoutComputer<'a> {
    module_id: nia_ids::ModuleId,
    type_context: LayoutTypeCx<'a>,
    signatures: &'a ItemSignatures,
    root_types: &'a [InternedTyId],
    normalized: &'a HashMap<InternedTyId, InternedTyId>,
    array_lengths: &'a dyn ArrayLengthValues,
    target: TargetDataLayout,
    types: HashMap<InternedTyId, TypeLayout>,
    structs: HashMap<DefId, StructLayout>,
    unions: HashMap<DefId, StructLayout>,
    enums: HashMap<DefId, EnumLayout>,
    struct_instances: HashMap<StructLayoutKey, StructLayout>,
    union_instances: HashMap<StructLayoutKey, StructLayout>,
    enum_instances: HashMap<StructLayoutKey, EnumLayout>,
    external_struct_instances: HashMap<GlobalStructLayoutKey, StructLayout>,
    external_union_instances: HashMap<GlobalStructLayoutKey, StructLayout>,
    external_enum_instances: HashMap<GlobalStructLayoutKey, EnumLayout>,
    diagnostics: Vec<Diagnostic>,
    internal_error: Option<nia_ice::Ice>,
    visiting: HashSet<InternedTyId>,
    open_generic_seen: HashSet<InternedTyId>,
    visiting_structs: HashSet<StructLayoutKey>,
    visiting_unions: HashSet<StructLayoutKey>,
    program: ProgramLayoutContext<'a>,
}

impl<'a> LayoutComputer<'a> {
    fn new(input: LayoutComputationInput<'a>) -> Self {
        Self {
            module_id: input.defs.module_id,
            type_context: LayoutTypeCx {
                store: input.type_store,
                append: input.type_store.append_for_module(input.defs.module_id),
            },
            signatures: input.signatures,
            root_types: input.root_types,
            normalized: input.normalized,
            array_lengths: input.array_lengths,
            target: input.target,
            types: HashMap::new(),
            structs: HashMap::new(),
            unions: HashMap::new(),
            enums: HashMap::new(),
            struct_instances: HashMap::new(),
            union_instances: HashMap::new(),
            enum_instances: HashMap::new(),
            external_enum_instances: HashMap::new(),
            external_struct_instances: HashMap::new(),
            external_union_instances: HashMap::new(),
            diagnostics: Vec::new(),
            internal_error: None,
            visiting: HashSet::new(),
            open_generic_seen: HashSet::new(),
            visiting_structs: HashSet::new(),
            visiting_unions: HashSet::new(),
            program: input.program,
        }
    }

    fn compute(mut self) -> nia_ice::IceResult<Layouts> {
        for ty_id in self.root_types.iter().copied() {
            if self.is_inferred_array_type(ty_id) || self.is_open_generic_type(ty_id) {
                continue;
            }
            self.layout_ty(ty_id, Span::default());
        }
        let struct_signatures: Vec<(DefId, StructSignature)> = self
            .signatures
            .structs
            .iter()
            .filter(|(_, signature)| signature.generics.is_empty())
            .map(|(def_id, signature)| (*def_id, signature.clone()))
            .collect();
        for (def_id, signature) in struct_signatures {
            self.struct_layout(signature.span, def_id, &signature, &[], &[]);
        }
        let union_signatures: Vec<(DefId, UnionSignature)> = self
            .signatures
            .unions
            .iter()
            .filter(|(_, signature)| signature.generics.is_empty())
            .map(|(def_id, signature)| (*def_id, signature.clone()))
            .collect();
        for (def_id, signature) in union_signatures {
            self.union_layout(signature.span, def_id, &signature, &[], &[]);
        }
        let enum_signatures: Vec<(DefId, EnumSignature)> = self
            .signatures
            .enums
            .iter()
            .map(|(def_id, signature)| (*def_id, signature.clone()))
            .collect();
        for (def_id, signature) in enum_signatures {
            self.enum_layout(signature.span, Some(def_id), &signature, &[], &[]);
        }
        self.finish()
    }

    fn symbol_name(&self, symbol: SymbolId) -> String {
        symbol_text_from_optional_resolver(self.program.symbols, symbol)
    }

    fn compute_roots(mut self, roots: LayoutRoots<'_>) -> nia_ice::IceResult<Layouts> {
        for ty_id in roots.types {
            if self.is_inferred_array_type(*ty_id) || self.is_open_generic_type(*ty_id) {
                continue;
            }
            self.layout_ty(*ty_id, Span::default());
        }
        for def_id in roots.structs {
            if let Some(signature) = self.signatures.structs.get(def_id).cloned()
                && signature.generics.is_empty()
            {
                self.struct_layout(signature.span, *def_id, &signature, &[], &[]);
            }
        }
        for def_id in roots.unions {
            if let Some(signature) = self.signatures.unions.get(def_id).cloned()
                && signature.generics.is_empty()
            {
                self.union_layout(signature.span, *def_id, &signature, &[], &[]);
            }
        }
        self.finish()
    }

    fn finish(self) -> nia_ice::IceResult<Layouts> {
        if let Some(error) = self.internal_error {
            return Err(
                error.with_context(format!("computing layouts for module {:?}", self.module_id))
            );
        }
        Ok(Layouts {
            module_id: self.module_id,
            target: self.target,
            types: self.types,
            structs: self.structs,
            unions: self.unions,
            enums: self.enums,
            enum_instances: self.enum_instances,
            external_enum_instances: self.external_enum_instances,
            struct_instances: self.struct_instances,
            union_instances: self.union_instances,
            diagnostics: self.diagnostics,
        })
    }

    fn substitute_ty(
        &mut self,
        ty: InternedTyId,
        substitutions: &SymbolMap<InternedTyId>,
        const_substitutions: &SymbolMap<ConstGenericArg>,
    ) -> InternedTyId {
        // Declaration normalization must precede substitution for enum payloads
        // and aliases as well as struct/union fields. Source const sites carry
        // no generic environment until they become residual computations; a
        // declaration of another module is not in this module's normalization,
        // so its sites are resolved through the program.
        let ty = self.normalize_ty(ty);
        let ty = match self.program.resolve_const_sites {
            Some(resolve) => resolve(ty),
            None => ty,
        };
        match nia_ty::substitute_ty(
            self.type_context.store,
            &self.type_context.append,
            ty,
            &|name| substitutions.get(name).copied(),
            &|name| const_substitutions.get(name).cloned(),
            None,
        ) {
            Ok(ty) => ty,
            Err(error) => {
                self.internal_error.get_or_insert(error);
                self.type_context.store.error()
            }
        }
    }

    fn layout_ty(&mut self, ty_id: InternedTyId, span: Span) -> Option<TypeLayout> {
        let original_ty_id = ty_id;
        if let Some(layout) = self.types.get(&original_ty_id).cloned() {
            return Some(layout);
        }
        let ty_id = self.normalize_ty(original_ty_id);
        if let Some(layout) = self.types.get(&ty_id).cloned() {
            self.types.insert(original_ty_id, layout.clone());
            return Some(layout);
        }
        if !self.visiting.insert(ty_id) {
            let summary = "recursive type layout is not supported";
            self.diagnostics.push(
                Diagnostic::user_error(codes::STATIC_CHECK, summary)
                    .primary(span, "this value would contain itself by value")
                    .note("a by-value recursive layout has no finite size or alignment")
                    .help("break the cycle with a pointer or another indirection")
                    .finish(),
            );
            return None;
        }
        let layout = match self.type_context.get(ty_id).cloned() {
            Some(TyKind::Primitive(primitive)) => self.primitive_layout(primitive),
            Some(TyKind::Tuple(elems)) => self.tuple_layout(span, &elems),
            Some(TyKind::ClosureState { captures, .. }) => self.tuple_layout(span, &captures),
            Some(TyKind::Vector { elem, lanes }) => self.vector_layout(span, elem, lanes),
            Some(
                TyKind::Pointer { .. }
                | TyKind::VolatilePointer { .. }
                | TyKind::FunctionPointer { .. },
            ) => Some(TypeLayout {
                size: self.target.pointer_size,
                align: self.target.pointer_align,
            }),
            Some(TyKind::FunctionItem { .. }) => Some(TypeLayout { size: 0, align: 1 }),
            Some(TyKind::Slice { .. } | TyKind::TraitObject { .. } | TyKind::Callable { .. }) => {
                fat_pointer_layout(self.target)
                    .or_else(|| self.layout_overflow(span, "fat pointer"))
            }
            Some(
                TyKind::Opaque
                | TyKind::SlicePointee { .. }
                | TyKind::TraitObjectPointee { .. }
                | TyKind::CallablePointee { .. },
            ) => None,
            Some(TyKind::Range { kind, bound }) => self.range_layout(span, kind, bound),
            Some(TyKind::Array { len, elem }) => self.array_layout(span, len, elem),
            Some(TyKind::Optional { elem }) => self.optional_layout(span, elem),
            Some(TyKind::ErrorUnion { error, value }) => {
                self.error_union_layout(span, error, value)
            }
            Some(TyKind::Nominal {
                def_id,
                args,
                const_args,
            }) => self.nominal_layout(span, def_id, &args, &const_args),
            Some(
                TyKind::Error
                | TyKind::ConstOnly
                | TyKind::SelfParam
                | TyKind::BuiltinType(_)
                | TyKind::GenericParam(_)
                | TyKind::BuiltinTrait { .. }
                | TyKind::Projection { .. },
            )
            | None => None,
        };
        self.visiting.remove(&ty_id);
        if let Some(layout) = &layout {
            self.types.insert(ty_id, layout.clone());
            self.types.insert(original_ty_id, layout.clone());
        }
        layout
    }

    fn is_inferred_array_type(&self, ty_id: InternedTyId) -> bool {
        matches!(
            self.type_context.get(ty_id),
            Some(TyKind::Array {
                len: ArrayLenTy::Infer,
                ..
            })
        )
    }

    fn is_open_generic_type(&mut self, ty_id: InternedTyId) -> bool {
        let mut seen = std::mem::take(&mut self.open_generic_seen);
        seen.clear();
        let is_open = self.is_open_generic_type_inner(ty_id, &mut seen);
        self.open_generic_seen = seen;
        is_open
    }

    fn is_open_generic_type_inner(
        &self,
        ty_id: InternedTyId,
        seen: &mut HashSet<InternedTyId>,
    ) -> bool {
        let ty_id = self.normalize_ty(ty_id);
        if !seen.insert(ty_id) {
            return false;
        }
        match self.type_context.get(ty_id) {
            Some(TyKind::GenericParam(_) | TyKind::SelfParam) => true,
            Some(TyKind::Array { len, elem }) => {
                self.is_open_generic_array_len(len, seen)
                    || self.is_open_generic_type_inner(*elem, seen)
            }
            Some(
                TyKind::Opaque
                | TyKind::Vector { .. }
                | TyKind::Primitive(_)
                | TyKind::BuiltinType(_),
            ) => false,
            Some(TyKind::Tuple(elems)) => elems
                .iter()
                .any(|elem| self.is_open_generic_type_inner(*elem, seen)),
            Some(TyKind::ClosureState {
                owner_instance,
                captures,
                params,
                return_type,
                ..
            }) => {
                owner_instance.as_ref().is_some_and(|owner| {
                    owner
                        .self_arg
                        .is_some_and(|ty| self.is_open_generic_type_inner(ty, seen))
                        || owner
                            .args
                            .iter()
                            .any(|arg| self.is_open_generic_type_inner(*arg, seen))
                        || owner
                            .const_args
                            .iter()
                            .any(|arg| self.is_open_generic_const_arg(arg, seen))
                }) || captures
                    .iter()
                    .chain(params)
                    .any(|ty| self.is_open_generic_type_inner(*ty, seen))
                    || self.is_open_generic_type_inner(*return_type, seen)
            }
            Some(
                TyKind::Pointer { elem, .. }
                | TyKind::VolatilePointer { elem, .. }
                | TyKind::Slice { elem, .. }
                | TyKind::SlicePointee { elem },
            ) => self.is_open_generic_type_inner(*elem, seen),
            Some(
                TyKind::Optional { elem }
                | TyKind::Range {
                    bound: Some(elem), ..
                },
            ) => self.is_open_generic_type_inner(*elem, seen),
            Some(TyKind::Range { bound: None, .. }) => false,
            Some(TyKind::ErrorUnion { error, value }) => {
                self.is_open_generic_type_inner(*error, seen)
                    || self.is_open_generic_type_inner(*value, seen)
            }
            Some(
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
                },
            ) => {
                params
                    .iter()
                    .any(|param| self.is_open_generic_type_inner(*param, seen))
                    || self.is_open_generic_type_inner(*return_type, seen)
            }
            Some(TyKind::FunctionItem {
                self_arg,
                args,
                const_args,
                params,
                return_type,
                ..
            }) => {
                self_arg.is_some_and(|ty| self.is_open_generic_type_inner(ty, seen))
                    || args
                        .iter()
                        .any(|arg| self.is_open_generic_type_inner(*arg, seen))
                    || const_args
                        .iter()
                        .any(|arg| self.is_open_generic_const_arg(arg, seen))
                    || params
                        .iter()
                        .any(|param| self.is_open_generic_type_inner(*param, seen))
                    || self.is_open_generic_type_inner(*return_type, seen)
            }
            Some(TyKind::Nominal {
                args, const_args, ..
            }) => {
                args.iter()
                    .any(|arg| self.is_open_generic_type_inner(*arg, seen))
                    || const_args
                        .iter()
                        .any(|arg| self.is_open_generic_const_arg(arg, seen))
            }
            Some(TyKind::BuiltinTrait { args, .. }) => args
                .iter()
                .any(|arg| self.is_open_generic_type_inner(*arg, seen)),
            Some(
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
                },
            ) => {
                trait_args
                    .iter()
                    .any(|arg| self.is_open_generic_type_inner(*arg, seen))
                    || trait_const_args
                        .iter()
                        .any(|arg| self.is_open_generic_const_arg(arg, seen))
                    || associated_type_bindings.iter().any(|binding| {
                        self.is_open_generic_type_inner(binding.ty, seen)
                            || binding
                                .trait_args
                                .iter()
                                .any(|arg| self.is_open_generic_type_inner(*arg, seen))
                            || binding
                                .trait_const_args
                                .iter()
                                .any(|arg| self.is_open_generic_const_arg(arg, seen))
                    })
            }
            Some(TyKind::Projection {
                self_ty,
                trait_args,
                trait_const_args,
                ..
            }) => {
                self.is_open_generic_type_inner(*self_ty, seen)
                    || trait_args
                        .iter()
                        .any(|arg| self.is_open_generic_type_inner(*arg, seen))
                    || trait_const_args
                        .iter()
                        .any(|arg| self.is_open_generic_const_arg(arg, seen))
            }
            Some(TyKind::Error | TyKind::ConstOnly) | None => false,
        }
    }

    fn is_open_generic_array_len(
        &self,
        len: &ArrayLenTy,
        seen: &mut HashSet<InternedTyId>,
    ) -> bool {
        match len {
            ArrayLenTy::GenericParam(_) => true,
            ArrayLenTy::Computation(expr) => {
                expr.contains_generic(&mut |ty| self.is_open_generic_type_inner(ty, seen))
            }
            ArrayLenTy::Builtin { ty, .. } => self.is_open_generic_type_inner(*ty, seen),
            ArrayLenTy::Infer | ArrayLenTy::ConstValue(_) | ArrayLenTy::ConstExpr(_) => false,
        }
    }

    fn is_open_generic_const_arg(
        &self,
        arg: &ConstGenericArg,
        seen: &mut HashSet<InternedTyId>,
    ) -> bool {
        arg.contains_generic(|ty| self.is_open_generic_type_inner(ty, seen))
    }

    fn primitive_layout(&self, primitive: PrimitiveTy) -> Option<TypeLayout> {
        Some(primitive_layout(primitive, self.target))
    }

    fn vector_layout(&mut self, span: Span, elem: PrimitiveTy, lanes: u32) -> Option<TypeLayout> {
        let Some(layout) = vector_layout(elem, lanes, self.target) else {
            self.diagnostics.push(Diagnostic::user_error_at(
                codes::STATIC_CHECK,
                span,
                "SIMD vector layout is invalid or overflowed",
            ));
            return None;
        };
        Some(layout)
    }

    fn array_layout(
        &mut self,
        span: Span,
        len: ArrayLenTy,
        elem: InternedTyId,
    ) -> Option<TypeLayout> {
        let elem_layout = self.layout_ty(elem, span)?;
        let len = match len {
            ArrayLenTy::Infer => {
                self.diagnostics.push(
                    Diagnostic::user_error(codes::STATIC_CHECK, "array layout requires a concrete length")
                        .primary(span, "the array length is still inferred here")
                        .note("layout computation needs one concrete element count before it can determine size and alignment")
                        .help("add an explicit array length or provide a context that resolves the length")
                        .finish(),
                );
                return None;
            }
            ArrayLenTy::GenericParam(name) => {
                let name = self.symbol_name(name);
                let summary =
                    format!("array layout requires concrete value for const generic `{name}`");
                self.diagnostics.push(
                    Diagnostic::user_error(codes::STATIC_CHECK, summary.clone())
                        .primary(span, summary)
                        .note(format!(
                            "the const generic `{name}` has no value in this layout instance"
                        ))
                        .help(format!(
                            "instantiate the type with an explicit value for `{name}`"
                        ))
                        .finish(),
                );
                return None;
            }
            ArrayLenTy::ConstValue(value) => value,
            ArrayLenTy::Computation(expr) => {
                let ty = match self
                    .type_context
                    .append
                    .primitive(nia_ty::PrimitiveTy::Usize)
                {
                    Ok(ty) => ty,
                    Err(error) => {
                        self.internal_error = Some(error);
                        return None;
                    }
                };
                let arg = ConstGenericArg {
                    ty,
                    value: nia_ty::ConstGenericValue::Computation(expr),
                };
                let Some(evaluate) = self.program.const_argument else {
                    self.internal_error = Some(nia_ice::Ice::new(
                        "closed array computation has no semantic evaluator",
                    ));
                    return None;
                };
                match evaluate(&arg) {
                    Ok(Ok(value)) => match nia_ty::array_len_from_const_arg(&value) {
                        Some(ArrayLenTy::ConstValue(value)) => value,
                        _ => {
                            self.internal_error = Some(nia_ice::Ice::new(
                                "array computation evaluator returned a non-length value",
                            ));
                            return None;
                        }
                    },
                    Ok(Err(diagnostics)) => {
                        self.diagnostics.extend(diagnostics);
                        return None;
                    }
                    Err(error) => {
                        self.internal_error = Some(error);
                        return None;
                    }
                }
            }
            ArrayLenTy::ConstExpr(id) => {
                let value = if id.module_id == self.module_id {
                    self.array_lengths.array_len(id)
                } else {
                    self.program
                        .array_lengths
                        .and_then(|array_lengths| array_lengths(id))
                };
                let value = match value {
                    Some(ArrayLengthValue::Known(value)) => Some(value),
                    Some(ArrayLengthValue::Failed) => return None,
                    None => None,
                };
                let Some(value) = value else {
                    self.diagnostics.push(
                        Diagnostic::user_error(codes::STATIC_CHECK, "array length was not evaluated by const")
                            .primary(span, "the array length has no evaluated const value")
                            .note("layout computation cannot use an unevaluated const expression as a storage size")
                            .help("make the length expression a valid compile-time constant")
                            .finish(),
                    );
                    return None;
                };
                value
            }
            ArrayLenTy::Builtin { builtin, ty } => {
                let Some(layout) = self.layout_ty(ty, span) else {
                    let summary = format!(
                        "cannot compute layout for array length builtin `@{}`",
                        builtin.name()
                    );
                    self.diagnostics.push(
                        Diagnostic::user_error(codes::STATIC_CHECK, summary.clone())
                            .primary(span, summary)
                            .note("the layout builtin depends on a type whose size or alignment is invalid")
                            .help("use a concrete, finite-sized type as the builtin operand")
                            .finish(),
                    );
                    return None;
                };
                layout.builtin_value(builtin)
            }
        };
        let Some(layout) = crate::array_layout(&elem_layout, len) else {
            self.diagnostics
                .push(layout_overflow_diagnostic(span, "array"));
            return None;
        };
        Some(layout)
    }

    fn tuple_layout(&mut self, span: Span, elems: &[InternedTyId]) -> Option<TypeLayout> {
        let mut layouts = Vec::with_capacity(elems.len());
        for elem in elems {
            layouts.push(self.layout_ty(*elem, span)?);
        }
        sequential_layout(&layouts).or_else(|| self.layout_overflow(span, "tuple"))
    }

    fn range_layout(
        &mut self,
        span: Span,
        kind: RangeTyKind,
        bound: Option<InternedTyId>,
    ) -> Option<TypeLayout> {
        let bound_layout = match bound {
            Some(bound) => Some(self.layout_ty(bound, span)?),
            None => None,
        };
        crate::range_layout(kind, bound_layout.as_ref())
            .or_else(|| self.layout_overflow(span, "range"))
    }

    fn optional_layout(&mut self, span: Span, elem: InternedTyId) -> Option<TypeLayout> {
        let elem_layout = self.layout_ty(elem, span)?;
        tagged_union_layout(&[elem_layout]).or_else(|| self.layout_overflow(span, "optional"))
    }

    fn error_union_layout(
        &mut self,
        span: Span,
        error: InternedTyId,
        value: InternedTyId,
    ) -> Option<TypeLayout> {
        let error_layout = self.layout_ty(error, span)?;
        let value_layout = self.layout_ty(value, span)?;
        tagged_union_layout(&[error_layout, value_layout])
            .or_else(|| self.layout_overflow(span, "error union"))
    }

    fn nominal_layout(
        &mut self,
        span: Span,
        def_id: GlobalDefId,
        args: &[InternedTyId],
        const_args: &[ConstGenericArg],
    ) -> Option<TypeLayout> {
        if def_id.module_id != self.module_id {
            return self.external_nominal_layout(span, def_id, args, const_args);
        }
        if let Some(signature) = self.signatures.structs.get(&def_id.def_id).cloned() {
            return self.struct_layout(span, def_id.def_id, &signature, args, const_args);
        }
        if let Some(signature) = self.signatures.unions.get(&def_id.def_id).cloned() {
            return self.union_layout(span, def_id.def_id, &signature, args, const_args);
        }
        if let Some(signature) = self.signatures.enums.get(&def_id.def_id).cloned() {
            return self.enum_layout(span, Some(def_id.def_id), &signature, args, const_args);
        }
        if let Some(signature) = self.signatures.type_aliases.get(&def_id.def_id).cloned() {
            // Layout may run on semantic roots before normalization has replaced
            // aliases. Expand local aliases here just as the program path does.
            return self.type_alias_layout(span, &signature, args, const_args);
        }
        None
    }

    fn detailed_struct_layout(
        &mut self,
        span: Span,
        def_id: GlobalDefId,
        args: &[InternedTyId],
        const_args: &[ConstGenericArg],
    ) -> Option<TypeLayout> {
        if def_id.module_id == self.module_id {
            let signature = self.signatures.structs.get(&def_id.def_id)?.clone();
            return self.struct_layout(span, def_id.def_id, &signature, args, const_args);
        }
        let signature = self
            .program
            .structs
            .and_then(|signatures| signatures.get(&def_id).cloned())
            .or_else(|| self.program.struct_.and_then(|query| query(def_id)))?
            .signature;
        self.external_struct_layout(span, def_id, &signature, args, const_args)
    }

    fn detailed_union_layout(
        &mut self,
        span: Span,
        def_id: GlobalDefId,
        args: &[InternedTyId],
        const_args: &[ConstGenericArg],
    ) -> Option<TypeLayout> {
        if def_id.module_id == self.module_id {
            let signature = self.signatures.unions.get(&def_id.def_id)?.clone();
            return self.union_layout(span, def_id.def_id, &signature, args, const_args);
        }
        let signature = self
            .program
            .unions
            .and_then(|signatures| signatures.get(&def_id).cloned())
            .or_else(|| self.program.union.and_then(|query| query(def_id)))?
            .signature;
        self.external_union_layout(span, def_id, &signature, args, const_args)
    }

    fn external_nominal_layout(
        &mut self,
        span: Span,
        def_id: GlobalDefId,
        args: &[InternedTyId],
        const_args: &[ConstGenericArg],
    ) -> Option<TypeLayout> {
        if let Some(program_structs) = self.program.structs
            && let Some(signature) = program_structs.get(&def_id).cloned()
        {
            let signature = signature.signature;
            self.demand_sized_generic_arguments(
                &signature.generic_params,
                &signature.where_predicates,
                args,
                const_args,
            );
            return self
                .cached_external_nominal_layout(def_id, args, const_args)
                .or_else(|| {
                    self.external_struct_layout(span, def_id, &signature, args, const_args)
                });
        }
        if let Some(program_struct) = self.program.struct_
            && let Some(signature) = program_struct(def_id)
        {
            let signature = signature.signature;
            self.demand_sized_generic_arguments(
                &signature.generic_params,
                &signature.where_predicates,
                args,
                const_args,
            );
            return self
                .cached_external_nominal_layout(def_id, args, const_args)
                .or_else(|| {
                    self.external_struct_layout(span, def_id, &signature, args, const_args)
                });
        }
        if let Some(program_unions) = self.program.unions
            && let Some(signature) = program_unions.get(&def_id).cloned()
        {
            let signature = signature.signature;
            self.demand_sized_generic_arguments(
                &signature.generic_params,
                &signature.where_predicates,
                args,
                const_args,
            );
            return self
                .cached_external_nominal_layout(def_id, args, const_args)
                .or_else(|| {
                    self.external_union_layout(span, def_id, &signature, args, const_args)
                });
        }
        if let Some(program_union) = self.program.union
            && let Some(signature) = program_union(def_id)
        {
            let signature = signature.signature;
            self.demand_sized_generic_arguments(
                &signature.generic_params,
                &signature.where_predicates,
                args,
                const_args,
            );
            return self
                .cached_external_nominal_layout(def_id, args, const_args)
                .or_else(|| {
                    self.external_union_layout(span, def_id, &signature, args, const_args)
                });
        }
        if let Some(layout) = self.cached_external_nominal_layout(def_id, args, const_args) {
            return Some(layout);
        }
        if let Some(program_enums) = self.program.enums
            && let Some(signature) = program_enums.get(&def_id).cloned()
        {
            let signature = signature.signature;
            return self.external_enum_layout(span, def_id, &signature, args, const_args);
        }
        if let Some(program_enum) = self.program.enum_
            && let Some(signature) = program_enum(def_id)
        {
            return self.external_enum_layout(span, def_id, &signature.signature, args, const_args);
        }
        if let Some(program_type_aliases) = self.program.type_aliases
            && let Some(signature) = program_type_aliases.get(&def_id).cloned()
        {
            let signature = signature.signature;
            return self.type_alias_layout(span, &signature, args, const_args);
        }
        if let Some(program_type_alias) = self.program.type_alias
            && let Some(signature) = program_type_alias(def_id)
        {
            let signature = signature.signature;
            return self.type_alias_layout(span, &signature, args, const_args);
        }
        None
    }

    fn cached_external_nominal_layout(
        &self,
        def_id: GlobalDefId,
        args: &[InternedTyId],
        const_args: &[ConstGenericArg],
    ) -> Option<TypeLayout> {
        self.program
            .layouts
            .and_then(|query| query(def_id.module_id))
            .and_then(|layouts| {
                layouts.nominal_type_layout_with_const_args(def_id, args, const_args)
            })
    }

    /// A nominal declaration's `T: Sized` predicates are representation
    /// demands even when the declaration stores `T` only behind a pointer.
    /// Propagate those concrete arguments into this layout computation so a
    /// later body check can resolve the same `Sized` fact from the product.
    fn demand_sized_generic_arguments(
        &mut self,
        generic_params: &[nia_item_signatures::GenericParamSignature],
        predicates: &[nia_defs::WherePredicateSignature],
        args: &[InternedTyId],
        const_args: &[ConstGenericArg],
    ) {
        let Some((substitutions, const_substitutions)) =
            generic_argument_substitutions(generic_params, args, const_args)
        else {
            return;
        };
        for predicate in predicates {
            let constrained_ty =
                self.substitute_ty(predicate.ty, &substitutions, &const_substitutions);
            let is_sized = predicate.bounds.iter().any(|bound| {
                let trait_ty =
                    self.substitute_ty(bound.trait_ty, &substitutions, &const_substitutions);
                matches!(
                    self.type_context.get(self.normalize_ty(trait_ty)),
                    Some(TyKind::BuiltinTrait {
                        trait_id: BuiltinTrait::Sized,
                        args,
                    }) if args.is_empty()
                )
            });
            if is_sized {
                let _ = self.layout_ty(constrained_ty, predicate.span);
            }
        }
    }

    fn type_alias_layout(
        &mut self,
        span: Span,
        signature: &TypeAliasSignature,
        args: &[InternedTyId],
        const_args: &[ConstGenericArg],
    ) -> Option<TypeLayout> {
        let (substitutions, const_substitutions) =
            generic_argument_substitutions(&signature.generic_params, args, const_args)?;
        let target = self.substitute_ty(signature.target, &substitutions, &const_substitutions);
        self.layout_ty(target, span)
    }

    fn external_struct_layout(
        &mut self,
        _span: Span,
        def_id: GlobalDefId,
        signature: &StructSignature,
        args: &[InternedTyId],
        const_args: &[ConstGenericArg],
    ) -> Option<TypeLayout> {
        self.demand_sized_generic_arguments(
            &signature.generic_params,
            &signature.where_predicates,
            args,
            const_args,
        );
        let key = GlobalStructLayoutKey {
            def_id,
            args: args.to_vec(),
            const_args: const_args.to_vec(),
        };
        if let Some(existing) = self.external_struct_instances.get(&key) {
            return Some(existing.layout.clone());
        }
        let (substitutions, const_substitutions) =
            generic_argument_substitutions(&signature.generic_params, args, const_args)?;
        let local_key = StructLayoutKey {
            def_id: def_id.def_id,
            args: args.to_vec(),
            const_args: const_args.to_vec(),
        };
        let struct_layout = if signature.is_extern {
            self.c_struct_layout(&local_key, signature, &substitutions, &const_substitutions)?
        } else {
            self.nia_struct_layout(&local_key, signature, &substitutions, &const_substitutions)?
        };
        let layout = struct_layout.layout.clone();
        self.external_struct_instances.insert(key, struct_layout);
        Some(layout)
    }

    fn external_union_layout(
        &mut self,
        span: Span,
        def_id: GlobalDefId,
        signature: &UnionSignature,
        args: &[InternedTyId],
        const_args: &[ConstGenericArg],
    ) -> Option<TypeLayout> {
        self.demand_sized_generic_arguments(
            &signature.generic_params,
            &signature.where_predicates,
            args,
            const_args,
        );
        let key = GlobalStructLayoutKey {
            def_id,
            args: args.to_vec(),
            const_args: const_args.to_vec(),
        };
        if let Some(existing) = self.external_union_instances.get(&key) {
            return Some(existing.layout.clone());
        }
        let (substitutions, const_substitutions) =
            generic_argument_substitutions(&signature.generic_params, args, const_args)?;
        if signature.fields.is_empty() {
            self.diagnostics.push(Diagnostic::user_error_at(
                codes::STATIC_CHECK,
                span,
                "union requires at least one field",
            ));
            return None;
        }
        let local_key = StructLayoutKey {
            def_id: def_id.def_id,
            args: args.to_vec(),
            const_args: const_args.to_vec(),
        };
        let union_layout =
            self.union_field_layout(&local_key, signature, &substitutions, &const_substitutions)?;
        let layout = union_layout.layout.clone();
        self.external_union_instances.insert(key, union_layout);
        Some(layout)
    }

    fn enum_layout(
        &mut self,
        span: Span,
        def_id: Option<DefId>,
        signature: &EnumSignature,
        args: &[InternedTyId],
        const_args: &[ConstGenericArg],
    ) -> Option<TypeLayout> {
        let key = def_id.map(|def_id| StructLayoutKey {
            def_id,
            args: args.to_vec(),
            const_args: const_args.to_vec(),
        });
        if let Some(key) = &key
            && let Some(existing) = self.enum_instances.get(key)
        {
            return Some(existing.layout.clone());
        }
        let enum_layout = self.build_enum_layout(span, signature, args, const_args)?;
        let layout = enum_layout.layout.clone();
        if let Some(key) = key {
            if key.args.is_empty() && key.const_args.is_empty() {
                self.enums.insert(key.def_id, enum_layout.clone());
            }
            self.enum_instances.insert(key, enum_layout);
        }
        Some(layout)
    }

    fn build_enum_layout(
        &mut self,
        span: Span,
        signature: &EnumSignature,
        args: &[InternedTyId],
        const_args: &[ConstGenericArg],
    ) -> Option<EnumLayout> {
        let (substitutions, const_substitutions) =
            generic_argument_substitutions(&signature.generic_params, args, const_args)?;
        let tag_ty =
            self.substitute_ty(signature.backing_type, &substitutions, &const_substitutions);
        let tag = self.layout_ty(tag_ty, span)?;
        let mut variants = Vec::with_capacity(signature.variants.len());
        for variant in &signature.variants {
            let pending = match &variant.payload {
                EnumVariantPayloadSignature::Unit => Vec::new(),
                EnumVariantPayloadSignature::Tuple(fields) => fields
                    .iter()
                    .map(|ty| {
                        let ty = self.substitute_ty(*ty, &substitutions, &const_substitutions);
                        Some(PendingEnumFieldLayout {
                            def_id: None,
                            layout: self.layout_ty(ty, variant.span)?,
                        })
                    })
                    .collect::<Option<Vec<_>>>()?,
                EnumVariantPayloadSignature::Named(fields) => fields
                    .iter()
                    .map(|field| {
                        let ty = self.substitute_ty(field.ty, &substitutions, &const_substitutions);
                        Some(PendingEnumFieldLayout {
                            def_id: Some(field.def_id),
                            layout: self.layout_ty(ty, field.span)?,
                        })
                    })
                    .collect::<Option<Vec<_>>>()?,
            };
            let Some((payload, fields)) = place_enum_fields(pending) else {
                return self.layout_overflow(variant.span, "enum payload");
            };
            variants.push(EnumVariantLayout {
                def_id: variant.def_id,
                payload,
                fields,
            });
        }
        let has_payload = variants.iter().any(|variant| !variant.fields.is_empty());
        let layout = if has_payload {
            let Some(layout) = tagged_union_layout_with_tag(
                &tag,
                &variants
                    .iter()
                    .map(|variant| variant.payload.clone())
                    .collect::<Vec<_>>(),
            ) else {
                return self.layout_overflow(span, "enum");
            };
            layout
        } else {
            tag.clone()
        };
        let payload_offset = if has_payload {
            let payload_align = variants
                .iter()
                .map(|variant| variant.payload.align)
                .max()
                .unwrap_or(1);
            let Some(offset) = align_to(tag.size, payload_align) else {
                return self.layout_overflow(span, "enum payload offset");
            };
            Some(offset)
        } else {
            None
        };
        let enum_layout = EnumLayout {
            layout: layout.clone(),
            tag,
            payload_offset,
            variants,
        };
        Some(enum_layout)
    }

    fn external_enum_layout(
        &mut self,
        span: Span,
        def_id: GlobalDefId,
        signature: &EnumSignature,
        args: &[InternedTyId],
        const_args: &[ConstGenericArg],
    ) -> Option<TypeLayout> {
        let key = GlobalStructLayoutKey {
            def_id,
            args: args.to_vec(),
            const_args: const_args.to_vec(),
        };
        if let Some(existing) = self.external_enum_instances.get(&key) {
            return Some(existing.layout.clone());
        }
        let product = self.build_enum_layout(span, signature, args, const_args)?;
        let layout = product.layout.clone();
        self.external_enum_instances.insert(key, product);
        Some(layout)
    }

    fn struct_layout(
        &mut self,
        span: Span,
        def_id: DefId,
        signature: &StructSignature,
        args: &[InternedTyId],
        const_args: &[ConstGenericArg],
    ) -> Option<TypeLayout> {
        let key = StructLayoutKey {
            def_id,
            args: args.to_vec(),
            const_args: const_args.to_vec(),
        };
        if let Some(existing) = self.struct_instances.get(&key) {
            return Some(existing.layout.clone());
        }
        let (substitutions, const_substitutions) =
            generic_argument_substitutions(&signature.generic_params, args, const_args)?;
        if !self.visiting_structs.insert(key.clone()) {
            let summary = "recursive struct layout is not supported";
            self.diagnostics.push(
                Diagnostic::user_error(codes::STATIC_CHECK, summary)
                    .primary(span, "this struct is reached again through a by-value field")
                    .secondary(
                        signature.span,
                        "the struct declaration participates in the recursive layout",
                    )
                    .note("a struct cannot contain an instance of itself directly because its size would be infinite")
                    .help("store the recursive member behind a pointer or another indirection")
                    .finish(),
            );
            return None;
        }
        self.demand_sized_generic_arguments(
            &signature.generic_params,
            &signature.where_predicates,
            args,
            const_args,
        );
        let struct_layout = if signature.is_extern {
            self.c_struct_layout(&key, signature, &substitutions, &const_substitutions)?
        } else {
            self.nia_struct_layout(&key, signature, &substitutions, &const_substitutions)?
        };
        let layout = struct_layout.layout.clone();
        if key.args.is_empty() && key.const_args.is_empty() {
            self.structs.insert(def_id, struct_layout.clone());
        }
        self.struct_instances.insert(key.clone(), struct_layout);
        self.visiting_structs.remove(&key);
        Some(layout)
    }

    fn union_layout(
        &mut self,
        span: Span,
        def_id: DefId,
        signature: &UnionSignature,
        args: &[InternedTyId],
        const_args: &[ConstGenericArg],
    ) -> Option<TypeLayout> {
        let key = StructLayoutKey {
            def_id,
            args: args.to_vec(),
            const_args: const_args.to_vec(),
        };
        if let Some(existing) = self.union_instances.get(&key) {
            return Some(existing.layout.clone());
        }
        let (substitutions, const_substitutions) =
            generic_argument_substitutions(&signature.generic_params, args, const_args)?;
        if signature.fields.is_empty() {
            self.diagnostics.push(Diagnostic::user_error_at(
                codes::STATIC_CHECK,
                span,
                "union requires at least one field",
            ));
            return None;
        }
        if !self.visiting_unions.insert(key.clone()) {
            let summary = "recursive union layout is not supported";
            self.diagnostics.push(
                Diagnostic::user_error(codes::STATIC_CHECK, summary)
                    .primary(span, "this union is reached again through a by-value field")
                    .secondary(
                        signature.span,
                        "the union declaration participates in the recursive layout",
                    )
                    .note("a union cannot contain an instance of itself directly because its storage would be infinite")
                    .help("store the recursive member behind a pointer or another indirection")
                    .finish(),
            );
            return None;
        }
        self.demand_sized_generic_arguments(
            &signature.generic_params,
            &signature.where_predicates,
            args,
            const_args,
        );
        let union_layout =
            self.union_field_layout(&key, signature, &substitutions, &const_substitutions)?;
        let layout = union_layout.layout.clone();
        if key.args.is_empty() && key.const_args.is_empty() {
            self.unions.insert(def_id, union_layout.clone());
        }
        self.union_instances.insert(key.clone(), union_layout);
        self.visiting_unions.remove(&key);
        Some(layout)
    }

    fn nia_struct_layout(
        &mut self,
        key: &StructLayoutKey,
        signature: &StructSignature,
        substitutions: &SymbolMap<InternedTyId>,
        const_substitutions: &SymbolMap<ConstGenericArg>,
    ) -> Option<StructLayout> {
        if signature.is_tuple {
            self.field_order_layout(key, signature, substitutions, const_substitutions)
        } else {
            self.sorted_field_layout(key, signature, substitutions, const_substitutions)
        }
    }

    fn c_struct_layout(
        &mut self,
        key: &StructLayoutKey,
        signature: &StructSignature,
        substitutions: &SymbolMap<InternedTyId>,
        const_substitutions: &SymbolMap<ConstGenericArg>,
    ) -> Option<StructLayout> {
        self.field_order_layout(key, signature, substitutions, const_substitutions)
    }

    fn field_order_layout(
        &mut self,
        key: &StructLayoutKey,
        signature: &StructSignature,
        substitutions: &SymbolMap<InternedTyId>,
        const_substitutions: &SymbolMap<ConstGenericArg>,
    ) -> Option<StructLayout> {
        let fields =
            self.layout_fields(key, &signature.fields, substitutions, const_substitutions)?;
        let Some(layout) = place_struct_fields(fields) else {
            self.visiting_structs.remove(key);
            return self.layout_overflow(signature.span, "struct");
        };
        Some(layout)
    }

    fn sorted_field_layout(
        &mut self,
        key: &StructLayoutKey,
        signature: &StructSignature,
        substitutions: &SymbolMap<InternedTyId>,
        const_substitutions: &SymbolMap<ConstGenericArg>,
    ) -> Option<StructLayout> {
        let mut fields =
            self.layout_fields(key, &signature.fields, substitutions, const_substitutions)?;
        fields.sort_by(|left, right| {
            right
                .layout
                .align
                .cmp(&left.layout.align)
                .then_with(|| right.layout.size.cmp(&left.layout.size))
                .then_with(|| left.source_index.cmp(&right.source_index))
        });
        let Some(layout) = place_struct_fields(fields) else {
            self.visiting_structs.remove(key);
            return self.layout_overflow(signature.span, "struct");
        };
        Some(layout)
    }

    fn layout_fields(
        &mut self,
        key: &StructLayoutKey,
        fields: &[nia_item_signatures::FieldSignature],
        substitutions: &SymbolMap<InternedTyId>,
        const_substitutions: &SymbolMap<ConstGenericArg>,
    ) -> Option<Vec<PendingFieldLayout>> {
        let mut layouts = Vec::new();
        for (source_index, field) in fields.iter().enumerate() {
            let field_ty = self.normalize_ty(field.ty);
            let field_ty = self.substitute_ty(field_ty, substitutions, const_substitutions);
            let Some(field_layout) = self.layout_ty(field_ty, field.span) else {
                self.visiting_structs.remove(key);
                return None;
            };
            layouts.push(PendingFieldLayout {
                def_id: field.def_id,
                source_index,
                layout: field_layout,
            });
        }
        Some(layouts)
    }

    fn union_field_layout(
        &mut self,
        key: &StructLayoutKey,
        signature: &UnionSignature,
        substitutions: &SymbolMap<InternedTyId>,
        const_substitutions: &SymbolMap<ConstGenericArg>,
    ) -> Option<StructLayout> {
        let mut fields = Vec::new();
        for field in &signature.fields {
            let field_ty = self.normalize_ty(field.ty);
            let field_ty = self.substitute_ty(field_ty, substitutions, const_substitutions);
            let Some(field_layout) = self.layout_ty(field_ty, field.span) else {
                self.visiting_unions.remove(key);
                return None;
            };
            fields.push(FieldLayout {
                def_id: field.def_id,
                offset: 0,
                layout: field_layout,
            });
        }
        let Some(layout) = union_layout_from_fields(fields.iter().map(|field| &field.layout))
        else {
            self.visiting_unions.remove(key);
            return self.layout_overflow(signature.span, "union");
        };
        Some(StructLayout { layout, fields })
    }
}

impl LayoutComputer<'_> {
    fn layout_overflow<T>(&mut self, span: Span, kind: &str) -> Option<T> {
        self.diagnostics
            .push(layout_overflow_diagnostic(span, kind));
        None
    }

    fn normalize_ty(&self, ty_id: InternedTyId) -> InternedTyId {
        self.normalized.get(&ty_id).copied().unwrap_or(ty_id)
    }
}

fn layout_overflow_diagnostic(span: Span, kind: &str) -> Diagnostic {
    Diagnostic::user_error(
        codes::STATIC_CHECK,
        format!("{kind} layout size overflowed"),
    )
    .primary(span, "the computed size or alignment cannot be represented")
    .note(format!(
        "the {kind} layout exceeds the target's representable layout arithmetic"
    ))
    .help("reduce the type size, alignment, or element count")
    .finish()
}

#[cfg(test)]
mod tests {
    use super::*;
    use nia_const_check::{
        ConstCheck, ConstInput, ConstModuleInput, ConstProgramContext, check_module_const,
        lower_module_const,
    };
    use nia_defs::{ModuleId, collect_module_defs};
    use nia_ids::ModuleIdAllocator;
    use nia_item_signatures::{ItemSignatureInput, ItemSignatureSource, collect_item_signatures};
    use nia_item_tree::{ActiveModuleItemTree, ModuleItemTree};
    use nia_local_resolve::resolve_module_locals;
    use nia_parser::parse_module_with_symbols;
    use nia_sema_ir::SemanticUseTable;
    use nia_source::SourcePath;
    use nia_symbol::stable_hash;
    use nia_symbol_table::SymbolTable;
    use nia_ty::ConstGenericValue;
    use nia_ty::{PrimitiveTy, TyKind, TypeStore};
    use nia_type_lower::{TypeLoweringContext, lower_module_types_with_context};
    use nia_type_resolve::resolve_module_types_with_symbols;
    use nia_value_resolve::resolve_module_values;

    #[test]
    fn target_data_layout_follows_the_target_c_abi() {
        let layout =
            |name| TargetDataLayout::for_target(nia_target::TargetConfig::parse(name).unwrap());
        assert_eq!(layout("x86_64-unknown-linux"), TargetDataLayout::LP64);
        assert_eq!(layout("aarch64-apple-macos"), TargetDataLayout::LP64);
        assert_eq!(
            layout("x86-unknown-linux"),
            TargetDataLayout {
                pointer_size: 4,
                pointer_align: 4,
                wide_scalar_align: 4,
            }
        );
    }

    #[test]
    fn layout_queries_reject_same_local_definition_from_foreign_module() {
        let modules = ModuleIdAllocator::new().expect("create module ID allocator");
        let owner = modules.allocate().expect("allocate module ID");
        let foreign_module = modules.allocate().expect("allocate module ID");
        let def_id = nia_defs::DefId(7);
        let layout = TypeLayout { size: 4, align: 4 };
        let struct_layout = StructLayout {
            layout: layout.clone(),
            fields: vec![FieldLayout {
                def_id: nia_defs::DefId(9),
                offset: 0,
                layout: layout.clone(),
            }],
        };
        let enum_layout = EnumLayout {
            layout: layout.clone(),
            tag: layout.clone(),
            payload_offset: None,
            variants: Vec::new(),
        };
        let layouts = Layouts {
            module_id: owner,
            target: TargetDataLayout::LP64,
            types: HashMap::new(),
            structs: HashMap::from([(def_id, struct_layout.clone())]),
            unions: HashMap::new(),
            enums: HashMap::from([(def_id, enum_layout)]),
            enum_instances: HashMap::new(),
            external_enum_instances: HashMap::new(),
            struct_instances: HashMap::new(),
            union_instances: HashMap::new(),
            diagnostics: Vec::new(),
        };
        let owned = GlobalDefId {
            module_id: owner,
            def_id,
        };
        let foreign_def = GlobalDefId {
            module_id: foreign_module,
            def_id,
        };
        assert_eq!(
            layouts.nominal_type_layout(owned, &[]),
            Some(layout.clone())
        );
        assert_eq!(layouts.nominal_type_layout(foreign_def, &[]), None);
        assert_eq!(
            layouts.nominal_struct_layout(owned, &[]),
            Some(&struct_layout)
        );
        assert!(layouts.nominal_struct_layout(foreign_def, &[]).is_none());
        assert_eq!(
            layouts.field_offset(
                owned,
                &[],
                GlobalDefId {
                    module_id: owner,
                    def_id: nia_defs::DefId(9),
                }
            ),
            Some(0)
        );
        assert_eq!(
            layouts.field_offset(
                owned,
                &[],
                GlobalDefId {
                    module_id: foreign_module,
                    def_id: nia_defs::DefId(9),
                }
            ),
            None
        );
        assert!(layouts.nominal_enum_layout(owned).is_some());
        assert!(layouts.nominal_enum_layout(foreign_def).is_none());
    }

    #[test]
    fn array_layout_rejects_size_overflow() {
        let element = TypeLayout {
            size: u64::MAX,
            align: 8,
        };
        assert_eq!(array_layout(&element, 2), None);
        assert_eq!(
            array_layout(&TypeLayout { size: 4, align: 4 }, 3),
            Some(TypeLayout { size: 12, align: 4 })
        );
    }

    #[test]
    fn layout_overflow_diagnostic_explains_recovery() {
        let diagnostic = layout_overflow_diagnostic(Span::new(4, 9), "tuple");
        assert_eq!(diagnostic.code.as_str(), "E0501");
        assert_eq!(diagnostic.summary, "tuple layout size overflowed");
        assert_eq!(
            diagnostic.labels[0].message.as_deref(),
            Some("the computed size or alignment cannot be represented")
        );
        assert!(diagnostic.notes[0].contains("tuple layout exceeds"));
        assert_eq!(
            diagnostic.help[0],
            "reduce the type size, alignment, or element count"
        );
    }

    #[test]
    fn vector_layout_uses_native_bit_width_and_allocation_alignment() {
        assert_eq!(
            vector_layout(PrimitiveTy::Bool, 16, TargetDataLayout::LP64),
            Some(TypeLayout { size: 2, align: 2 })
        );
        assert_eq!(
            vector_layout(PrimitiveTy::U8, 16, TargetDataLayout::LP64),
            Some(TypeLayout {
                size: 16,
                align: 16,
            })
        );
        assert_eq!(
            vector_layout(PrimitiveTy::F32, 3, TargetDataLayout::LP64),
            Some(TypeLayout {
                size: 16,
                align: 16,
            })
        );
        assert_eq!(
            vector_layout(PrimitiveTy::Usize, 2, TargetDataLayout::LP64),
            Some(TypeLayout {
                size: 16,
                align: 16,
            })
        );
    }

    #[test]
    fn open_generic_detection_follows_nested_type_store_dependencies() {
        let module_ids = ModuleIdAllocator::new().expect("create module ID allocator");
        let module_id = module_ids.allocate().expect("allocate module ID");
        let (module, symbols) = parse_test_module("fun main() {}");
        let defs = collect_module_defs(module_id, &module).expect("collect definitions");
        let resolved = resolve_module_types_with_symbols(&module, &defs, &symbols);
        let (type_store, lowered) = lower_test_module(&module, &resolved, &defs);
        let signatures = collect_test_signatures(&module, &defs, &lowered, &type_store);
        let append = type_store.append_for_module(module_id);
        let concrete = append
            .primitive(PrimitiveTy::U8)
            .expect("intern concrete type");
        let generic = append
            .intern(TyKind::GenericParam(sym("T")))
            .expect("intern generic type");
        let generic_tuple = append
            .intern(TyKind::Tuple(vec![concrete, generic, concrete]))
            .expect("intern generic tuple");
        let generic_const = append
            .intern(TyKind::Nominal {
                def_id: GlobalDefId {
                    module_id,
                    def_id: nia_defs::DefId(1),
                },
                args: Vec::new(),
                const_args: vec![ConstGenericArg {
                    ty: concrete,
                    value: ConstGenericValue::GenericParam(sym("N")),
                }],
            })
            .expect("intern const-generic nominal type");
        let generic_layout_operand = append
            .intern(TyKind::Array {
                len: ArrayLenTy::Builtin {
                    builtin: LayoutBuiltin::Size,
                    ty: generic_tuple,
                },
                elem: concrete,
            })
            .expect("intern layout-builtin array type");
        let mut owner_closures = Vec::new();
        for (self_arg, args, const_args) in [
            (Some(generic), Vec::new(), Vec::new()),
            (None, vec![generic], Vec::new()),
            (
                None,
                Vec::new(),
                vec![ConstGenericArg {
                    ty: generic,
                    value: ConstGenericValue::Int(nia_ty::IntConst::unsigned(0)),
                }],
            ),
            (
                None,
                Vec::new(),
                vec![ConstGenericArg {
                    ty: concrete,
                    value: ConstGenericValue::GenericParam(sym("N")),
                }],
            ),
            (
                Some(concrete),
                vec![concrete],
                vec![ConstGenericArg {
                    ty: concrete,
                    value: ConstGenericValue::Int(nia_ty::IntConst::unsigned(0)),
                }],
            ),
        ] {
            let closure = append
                .intern(TyKind::ClosureState {
                    closure_id: nia_ids::ClosureId {
                        owner: GlobalDefId {
                            module_id,
                            def_id: nia_defs::DefId(2),
                        },
                        ordinal: 0,
                    },
                    owner_instance: Some(nia_ty::ClosureOwnerInstance {
                        arg_module_id: module_id,
                        self_arg,
                        args,
                        const_args,
                    }),
                    captures: vec![concrete],
                    params: Vec::new(),
                    return_type: concrete,
                })
                .expect("intern closure with owner instance");
            owner_closures.push(closure);
        }
        let closed = append
            .intern(TyKind::Tuple(vec![concrete, concrete]))
            .expect("intern closed tuple");
        let mut shared_dag = concrete;
        for _ in 0..64 {
            shared_dag = append
                .intern(TyKind::Tuple(vec![shared_dag, shared_dag]))
                .expect("intern shared type DAG layer");
        }
        let normalized = HashMap::new();
        let no_array_lengths = |_: GlobalConstExprId| None;
        let mut computer = LayoutComputer::new(LayoutComputationInput {
            type_store: &type_store,
            defs: &defs,
            signatures: &signatures,
            root_types: &[],
            normalized: &normalized,
            array_lengths: &no_array_lengths,
            target: TargetDataLayout::LP64,
            program: ProgramLayoutContext::default(),
        });

        assert!(computer.is_open_generic_type(generic_tuple));
        assert!(computer.is_open_generic_type(generic_const));
        assert!(computer.is_open_generic_type(generic_layout_operand));
        for ty in &owner_closures[..4] {
            assert!(computer.is_open_generic_type(*ty));
        }
        assert!(!computer.is_open_generic_type(owner_closures[4]));
        assert!(!computer.is_open_generic_type(closed));
        assert!(!computer.is_open_generic_type(shared_dag));
        assert_eq!(computer.open_generic_seen.len(), 65);
        let scratch_capacity = computer.open_generic_seen.capacity();
        assert!(!computer.is_open_generic_type(shared_dag));
        assert_eq!(computer.open_generic_seen.capacity(), scratch_capacity);

        let layouts = computer
            .compute_roots(LayoutRoots {
                types: &owner_closures,
                ..LayoutRoots::default()
            })
            .expect("compute closure layouts");
        for ty in &owner_closures[..4] {
            assert!(!layouts.types.contains_key(ty));
        }
        assert_eq!(
            layouts.types.get(&owner_closures[4]),
            Some(&TypeLayout { size: 1, align: 1 })
        );
    }

    include!("tests/layout/test_support.rs");

    #[path = "layout/basic_layouts.rs"]
    mod basic_layouts;

    #[path = "layout/array_lengths.rs"]
    mod array_lengths;

    #[path = "layout/field_layouts.rs"]
    mod field_layouts;

    #[path = "layout/aggregate_instances.rs"]
    mod aggregate_instances;

    #[path = "layout/enum_layouts.rs"]
    mod enum_layouts;
}
