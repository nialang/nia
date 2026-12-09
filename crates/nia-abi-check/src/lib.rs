// SPDX-License-Identifier: GPL-3.0-or-later
//! Validates the subset of Nia types that may cross a C ABI boundary.
//!
//! ABI checking runs on signature types before general type normalization, so
//! aliases must be expanded here rather than treated as opaque nominal types.
//! The checker is intentionally conservative for Nia-specific fat pointers,
//! tagged values, closures, and aggregates whose representation is not a C
//! contract.
//!
//! The crate owns two separate products. [`AbiCheck`] validates explicit C ABI
//! declarations: `extern` functions, globals, and structs. It rejects types
//! with no direct C representation, such as slices, arrays by value, `bool`,
//! `char`, and variadic function pointers, as well as unsupported extern forms
//! such as variadic extern definitions with bodies. [`AbiSignature`]
//! classifies an internal Nia function signature from type and target-layout
//! facts into direct, indirect, zero-sized, and sret passing modes. Both are
//! computed on demand from query facts.

use std::collections::HashMap;

use nia_defs::{DefCollection, DefId};
use nia_diagnostic::{Diagnostic, codes};
use nia_ids::GlobalDefId;
use nia_item_signatures::{
    EnumSignature, FunctionAttribute, FunctionSignature, GlobalSignature, ItemSignatures,
    StructSignature, TypeAliasSignature, UnionSignature, generic_argument_substitutions,
};
use nia_layout::{TargetDataLayout, TypeLayout};
use nia_span::Span;
use nia_target::{Arch, Os, TargetConfig};
use nia_ty::{ArrayLenTy, FunctionPointerAbi, PrimitiveTy, TyKind, TypeStore};

pub mod c_abi;

/// Representation of one source parameter after ABI classification.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AbiParam {
    /// Value is passed in its LLVM/scalar representation.
    Direct { ty: nia_ids::InternedTyId },
    /// Value is passed as the address of a copy that the caller made for
    /// this call. The callee owns that copy and may use it as the
    /// parameter's storage, writes included.
    Indirect {
        ty: nia_ids::InternedTyId,
        align: u64,
    },
    /// Zero-sized value has no machine parameter.
    IgnoreZst,
}

/// Representation of a function result after ABI classification.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AbiReturn {
    /// Value is returned directly.
    Direct { ty: nia_ids::InternedTyId },
    /// Result is written through a hidden first parameter.
    SRet {
        ty: nia_ids::InternedTyId,
        align: u64,
    },
    /// Unit or another zero-sized result has no machine result.
    IgnoreZst,
    /// Diverging functions never return.
    Never,
}

/// Placement of a compiler-inserted ABI parameter relative to source params.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AbiHiddenParamPosition {
    /// Parameter is inserted before source parameters.
    Prefix,
    /// Parameter is inserted after source parameters.
    Suffix,
}

/// Compiler-inserted parameter in a function ABI signature.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AbiHiddenParam {
    /// Destination for an indirect aggregate return.
    SRet {
        align: u64,
        position: AbiHiddenParamPosition,
    },
    /// Caller source-location pointer used by `track_caller`.
    CallerLocation { position: AbiHiddenParamPosition },
}

/// Complete, cacheable internal Nia ABI product for one function signature.
/// C-ABI signatures are classified per target by [`c_abi`].
///
/// This product is intentionally independent of LLVM handles. Consumers use
/// the same classification for declarations, calls, function pointers,
/// closures, and validation, while the target and layout facts remain query
/// inputs supplied by the demand-driven compiler.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AbiSignature {
    pub target: TargetDataLayout,
    pub parameters: Vec<AbiParam>,
    pub return_mode: AbiReturn,
    pub hidden_parameters: Vec<AbiHiddenParam>,
}

/// Produces the canonical internal Nia ABI signature from demand-driven type
/// and layout products. The callbacks are deliberately generic so this crate
/// does not own a global type arena or a linear IR.
pub fn classify_nia_signature(
    type_store: &TypeStore,
    target: TargetConfig,
    params: impl IntoIterator<Item = nia_ids::InternedTyId>,
    return_type: nia_ids::InternedTyId,
    tracks_caller: bool,
    mut layout_of: impl FnMut(nia_ids::InternedTyId) -> Option<TypeLayout>,
    mut payloadless_enum: impl FnMut(nia_ids::GlobalDefId, nia_ids::InternedTyId) -> bool,
) -> AbiSignature {
    let return_mode = classify_return(
        type_store,
        target,
        return_type,
        &mut layout_of,
        &mut payloadless_enum,
    );
    let parameters = params
        .into_iter()
        .map(|ty| {
            classify_param(
                type_store,
                target,
                ty,
                &mut layout_of,
                &mut payloadless_enum,
            )
        })
        .collect::<Vec<_>>();
    let mut hidden_parameters = Vec::new();
    if let AbiReturn::SRet { align, .. } = return_mode {
        hidden_parameters.push(AbiHiddenParam::SRet {
            align,
            position: AbiHiddenParamPosition::Prefix,
        });
    }
    if tracks_caller {
        hidden_parameters.push(AbiHiddenParam::CallerLocation {
            position: AbiHiddenParamPosition::Suffix,
        });
    }
    AbiSignature {
        target: TargetDataLayout::for_target(target),
        parameters,
        return_mode,
        hidden_parameters,
    }
}

/// Classifies one Nia parameter using the canonical ABI rules.
pub fn classify_nia_param(
    type_store: &TypeStore,
    target: TargetConfig,
    ty: nia_ids::InternedTyId,
    mut layout_of: impl FnMut(nia_ids::InternedTyId) -> Option<TypeLayout>,
    mut payloadless_enum: impl FnMut(nia_ids::GlobalDefId, nia_ids::InternedTyId) -> bool,
) -> AbiParam {
    classify_param(
        type_store,
        target,
        ty,
        &mut layout_of,
        &mut payloadless_enum,
    )
}

/// Classifies one Nia return value using the canonical ABI rules.
pub fn classify_nia_return(
    type_store: &TypeStore,
    target: TargetConfig,
    ty: nia_ids::InternedTyId,
    mut layout_of: impl FnMut(nia_ids::InternedTyId) -> Option<TypeLayout>,
    mut payloadless_enum: impl FnMut(nia_ids::GlobalDefId, nia_ids::InternedTyId) -> bool,
) -> AbiReturn {
    classify_return(
        type_store,
        target,
        ty,
        &mut layout_of,
        &mut payloadless_enum,
    )
}

/// A Nia vector call must use the same registers in every function, even
/// when the functions enable different CPU features. Use only the vector
/// width guaranteed by the architecture's baseline, never the build level
/// or the individual function's features. The i686 baseline has no SSE.
///
/// The width that matters is the vector's width in registers, not its size
/// in memory: a `boolxN` mask is bit-packed in memory, but calls promote each
/// lane to at least a byte, so `boolx32` needs a 256-bit register.
fn vector_is_direct(
    target: TargetConfig,
    elem: PrimitiveTy,
    lanes: u32,
    layout: Option<TypeLayout>,
) -> bool {
    let limit = match target.arch() {
        Arch::X86 => 0,
        Arch::X86_64 | Arch::Aarch64 => 16,
    };
    let register_bytes = match elem {
        PrimitiveTy::Bool => Some(u64::from(lanes)),
        _ => layout.map(|layout| layout.size),
    };
    register_bytes.is_some_and(|bytes| bytes <= limit)
}

fn is_zst(
    layout_of: &mut impl FnMut(nia_ids::InternedTyId) -> Option<TypeLayout>,
    ty: nia_ids::InternedTyId,
) -> bool {
    layout_of(ty).is_some_and(|layout| layout.size == 0)
}

fn classify_param(
    store: &TypeStore,
    target: TargetConfig,
    ty: nia_ids::InternedTyId,
    layout_of: &mut impl FnMut(nia_ids::InternedTyId) -> Option<TypeLayout>,
    payloadless_enum: &mut impl FnMut(nia_ids::GlobalDefId, nia_ids::InternedTyId) -> bool,
) -> AbiParam {
    if is_zst(layout_of, ty) {
        return AbiParam::IgnoreZst;
    }
    match store.get(ty) {
        Some(
            TyKind::Primitive(_)
            | TyKind::Pointer { .. }
            | TyKind::VolatilePointer { .. }
            | TyKind::FunctionPointer { .. }
            | TyKind::Slice { .. }
            | TyKind::TraitObject { .. }
            | TyKind::Callable { .. }
            | TyKind::Range { .. },
        ) => AbiParam::Direct { ty },
        Some(TyKind::Vector { elem, lanes })
            if vector_is_direct(target, *elem, *lanes, layout_of(ty)) =>
        {
            AbiParam::Direct { ty }
        }
        Some(TyKind::Nominal { def_id, .. }) if payloadless_enum(*def_id, ty) => {
            AbiParam::Direct { ty }
        }
        Some(
            TyKind::GenericParam(_)
            | TyKind::Opaque
            | TyKind::SelfParam
            | TyKind::BuiltinType(_)
            | TyKind::BuiltinTrait { .. }
            | TyKind::SlicePointee { .. }
            | TyKind::TraitObjectPointee { .. }
            | TyKind::CallablePointee { .. }
            | TyKind::Projection { .. }
            | TyKind::ConstOnly
            | TyKind::Error,
        )
        | None => AbiParam::Direct { ty },
        _ => AbiParam::Indirect {
            ty,
            align: layout_of(ty).map_or(1, |layout| layout.align),
        },
    }
}

fn classify_return(
    store: &TypeStore,
    target: TargetConfig,
    ty: nia_ids::InternedTyId,
    layout_of: &mut impl FnMut(nia_ids::InternedTyId) -> Option<TypeLayout>,
    payloadless_enum: &mut impl FnMut(nia_ids::GlobalDefId, nia_ids::InternedTyId) -> bool,
) -> AbiReturn {
    match store.get(ty) {
        Some(TyKind::Primitive(PrimitiveTy::Never)) => return AbiReturn::Never,
        Some(kind) if kind.is_unit() => return AbiReturn::IgnoreZst,
        _ => {}
    }
    if is_zst(layout_of, ty) {
        return AbiReturn::IgnoreZst;
    }
    match store.get(ty) {
        Some(
            TyKind::Primitive(_)
            | TyKind::Pointer { .. }
            | TyKind::VolatilePointer { .. }
            | TyKind::FunctionPointer { .. }
            | TyKind::Slice { .. }
            | TyKind::TraitObject { .. }
            | TyKind::Callable { .. }
            | TyKind::Range { .. },
        ) => AbiReturn::Direct { ty },
        Some(TyKind::Vector { elem, lanes })
            if vector_is_direct(target, *elem, *lanes, layout_of(ty)) =>
        {
            AbiReturn::Direct { ty }
        }
        Some(TyKind::Nominal { def_id, .. }) if payloadless_enum(*def_id, ty) => {
            AbiReturn::Direct { ty }
        }
        Some(
            TyKind::GenericParam(_)
            | TyKind::Opaque
            | TyKind::SelfParam
            | TyKind::BuiltinType(_)
            | TyKind::BuiltinTrait { .. }
            | TyKind::SlicePointee { .. }
            | TyKind::TraitObjectPointee { .. }
            | TyKind::CallablePointee { .. }
            | TyKind::Projection { .. }
            | TyKind::ConstOnly
            | TyKind::Error,
        )
        | None => AbiReturn::Direct { ty },
        _ => AbiReturn::SRet {
            ty,
            align: layout_of(ty).map_or(1, |layout| layout.align),
        },
    }
}

/// Program-wide nominal declarations needed to classify imported ABI types.
///
/// Type aliases are part of this index because a foreign alias remains nominal
/// in the requesting module's signature store until this checker expands it.
#[derive(Debug, Clone, Copy)]
pub struct ProgramAbiSignatures<'a> {
    /// Imported struct signatures keyed by global definition.
    pub structs: &'a HashMap<GlobalDefId, StructSignature>,
    /// Imported union signatures keyed by global definition.
    pub unions: &'a HashMap<GlobalDefId, UnionSignature>,
    /// Imported enum signatures keyed by global definition.
    pub enums: &'a HashMap<GlobalDefId, nia_item_signatures::EnumSignature>,
    /// Imported type-alias signatures keyed by global definition.
    pub type_aliases: &'a HashMap<GlobalDefId, TypeAliasSignature>,
}

/// Diagnostics produced while validating one module's foreign declarations.
#[derive(Debug, Clone, PartialEq)]
pub struct AbiCheck {
    /// Diagnostics emitted while validating ABI declarations.
    pub diagnostics: Vec<Diagnostic>,
}

/// Per-item-family signature views for the module being checked.
///
/// Keeping these as borrowed maps lets query providers assemble independently
/// cached function, type, and value signature products without cloning them.
#[derive(Debug, Clone, Copy)]
pub struct ModuleAbiSignatures<'a> {
    /// Function signatures declared by the module.
    pub functions: &'a HashMap<DefId, FunctionSignature>,
    /// Struct signatures declared by the module.
    pub structs: &'a HashMap<DefId, StructSignature>,
    /// Union signatures declared by the module.
    pub unions: &'a HashMap<DefId, UnionSignature>,
    /// Enum signatures declared by the module.
    pub enums: &'a HashMap<DefId, EnumSignature>,
    /// Type aliases declared by the module.
    pub type_aliases: &'a HashMap<DefId, TypeAliasSignature>,
    /// Global signatures declared by the module.
    pub globals: &'a HashMap<DefId, GlobalSignature>,
}

/// Checks ABI declarations from a complete, eagerly collected module snapshot.
pub fn check_module_abi(
    defs: &DefCollection,
    type_store: &TypeStore,
    signatures: &ItemSignatures,
    target: TargetConfig,
) -> nia_ice::IceResult<AbiCheck> {
    let empty_structs = HashMap::new();
    let empty_unions = HashMap::new();
    let empty_enums = HashMap::new();
    let empty_type_aliases = HashMap::new();
    check_module_abi_with_program_signatures(
        defs,
        type_store,
        signatures,
        ProgramAbiSignatures {
            structs: &empty_structs,
            unions: &empty_unions,
            enums: &empty_enums,
            type_aliases: &empty_type_aliases,
        },
        target,
    )
}

/// Checks one module while resolving imported nominal types from `program_signatures`.
pub fn check_module_abi_with_program_signatures(
    defs: &DefCollection,
    type_store: &TypeStore,
    signatures: &ItemSignatures,
    program_signatures: ProgramAbiSignatures<'_>,
    target: TargetConfig,
) -> nia_ice::IceResult<AbiCheck> {
    check_module_abi_families_with_program_signatures(
        defs,
        type_store,
        ModuleAbiSignatures {
            functions: &signatures.functions,
            structs: &signatures.structs,
            unions: &signatures.unions,
            enums: &signatures.enums,
            type_aliases: &signatures.type_aliases,
            globals: &signatures.globals,
        },
        program_signatures,
        target,
    )
}

/// Checks independently cached signature families against one C ABI contract.
pub fn check_module_abi_families_with_program_signatures(
    defs: &DefCollection,
    type_store: &TypeStore,
    signatures: ModuleAbiSignatures<'_>,
    program_signatures: ProgramAbiSignatures<'_>,
    target: TargetConfig,
) -> nia_ice::IceResult<AbiCheck> {
    let mut checker = AbiChecker {
        defs,
        type_store,
        signatures,
        program_signatures,
        target,
        diagnostics: Vec::new(),
        internal_error: None,
    };
    checker.check();
    if let Some(error) = checker.internal_error {
        return Err(error.with_context(format!(
            "checking ABI declarations for module {:?}",
            defs.module_id
        )));
    }
    Ok(AbiCheck {
        diagnostics: checker.diagnostics,
    })
}

struct AbiChecker<'a> {
    defs: &'a DefCollection,
    type_store: &'a TypeStore,
    signatures: ModuleAbiSignatures<'a>,
    program_signatures: ProgramAbiSignatures<'a>,
    target: TargetConfig,
    diagnostics: Vec<Diagnostic>,
    internal_error: Option<nia_ice::Ice>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ExternTyContext {
    StructField,
    FunctionParameter,
    FunctionReturn,
    FunctionPointerParameter,
    FunctionPointerReturn,
    Global,
}

impl ExternTyContext {
    fn description(self) -> &'static str {
        match self {
            Self::StructField => "extern struct field",
            Self::FunctionParameter => "extern parameter",
            Self::FunctionReturn => "extern return type",
            Self::FunctionPointerParameter => "extern function pointer parameter",
            Self::FunctionPointerReturn => "extern function pointer return type",
            Self::Global => "extern global",
        }
    }
}

fn extern_type_diagnostic(
    span: Span,
    summary: String,
    note: impl Into<String>,
    help: impl Into<String>,
) -> Diagnostic {
    Diagnostic::user_error(codes::STATIC_CHECK, summary.clone())
        .primary(span, summary)
        .note(note)
        .help(help)
        .finish()
}

impl AbiChecker<'_> {
    fn substitute_ty(
        &mut self,
        ty: nia_ids::InternedTyId,
        substitutions: &nia_symbol::SymbolMap<nia_ids::InternedTyId>,
        const_substitutions: &nia_symbol::SymbolMap<nia_ty::ConstGenericArg>,
    ) -> nia_ids::InternedTyId {
        let append = self.type_store.append_for_module(self.defs.module_id);
        match nia_ty::substitute_ty(
            self.type_store,
            &append,
            ty,
            &|name| substitutions.get(name).copied(),
            &|name| const_substitutions.get(name).cloned(),
            None,
        ) {
            Ok(ty) => ty,
            Err(error) => {
                self.internal_error.get_or_insert(error);
                self.type_store.error()
            }
        }
    }

    fn check(&mut self) {
        for (def_id, signature) in self.signatures.functions {
            // Name what the attribute wrote, not the features it implies.
            for feature in nia_item_signatures::function_cpu_features(&signature.attributes)
                .outermost()
                .filter(|feature| !feature.supports_arch(self.target.arch()))
            {
                self.diagnostics.push(Diagnostic::user_error_at(
                    codes::STATIC_CHECK,
                    signature.span,
                    format!("CPU feature `{feature}` is not available on `{}`; restrict this function with `@[if arch]`", self.target),
                ));
            }
            if signature.is_variadic && !signature.is_extern {
                self.diagnostics.push(Diagnostic::user_error_at(
                    codes::STATIC_CHECK,
                    signature.span,
                    "non-extern variadic function is not supported",
                ));
            }
            if signature.is_extern {
                self.check_extern_function(*def_id, signature);
            }
        }
        for signature in self.signatures.structs.values() {
            if signature.is_extern {
                self.check_extern_struct(signature);
            }
        }
        for signature in self.signatures.globals.values() {
            if signature.is_extern {
                self.check_extern_global(signature);
            }
        }
    }

    fn check_extern_struct(&mut self, signature: &nia_item_signatures::StructSignature) {
        for field in &signature.fields {
            self.check_extern_ty(field.span, field.ty, ExternTyContext::StructField);
        }
    }

    fn check_extern_global(&mut self, signature: &nia_item_signatures::GlobalSignature) {
        let Some(ty) = signature.explicit_type else {
            self.diagnostics.push(Diagnostic::user_error_at(
                codes::STATIC_CHECK,
                signature.span,
                "extern global requires an explicit type",
            ));
            return;
        };
        self.check_extern_ty(signature.span, ty, ExternTyContext::Global);
    }

    fn check_extern_function(&mut self, def_id: DefId, signature: &FunctionSignature) {
        if signature
            .attributes
            .iter()
            .any(|attribute| matches!(attribute, FunctionAttribute::Builtin(_)))
        {
            return;
        }
        if !signature.generics.is_empty() {
            self.diagnostics.push(Diagnostic::user_error_at(
                codes::STATIC_CHECK,
                signature.span,
                "extern function cannot have generic parameters",
            ));
        }
        if signature.is_variadic
            && self.target.arch() == Arch::Aarch64
            && self.target.os() == Os::Windows
        {
            self.diagnostics.push(Diagnostic::user_error_at(
				codes::STATIC_CHECK,
				signature.span,
				"extern variadic functions are not yet supported on Windows ARM64; use a fixed-parameter C wrapper",
			));
        }
        if signature.is_variadic && signature.params.is_empty() {
            self.diagnostics.push(Diagnostic::user_error_at(
                codes::STATIC_CHECK,
                signature.span,
                "extern variadic function requires at least one fixed parameter",
            ));
        }
        if signature.is_variadic && signature.has_body {
            self.diagnostics.push(Diagnostic::user_error_at(
                codes::STATIC_CHECK,
                signature.span,
                "extern variadic function definition is not supported",
            ));
        }
        for param in &signature.params {
            self.check_extern_ty(param.span, param.ty, ExternTyContext::FunctionParameter);
        }
        if self.is_never(signature.return_type) {
            self.diagnostics.push(Diagnostic::user_error_at(
                codes::STATIC_CHECK,
                signature.span,
                "extern return type cannot use `never`",
            ));
        } else if !self.is_unit(signature.return_type) {
            self.check_extern_ty(
                signature.span,
                signature.return_type,
                ExternTyContext::FunctionReturn,
            );
        }
        if let Some(def) = self.defs.defs.get(def_id)
            && def.parent.is_some()
        {
            self.diagnostics.push(Diagnostic::user_error_at(
                codes::STATIC_CHECK,
                signature.span,
                "extern method ABI is not defined",
            ));
        }
    }

    fn check_extern_ty(&mut self, span: Span, ty: nia_ids::InternedTyId, context: ExternTyContext) {
        self.check_extern_ty_inner(span, ty, context, &mut Vec::new());
    }

    fn check_extern_ty_inner(
        &mut self,
        span: Span,
        ty: nia_ids::InternedTyId,
        context: ExternTyContext,
        nominal_stack: &mut Vec<GlobalDefId>,
    ) {
        if matches!(
            context,
            ExternTyContext::FunctionReturn | ExternTyContext::FunctionPointerReturn
        ) && self.is_unit(ty)
        {
            return;
        }
        let context_desc = context.description();
        match self.type_store.get(ty) {
            Some(TyKind::Primitive(PrimitiveTy::Bool)) => {
                self.diagnostics.push(extern_type_diagnostic(
                    span,
                    format!("{context_desc} cannot use `bool` directly"),
                    "the C ABI does not define Nia's boolean representation as a direct foreign scalar",
                    "use an integer type such as `u8` or `i32`, then convert at the Nia boundary",
                ))
            }
            Some(TyKind::Primitive(PrimitiveTy::Char)) => {
                self.diagnostics.push(extern_type_diagnostic(
                    span,
                    format!("{context_desc} cannot use `char` directly"),
                    "Nia `char` is a Unicode scalar, while the C ABI requires an explicit integer representation",
                    "use a fixed-width integer type and convert the scalar explicitly",
                ))
            }
            Some(TyKind::Primitive(PrimitiveTy::Never)) => {
                self.diagnostics.push(extern_type_diagnostic(
                    span,
                    format!("{context_desc} cannot use `never` directly"),
                    "a C function boundary must have a returning result type",
                    "use `()` for a returning function, or remove the foreign declaration for a diverging function",
                ))
            }
            Some(TyKind::Primitive(PrimitiveTy::I128 | PrimitiveTy::U128))
                if self.target.arch() == Arch::X86 =>
            {
                self.diagnostics.push(extern_type_diagnostic(
                    span,
                    format!(
                        "{context_desc} cannot use a 128-bit integer on `{}`",
                        self.target
                    ),
                    "the target's C ABI has no 128-bit integer type",
                    "split the value into two 64-bit integers",
                ))
            }
            Some(TyKind::Primitive(_))
            | Some(TyKind::Pointer { .. })
            | Some(TyKind::VolatilePointer { .. }) => {}
            Some(TyKind::FunctionItem { .. }) => self.diagnostics.push(extern_type_diagnostic(
                span,
                format!("{context_desc} cannot use a function item directly"),
                "function items are compile-time-only values and have no C ABI representation",
                "take an explicit `&fun(...)` pointer before crossing the foreign boundary",
            )),
            Some(TyKind::Opaque) => self.diagnostics.push(extern_type_diagnostic(
                span,
                format!("{context_desc} cannot use incomplete `opaque` directly"),
                "an incomplete type has no size or alignment contract at the foreign boundary",
                "pass a pointer to the opaque value instead of passing it by value",
            )),
            Some(TyKind::Tuple(_)) if self.is_unit(ty) => {
                self.diagnostics.push(extern_type_diagnostic(
                    span,
                    format!("{context_desc} cannot use `()`"),
                    "a zero-sized value has no C representation",
                    "remove the parameter or field, or use `()` only as a return type",
                ))
            }
            Some(TyKind::Tuple(_)) => self.diagnostics.push(extern_type_diagnostic(
                span,
                format!("{context_desc} cannot use tuple by value"),
                "tuple layout is a Nia representation and is not a stable C ABI aggregate",
                "declare an `extern struct` with an explicit field layout, or pass a pointer",
            )),
            Some(TyKind::Vector { .. }) => self.diagnostics.push(extern_type_diagnostic(
                span,
                format!("{context_desc} cannot use SIMD vector by value"),
                "SIMD vector calling conventions vary by target and are not part of this C ABI contract",
                "pass a pointer to the vector or expose a scalar-compatible representation",
            )),
            Some(TyKind::Slice { .. }) => self.diagnostics.push(extern_type_diagnostic(
                span,
                format!("{context_desc} cannot use nia slice directly"),
                "a Nia slice is a fat pointer with language-specific metadata",
                "pass a pointer and an explicit length using C-compatible integer types",
            )),
            Some(TyKind::SlicePointee { .. }) => self.diagnostics.push(extern_type_diagnostic(
                span,
                format!("{context_desc} cannot use unsized slice pointee directly"),
                "an unsized slice pointee cannot be represented as one C value",
                "pass a pointer to the element type together with an explicit length",
            )),
            Some(TyKind::TraitObject { .. }) => self.diagnostics.push(extern_type_diagnostic(
                span,
                format!("{context_desc} cannot use nia trait object directly"),
                "a Nia trait object carries a data pointer and vtable metadata",
                "define an explicit C-compatible handle or pass a pointer to a concrete extern type",
            )),
            Some(TyKind::TraitObjectPointee { .. }) => {
                self.diagnostics.push(extern_type_diagnostic(
                    span,
                    format!("{context_desc} cannot use unsized trait object pointee directly"),
                    "an unsized trait object pointee has no standalone C representation",
                    "pass a pointer to an explicit opaque handle or concrete extern type",
                ))
            }
            Some(TyKind::Callable { .. }) => self.diagnostics.push(extern_type_diagnostic(
                span,
                format!("{context_desc} cannot use nia callable view directly"),
                "a Nia callable view includes closure/environment metadata beyond a C function pointer",
                "use a thin `&fun(...)` pointer without captures, or pass an explicit context pointer",
            )),
            Some(TyKind::CallablePointee { .. }) => {
                self.diagnostics.push(extern_type_diagnostic(
                    span,
                    format!("{context_desc} cannot use unsized callable interface directly"),
                    "an unsized callable interface requires language-specific invocation metadata",
                    "use a compatible thin function pointer and pass captured state explicitly",
                ))
            }
            Some(TyKind::FunctionPointer {
                params,
                return_type,
                is_variadic,
                abi,
            }) => {
                if *abi != FunctionPointerAbi::C {
                    self.diagnostics.push(extern_type_diagnostic(
                        span,
                        format!("{context_desc} must use a C function pointer"),
                        "a Nia function pointer uses the internal calling convention and cannot cross a C ABI boundary",
                        "write the type as `&extern fun(...)` and take the address of an `extern fun`",
                    ));
                }
                if *is_variadic {
                    self.diagnostics.push(extern_type_diagnostic(
                        span,
                        format!("{context_desc} cannot use variadic function pointer"),
                        "variadic function-pointer values do not carry a stable C prototype in Nia's type system",
                        "declare the variadic function directly as `extern fun` instead of passing it as a value",
                    ));
                }
                for param in params {
                    self.check_extern_ty_inner(
                        span,
                        *param,
                        ExternTyContext::FunctionPointerParameter,
                        nominal_stack,
                    );
                }
                if !self.is_unit(*return_type) {
                    self.check_extern_ty_inner(
                        span,
                        *return_type,
                        ExternTyContext::FunctionPointerReturn,
                        nominal_stack,
                    );
                }
            }
            // An array is laid out in place, as in C, wherever it is stored:
            // in a struct or as a static's storage. Only passing it by value
            // has no C counterpart.
            Some(TyKind::Array { len, elem }) => {
                if matches!(context, ExternTyContext::StructField | ExternTyContext::Global) {
                    if matches!(len, ArrayLenTy::Infer | ArrayLenTy::GenericParam(_)) {
                        self.diagnostics.push(Diagnostic::user_error_at(
                            codes::STATIC_CHECK,
                            span,
                            format!("{context_desc} cannot use an unresolved array length"),
                        ));
                    }
                    self.check_extern_ty_inner(span, *elem, context, nominal_stack);
                } else {
                    self.diagnostics.push(Diagnostic::user_error_at(
                        codes::STATIC_CHECK,
                        span,
                        format!("{context_desc} cannot use array by value"),
                    ));
                }
            }
            Some(TyKind::Range { .. }) => self.diagnostics.push(extern_type_diagnostic(
                span,
                format!("{context_desc} cannot use range by value"),
                "a range stores one or more bounds using a Nia-specific representation",
                "expose the bounds as explicit C-compatible fields",
            )),
            Some(TyKind::Optional { .. }) => self.diagnostics.push(extern_type_diagnostic(
                span,
                format!("{context_desc} cannot use optional by value"),
                "an optional is a Nia tagged representation rather than a C scalar or declared aggregate",
                "expose an explicit payload plus presence flag in an `extern struct`",
            )),
            Some(TyKind::ErrorUnion { .. }) => self.diagnostics.push(extern_type_diagnostic(
                span,
                format!("{context_desc} cannot use error union by value"),
                "an error union carries a Nia tag and two alternative payload representations",
                "define a C-compatible `extern struct` with an explicit tag and payload storage",
            )),
            Some(TyKind::ClosureState { .. }) => self.diagnostics.push(extern_type_diagnostic(
                span,
                format!("{context_desc} cannot use closure state directly"),
                "closure state is compiler-managed environment storage, not a stable C value",
                "use a function pointer with an explicit context pointer",
            )),
            Some(TyKind::Nominal {
                def_id,
                args,
                const_args,
            }) => {
                if let Some(alias) = self.type_alias_signature(*def_id).cloned() {
                    if nominal_stack.contains(def_id) {
                        self.diagnostics.push(Diagnostic::user_error_at(
                            codes::STATIC_CHECK,
                            span,
                            format!("recursive type alias cannot be used as {context_desc}"),
                        ));
                        return;
                    }
                    let Some((substitutions, const_substitutions)) =
                        generic_argument_substitutions(&alias.generic_params, args, const_args)
                    else {
                        self.diagnostics.push(Diagnostic::user_error_at(
                            codes::STATIC_CHECK,
                            span,
                            format!("{context_desc} has invalid type alias arguments"),
                        ));
                        return;
                    };
                    // Signature ABI checks precede general normalization. Expand aliases here so
                    // an alias to `bool`, a Nia aggregate, or another forbidden representation
                    // cannot be mistaken for an ABI-safe nominal type.
                    let target =
                        self.substitute_ty(alias.target, &substitutions, &const_substitutions);
                    nominal_stack.push(*def_id);
                    self.check_extern_ty_inner(span, target, context, nominal_stack);
                    nominal_stack.pop();
                    return;
                }
                if self.is_enum_def(*def_id) {
                    self.diagnostics.push(extern_type_diagnostic(
                        span,
                        format!(
                            "{context_desc} cannot use enum directly; use its backing integer type"
                        ),
                        "Nia enum layout and C enum layout are not assumed to have the same representation",
                        "pass the enum's explicit backing integer type across the foreign boundary",
                    ));
                }
                if self.is_union_def(*def_id) {
                    // NIA-FUTURE(internal-abi): classify union by-value passing separately from C ABI.
                    self.diagnostics.push(extern_type_diagnostic(
                        span,
                        format!("{context_desc} cannot use union by value"),
                        "Nia union storage does not yet have a declared C ABI contract",
                        "use an `extern struct` with an explicit representation or pass a pointer",
                    ));
                }
                if let Some(signature) = self.struct_signature(*def_id).cloned() {
                    if signature.fields.is_empty() {
                        self.diagnostics.push(extern_type_diagnostic(
                            span,
                            format!("{context_desc} cannot use empty struct by value"),
                            "an empty aggregate has no portable C value representation",
                            "add a represented field or pass a pointer to the object",
                        ));
                    } else if !signature.is_extern {
                        self.diagnostics.push(extern_type_diagnostic(
                            span,
                            format!("{context_desc} cannot use normal Nia struct by value"),
                            "ordinary Nia structs may reorder fields and are not a foreign layout contract",
                            "declare an `extern struct` with the intended field layout or pass a pointer",
                        ));
                    } else if def_id.module_id != self.defs.module_id
                        && !nominal_stack.contains(def_id)
                    {
                        // Local extern structs are checked by `check`, but an
                        // imported signature has no local declaration pass.
                        // Walk its fields here so a foreign `extern struct`
                        // cannot smuggle bools, Nia aggregates, or other
                        // forbidden representations through one nominal value.
                        let Some((substitutions, const_substitutions)) =
                            generic_argument_substitutions(
                                &signature.generic_params,
                                args,
                                const_args,
                            )
                        else {
                            self.diagnostics.push(Diagnostic::user_error_at(
                                codes::STATIC_CHECK,
                                span,
                                format!("{context_desc} has invalid extern struct arguments"),
                            ));
                            return;
                        };
                        let mut fields = Vec::with_capacity(signature.fields.len());
                        for field in &signature.fields {
                            let ty =
                                self.substitute_ty(field.ty, &substitutions, &const_substitutions);
                            fields.push((field.span, ty));
                        }
                        nominal_stack.push(*def_id);
                        for (field_span, field_ty) in fields {
                            self.check_extern_ty_inner(
                                field_span,
                                field_ty,
                                ExternTyContext::StructField,
                                nominal_stack,
                            );
                        }
                        nominal_stack.pop();
                    }
                } else if !self.is_union_def(*def_id) && !self.is_enum_def(*def_id) {
                    self.diagnostics.push(Diagnostic::internal_error_at(
                        codes::STATIC_CHECK,
                        span,
                        format!("{context_desc} nominal type {def_id:?} has no ABI classification"),
                    ));
                }
            }
            Some(TyKind::BuiltinTrait { .. }) => self.diagnostics.push(Diagnostic::user_error_at(
                codes::STATIC_CHECK,
                span,
                format!("{context_desc} cannot use trait type directly"),
            )),
            Some(TyKind::BuiltinType(builtin)) => self.diagnostics.push(Diagnostic::user_error_at(
                codes::STATIC_CHECK,
                span,
                format!(
                    "{context_desc} cannot use builtin type `{}` directly",
                    builtin.name()
                ),
            )),
            Some(TyKind::GenericParam(_) | TyKind::SelfParam) => {
                self.diagnostics.push(Diagnostic::user_error_at(
                    codes::STATIC_CHECK,
                    span,
                    format!("{context_desc} cannot use generic parameter"),
                ))
            }
            Some(TyKind::Projection { .. }) => self.diagnostics.push(Diagnostic::user_error_at(
                codes::STATIC_CHECK,
                span,
                format!("{context_desc} cannot use unresolved associated type projection"),
            )),
            Some(TyKind::ConstOnly) => self.diagnostics.push(Diagnostic::user_error_at(
                codes::STATIC_CHECK,
                span,
                format!("{context_desc} cannot use const-only value"),
            )),
            Some(TyKind::Error) => {}
            None => self.diagnostics.push(Diagnostic::internal_error_at(
                codes::STATIC_CHECK,
                span,
                format!("extern ABI type {ty:?} is missing from the session type store"),
            )),
        }
    }

    fn is_unit(&self, ty: nia_ids::InternedTyId) -> bool {
        matches!(self.type_store.get(ty), Some(TyKind::Tuple(elems)) if elems.is_empty())
    }

    fn struct_signature(&self, def_id: GlobalDefId) -> Option<&StructSignature> {
        if def_id.module_id == self.defs.module_id {
            self.signatures.structs.get(&def_id.def_id)
        } else {
            self.program_signatures.structs.get(&def_id)
        }
    }

    fn type_alias_signature(&self, def_id: GlobalDefId) -> Option<&TypeAliasSignature> {
        if def_id.module_id == self.defs.module_id {
            self.signatures.type_aliases.get(&def_id.def_id)
        } else {
            self.program_signatures.type_aliases.get(&def_id)
        }
    }

    fn is_union_def(&self, def_id: GlobalDefId) -> bool {
        if def_id.module_id == self.defs.module_id {
            self.signatures.unions.contains_key(&def_id.def_id)
        } else {
            self.program_signatures.unions.contains_key(&def_id)
        }
    }

    fn is_enum_def(&self, def_id: GlobalDefId) -> bool {
        if def_id.module_id == self.defs.module_id {
            self.signatures.enums.contains_key(&def_id.def_id)
        } else {
            self.program_signatures.enums.contains_key(&def_id)
        }
    }

    fn is_never(&self, ty: nia_ids::InternedTyId) -> bool {
        matches!(
            self.type_store.get(ty),
            Some(TyKind::Primitive(PrimitiveTy::Never))
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn linux_x86_64() -> TargetConfig {
        TargetConfig::parse("x86_64-unknown-linux").expect("maintained target")
    }

    #[test]
    fn windows_arm64_reports_variadic_extern_limitation() {
        let target = TargetConfig::parse("aarch64-pc-windows-msvc").expect("maintained target");
        let (module, errors) = parse_module("extern fun log(value: i32, ...);\n");
        assert!(errors.is_empty(), "{errors:?}");
        let module_id = ModuleIdAllocator::new()
            .expect("create module ID allocator")
            .allocate()
            .expect("allocate module ID");
        let defs = collect_module_defs(module_id, &module).expect("collect definitions");
        let resolved = resolve_module_types(&module, &defs);
        let type_store = TypeStore::new().expect("create type store");
        let lowered = lower_module_types_with_context(
            module_id,
            &module,
            &resolved,
            TypeLoweringContext::empty(&type_store),
        )
        .expect("lower module types");
        let signatures = collect_item_signatures(ItemSignatureInput {
            source: ItemSignatureSource::Module(&module),
            defs: &defs,
            lowered: &lowered,
            type_store: &type_store,
            symbols: None,
        })
        .expect("collect item signatures");
        let checked = check_module_abi(&defs, &type_store, &signatures, target)
            .expect("check Windows ARM64 module ABI");

        assert_eq!(checked.diagnostics.len(), 1, "{:?}", checked.diagnostics);
        assert!(
            checked.diagnostics[0]
                .summary
                .contains("not yet supported on Windows ARM64")
        );
    }

    use nia_defs::collect_module_defs;
    use nia_ids::ModuleIdAllocator;
    use nia_item_signatures::{
        FieldSignature, ItemSignatureInput, ItemSignatureSource, ParamSignature,
        collect_item_signatures,
    };
    use nia_parser::parse_module;
    use nia_symbol::{SymbolId, stable_hash};
    use nia_type_lower::{
        ProgramDefsContext, TypeLoweringContext, lower_module_types_with_context,
    };
    use nia_type_resolve::resolve_module_types;

    trait TestTypeStoreAppend {
        fn test_intern(&self, kind: TyKind) -> nia_ids::InternedTyId;
        fn test_primitive(&self, primitive: PrimitiveTy) -> nia_ids::InternedTyId;
    }

    impl TestTypeStoreAppend for nia_ty::TypeStoreAppend {
        fn test_intern(&self, kind: TyKind) -> nia_ids::InternedTyId {
            self.intern(kind).expect("intern ABI test type")
        }

        fn test_primitive(&self, primitive: PrimitiveTy) -> nia_ids::InternedTyId {
            self.primitive(primitive)
                .expect("intern primitive ABI test type")
        }
    }

    #[test]
    fn rejects_undefined_extern_abi_types() {
        let (module, errors) = parse_module(
            r#"
enum Color: u8 { Red }
struct Pair { x: i32 }
struct Empty {}
extern struct BadExtern { flag: bool }
extern struct ExternEmpty {}

extern fun bad(flag: bool, ch: char, nothing: (), color: Color, xs: [u8; 2], pair: Pair, empty: Empty, extern_empty: ExternEmpty, cb: &fun(i32, ...) never, ...);
extern fun bad_never_return() never;
extern fun bad_variadic_definition(fmt: &u8, ...) {
}
extern static bad_global: bool;
union Bits { i: i32 }
extern fun bad_union(bits: Bits);
extern fun bad_callable_view(callback: &Fun(i32) i32);
extern fun bad_callable_pointee(callback: Fun(i32) i32);
extern fun bad_nia_fn_pointer(callback: &fun(i32) i32);
extern fun bad_tuple(pair: (i32, i32));
"#,
        );
        assert!(errors.is_empty(), "{errors:?}");
        let module_ids = ModuleIdAllocator::new().expect("create module ID allocator");
        let module_id = module_ids.allocate().expect("allocate module ID");
        let defs = collect_module_defs(module_id, &module).expect("collect definitions");
        let resolved = resolve_module_types(&module, &defs);
        let type_store = TypeStore::new().expect("create type store");
        let lowered = lower_module_types_with_context(
            module_id,
            &module,
            &resolved,
            TypeLoweringContext::empty(&type_store),
        )
        .expect("lower module types");
        let signatures = collect_item_signatures(ItemSignatureInput {
            source: ItemSignatureSource::Module(&module),
            defs: &defs,
            lowered: &lowered,
            type_store: &type_store,
            symbols: None,
        })
        .expect("collect item signatures");
        let checked = check_module_abi(&defs, &type_store, &signatures, linux_x86_64())
            .expect("check module ABI");
        for expected in [
            "`bool`",
            "`char`",
            "`never`",
            "enum directly",
            "array by value",
            "normal Nia struct by value",
            "empty struct by value",
            "variadic function pointer",
            "variadic function definition",
            "union by value",
            "nia callable view directly",
            "unsized callable interface directly",
            "extern parameter cannot use `()`",
            "must use a C function pointer",
        ] {
            assert!(
                checked
                    .diagnostics
                    .iter()
                    .any(|diagnostic| diagnostic.summary.contains(expected)),
                "{expected}: {:?}",
                checked.diagnostics
            );
        }
        let bool_diagnostic = checked
            .diagnostics
            .iter()
            .find(|diagnostic| diagnostic.summary.contains("cannot use `bool` directly"))
            .expect("extern bool ABI diagnostic");
        assert!(
            bool_diagnostic
                .notes
                .iter()
                .any(|note| note.contains("does not define Nia's boolean representation"))
        );
        assert!(
            bool_diagnostic
                .help
                .iter()
                .any(|help| help.contains("use an integer type"))
        );
        let tuple_diagnostic = checked
            .diagnostics
            .iter()
            .find(|diagnostic| diagnostic.summary.contains("cannot use tuple by value"))
            .expect("extern tuple ABI diagnostic");
        assert!(
            tuple_diagnostic
                .help
                .iter()
                .any(|help| help.contains("extern struct") && help.contains("pointer"))
        );
    }

    #[test]
    fn allows_fixed_arrays_inside_extern_structs() {
        let (module, errors) = parse_module(
            r#"
extern struct Header {
    tag: u32,
    reserved: [u64; 4],
}

extern fun consume(header: Header);
"#,
        );
        assert!(errors.is_empty(), "{errors:?}");
        let module_ids = ModuleIdAllocator::new().expect("create module ID allocator");
        let module_id = module_ids.allocate().expect("allocate module ID");
        let defs = collect_module_defs(module_id, &module).expect("collect definitions");
        let resolved = resolve_module_types(&module, &defs);
        let type_store = TypeStore::new().expect("create type store");
        let lowered = lower_module_types_with_context(
            module_id,
            &module,
            &resolved,
            TypeLoweringContext::empty(&type_store),
        )
        .expect("lower module types");
        let signatures = collect_item_signatures(ItemSignatureInput {
            source: ItemSignatureSource::Module(&module),
            defs: &defs,
            lowered: &lowered,
            type_store: &type_store,
            symbols: None,
        })
        .expect("collect item signatures");
        let checked = check_module_abi(&defs, &type_store, &signatures, linux_x86_64())
            .expect("check module ABI");
        assert!(checked.diagnostics.is_empty(), "{:?}", checked.diagnostics);
    }

    #[test]
    fn rejects_128_bit_integers_where_the_c_abi_has_none() {
        let (module, errors) = parse_module(
            r#"
extern struct Wide {
    value: u128,
}

extern fun consume(value: i128, wide: Wide) i128;
"#,
        );
        assert!(errors.is_empty(), "{errors:?}");
        let module_ids = ModuleIdAllocator::new().expect("create module ID allocator");
        let module_id = module_ids.allocate().expect("allocate module ID");
        let defs = collect_module_defs(module_id, &module).expect("collect definitions");
        let resolved = resolve_module_types(&module, &defs);
        let type_store = TypeStore::new().expect("create type store");
        let lowered = lower_module_types_with_context(
            module_id,
            &module,
            &resolved,
            TypeLoweringContext::empty(&type_store),
        )
        .expect("lower module types");
        let signatures = collect_item_signatures(ItemSignatureInput {
            source: ItemSignatureSource::Module(&module),
            defs: &defs,
            lowered: &lowered,
            type_store: &type_store,
            symbols: None,
        })
        .expect("collect item signatures");
        let check = |target: &str| {
            let target = TargetConfig::parse(target).expect("maintained target");
            check_module_abi(&defs, &type_store, &signatures, target)
                .expect("check module ABI")
                .diagnostics
        };
        assert!(check("x86_64-unknown-linux").is_empty());
        assert!(check("aarch64-apple-macos").is_empty());
        let rejected = check("x86-unknown-linux");
        // The parameter, the return type, and the struct field.
        assert_eq!(rejected.len(), 3, "{rejected:?}");
        assert!(
            rejected
                .iter()
                .all(|diagnostic| diagnostic.summary.contains("128-bit integer")),
            "{rejected:?}"
        );
    }

    #[test]
    fn rejects_generic_array_lengths_inside_extern_structs() {
        let (module, errors) = parse_module(
            r#"
extern struct Header[N: usize] {
    values: [u8; N],
}
"#,
        );
        assert!(errors.is_empty(), "{errors:?}");
        let module_ids = ModuleIdAllocator::new().expect("create module ID allocator");
        let module_id = module_ids.allocate().expect("allocate module ID");
        let defs = collect_module_defs(module_id, &module).expect("collect definitions");
        let resolved = resolve_module_types(&module, &defs);
        let type_store = TypeStore::new().expect("create type store");
        let lowered = lower_module_types_with_context(
            module_id,
            &module,
            &resolved,
            TypeLoweringContext::empty(&type_store),
        )
        .expect("lower module types");
        let signatures = collect_item_signatures(ItemSignatureInput {
            source: ItemSignatureSource::Module(&module),
            defs: &defs,
            lowered: &lowered,
            type_store: &type_store,
            symbols: None,
        })
        .expect("collect item signatures");
        let checked = check_module_abi(&defs, &type_store, &signatures, linux_x86_64())
            .expect("check module ABI");
        assert!(
            checked
                .diagnostics
                .iter()
                .any(|diagnostic| diagnostic.summary.contains("unresolved array length")),
            "{checked:?}"
        );
    }

    #[test]
    fn checks_fields_of_imported_extern_structs() {
        let (module, errors) = parse_module("extern fun consume(value: Imported);");
        assert!(errors.is_empty(), "{errors:?}");
        let module_ids = ModuleIdAllocator::new().expect("create module ID allocator");
        let module_id = module_ids.allocate().expect("allocate module ID");
        let foreign_module_id = module_ids.allocate().expect("allocate module ID");
        let defs = collect_module_defs(module_id, &module).expect("collect definitions");
        let type_store = TypeStore::new().expect("create type store");
        let append = type_store.append_for_module(module_id);
        let type_name = SymbolId::from_stable_hash(stable_hash("T"));
        let const_name = SymbolId::from_stable_hash(stable_hash("N"));
        let usize_ty = append.test_primitive(PrimitiveTy::Usize);
        let imported_ty = append.test_intern(TyKind::Nominal {
            def_id: GlobalDefId {
                module_id: foreign_module_id,
                def_id: DefId(0),
            },
            args: vec![append.test_primitive(PrimitiveTy::Bool)],
            const_args: vec![nia_ty::ConstGenericArg {
                ty: usize_ty,
                value: nia_ty::ConstGenericValue::Int(nia_ty::IntConst::unsigned(4)),
            }],
        });
        let mut signatures = ItemSignatures {
            functions: HashMap::new(),
            structs: HashMap::new(),
            unions: HashMap::new(),
            traits: HashMap::new(),
            trait_impls: Vec::new(),
            enums: HashMap::new(),
            type_aliases: HashMap::new(),
            globals: HashMap::new(),
            consts: HashMap::new(),
            diagnostics: Vec::new(),
        };
        signatures.functions.insert(
            DefId(0),
            FunctionSignature {
                name: SymbolId::from_stable_hash(stable_hash("consume")),
                generics: Vec::new(),
                generic_params: Vec::new(),
                where_predicates: Vec::new(),
                params: vec![ParamSignature {
                    name: None,
                    receiver: None,
                    ty: imported_ty,
                    span: Span::default(),
                }],
                return_type: append.test_intern(TyKind::Tuple(Vec::new())),
                is_extern: true,
                external_name: None,
                section: None,
                is_const: false,
                is_variadic: false,
                attributes: Vec::new(),
                has_body: false,
                span: Span::default(),
                return_span: Span::default(),
            },
        );
        let mut foreign_structs = HashMap::new();
        foreign_structs.insert(
            GlobalDefId {
                module_id: foreign_module_id,
                def_id: DefId(0),
            },
            StructSignature {
                generics: vec![type_name, const_name],
                generic_params: vec![
                    nia_item_signatures::GenericParamSignature {
                        name: type_name,
                        kind: nia_item_signatures::GenericParamSignatureKind::Type,
                    },
                    nia_item_signatures::GenericParamSignature {
                        name: const_name,
                        kind: nia_item_signatures::GenericParamSignatureKind::Const {
                            ty: usize_ty,
                        },
                    },
                ],
                where_predicates: Vec::new(),
                fields: vec![FieldSignature {
                    def_id: DefId(0),
                    name: SymbolId::from_stable_hash(stable_hash("flag")),
                    ty: append.test_intern(TyKind::Array {
                        elem: append.test_intern(TyKind::GenericParam(type_name)),
                        len: ArrayLenTy::GenericParam(const_name),
                    }),
                    span: Span::default(),
                }],
                is_tuple: false,
                is_extern: true,
                span: Span::default(),
            },
        );
        let empty_unions = HashMap::new();
        let empty_enums = HashMap::new();
        let empty_aliases = HashMap::new();
        let checked = check_module_abi_families_with_program_signatures(
            &defs,
            &type_store,
            ModuleAbiSignatures {
                functions: &signatures.functions,
                structs: &signatures.structs,
                unions: &signatures.unions,
                enums: &signatures.enums,
                type_aliases: &signatures.type_aliases,
                globals: &signatures.globals,
            },
            ProgramAbiSignatures {
                structs: &foreign_structs,
                unions: &empty_unions,
                enums: &empty_enums,
                type_aliases: &empty_aliases,
            },
            linux_x86_64(),
        )
        .expect("check module ABI families");
        assert!(
            checked
                .diagnostics
                .iter()
                .any(|diagnostic| diagnostic.summary.contains("`bool`")),
            "{:?}",
            checked.diagnostics
        );
    }

    #[test]
    fn expands_type_aliases_before_classifying_extern_abi_types() {
        let (module, errors) = parse_module(
            r#"
type Flag = bool;
type Identity[T] = T;
type HeaderAlias = Header;
type Unit = ();

extern struct Header { value: i32 }
extern fun bad_flag(flag: Flag);
extern fun bad_generic(flag: Identity[bool]);
extern fun consume(header: HeaderAlias);
extern fun effect() Unit;
"#,
        );
        assert!(errors.is_empty(), "{errors:?}");
        let module_ids = ModuleIdAllocator::new().expect("create module ID allocator");
        let module_id = module_ids.allocate().expect("allocate module ID");
        let defs = collect_module_defs(module_id, &module).expect("collect definitions");
        let resolved = resolve_module_types(&module, &defs);
        let type_store = TypeStore::new().expect("create type store");
        let lowered = lower_module_types_with_context(
            module_id,
            &module,
            &resolved,
            TypeLoweringContext::empty(&type_store),
        )
        .expect("lower module types");
        let signatures = collect_item_signatures(ItemSignatureInput {
            source: ItemSignatureSource::Module(&module),
            defs: &defs,
            lowered: &lowered,
            type_store: &type_store,
            symbols: None,
        })
        .expect("collect item signatures");
        let checked = check_module_abi(&defs, &type_store, &signatures, linux_x86_64())
            .expect("check module ABI");

        assert_eq!(
            checked
                .diagnostics
                .iter()
                .filter(|diagnostic| diagnostic.summary.contains("cannot use `bool` directly"))
                .count(),
            2,
            "{:?}",
            checked.diagnostics
        );
        assert_eq!(checked.diagnostics.len(), 2, "{:?}", checked.diagnostics);
    }

    #[test]
    fn expands_const_generic_aliases_before_classifying_extern_struct_fields() {
        let (module, errors) = parse_module(
            r#"
type Repeat[T, N: usize] = [T; N];
extern struct Header { values: Repeat[bool, 4] }
"#,
        );
        assert!(errors.is_empty(), "{errors:?}");
        let module_ids = ModuleIdAllocator::new().expect("create module ID allocator");
        let module_id = module_ids.allocate().expect("allocate module ID");
        let defs = collect_module_defs(module_id, &module).expect("collect definitions");
        let resolved = resolve_module_types(&module, &defs);
        let type_store = TypeStore::new().expect("create type store");
        let program_defs =
            |requested| (requested == module_id).then(|| std::sync::Arc::new(defs.clone()));
        let lowered = lower_module_types_with_context(
            module_id,
            &module,
            &resolved,
            TypeLoweringContext::from_program_defs(
                &type_store,
                ProgramDefsContext {
                    defs: Some(&program_defs),
                },
            ),
        )
        .expect("lower module types");
        let signatures = collect_item_signatures(ItemSignatureInput {
            source: ItemSignatureSource::Module(&module),
            defs: &defs,
            lowered: &lowered,
            type_store: &type_store,
            symbols: None,
        })
        .expect("collect item signatures");
        let checked = check_module_abi(&defs, &type_store, &signatures, linux_x86_64())
            .expect("check module ABI");

        assert!(
            checked
                .diagnostics
                .iter()
                .any(|diagnostic| diagnostic.summary.contains("cannot use `bool` directly")),
            "{:?}",
            checked.diagnostics
        );
        assert!(
            checked
                .diagnostics
                .iter()
                .all(|diagnostic| !diagnostic.summary.contains("invalid type alias arguments")),
            "{:?}",
            checked.diagnostics
        );
    }

    #[test]
    fn allows_unit_returns_and_rejects_tuple_values_at_c_boundaries() {
        let (module, errors) = parse_module(
            r#"
extern fun effect();
extern fun bad_param(value: (i32, bool));
extern fun bad_return() (i32, bool);
"#,
        );
        assert!(errors.is_empty(), "{errors:?}");
        let module_ids = ModuleIdAllocator::new().expect("create module ID allocator");
        let module_id = module_ids.allocate().expect("allocate module ID");
        let defs = collect_module_defs(module_id, &module).expect("collect definitions");
        let resolved = resolve_module_types(&module, &defs);
        let type_store = TypeStore::new().expect("create type store");
        let lowered = lower_module_types_with_context(
            module_id,
            &module,
            &resolved,
            TypeLoweringContext::empty(&type_store),
        )
        .expect("lower module types");
        let signatures = collect_item_signatures(ItemSignatureInput {
            source: ItemSignatureSource::Module(&module),
            defs: &defs,
            lowered: &lowered,
            type_store: &type_store,
            symbols: None,
        })
        .expect("collect item signatures");
        let checked = check_module_abi(&defs, &type_store, &signatures, linux_x86_64())
            .expect("check module ABI");
        assert_eq!(
            checked
                .diagnostics
                .iter()
                .filter(|diagnostic| diagnostic.summary.contains("cannot use tuple by value"))
                .count(),
            2,
            "{:?}",
            checked.diagnostics
        );
    }

    #[test]
    fn nia_signature_is_structured_and_omits_zst_values() {
        use nia_ids::ModuleIdAllocator;
        use nia_ty::PrimitiveTy;

        let store = TypeStore::new().expect("create type store");
        let module = ModuleIdAllocator::new()
            .expect("create module ID allocator")
            .allocate()
            .expect("allocate module ID");
        let append = store.append_for_module(module);
        let unit = append.test_intern(TyKind::Tuple(Vec::new()));
        let i32_ty = append.test_primitive(PrimitiveTy::I32);
        let signature = classify_nia_signature(
            &store,
            linux_x86_64(),
            [unit, i32_ty],
            unit,
            true,
            |ty| match store.get(ty) {
                Some(kind) if kind.is_unit() => Some(TypeLayout { size: 0, align: 1 }),
                _ => Some(TypeLayout { size: 4, align: 4 }),
            },
            |_, _| false,
        );
        assert_eq!(signature.parameters[0], AbiParam::IgnoreZst);
        assert!(matches!(signature.parameters[1], AbiParam::Direct { ty } if ty == i32_ty));
        assert_eq!(signature.return_mode, AbiReturn::IgnoreZst);
        assert_eq!(
            signature.hidden_parameters,
            vec![AbiHiddenParam::CallerLocation {
                position: AbiHiddenParamPosition::Suffix
            }]
        );
    }

    #[test]
    fn nia_vectors_use_only_the_architecture_baseline_calling_convention() {
        let store = TypeStore::new().expect("create type store");
        let module = nia_ids::ModuleIdAllocator::new()
            .expect("create module ID allocator")
            .allocate()
            .expect("allocate module ID");
        let append = store.append_for_module(module);
        for target in nia_target::SUPPORTED_TARGETS {
            let data = TargetDataLayout::for_target(target);
            for lanes in [2, 4, 8, 16, 32, 64] {
                let ty = append.test_intern(TyKind::Vector {
                    elem: PrimitiveTy::U8,
                    lanes,
                });
                let layout =
                    nia_layout::vector_layout(PrimitiveTy::U8, lanes, data).expect("vector layout");
                let signature = classify_nia_signature(
                    &store,
                    target,
                    [ty],
                    ty,
                    true,
                    |_| Some(layout.clone()),
                    |_, _| false,
                );
                let direct = target.arch() != Arch::X86 && lanes <= 16;
                assert_eq!(
                    signature.parameters,
                    vec![if direct {
                        AbiParam::Direct { ty }
                    } else {
                        AbiParam::Indirect {
                            ty,
                            align: layout.align,
                        }
                    }],
                    "{target} u8x{lanes}"
                );
                assert_eq!(
                    signature.return_mode,
                    if direct {
                        AbiReturn::Direct { ty }
                    } else {
                        AbiReturn::SRet {
                            ty,
                            align: layout.align,
                        }
                    },
                    "{target} u8x{lanes}"
                );
                assert_eq!(
                    signature.parameters[0],
                    classify_nia_param(&store, target, ty, |_| Some(layout.clone()), |_, _| false,)
                );
                assert_eq!(
                    signature.return_mode,
                    classify_nia_return(&store, target, ty, |_| Some(layout.clone()), |_, _| false,)
                );
                assert_eq!(
                    signature.hidden_parameters.len(),
                    if direct { 1 } else { 2 }
                );
                assert!(matches!(
                    signature.hidden_parameters.last(),
                    Some(AbiHiddenParam::CallerLocation { .. })
                ));
            }
        }
    }

    #[test]
    fn nia_signature_classifies_aggregate_returns_as_sret_with_layout_alignment() {
        use nia_ids::{DefId, GlobalDefId, ModuleIdAllocator};

        let store = TypeStore::new().expect("create type store");
        let module = ModuleIdAllocator::new()
            .expect("create module ID allocator")
            .allocate()
            .expect("allocate module ID");
        let append = store.append_for_module(module);
        let aggregate =
            append.test_intern(TyKind::Tuple(vec![append.test_primitive(PrimitiveTy::I64)]));
        let signature = classify_nia_signature(
            &store,
            linux_x86_64(),
            [],
            aggregate,
            false,
            |_| Some(TypeLayout { size: 8, align: 8 }),
            |def_id: GlobalDefId, _| {
                def_id
                    == GlobalDefId {
                        module_id: module,
                        def_id: DefId(1),
                    }
            },
        );
        assert_eq!(
            signature.return_mode,
            AbiReturn::SRet {
                ty: aggregate,
                align: 8
            }
        );
        assert_eq!(
            signature.hidden_parameters,
            vec![AbiHiddenParam::SRet {
                align: 8,
                position: AbiHiddenParamPosition::Prefix
            }]
        );
    }
}
