// SPDX-License-Identifier: GPL-3.0-or-later
mod c_abi;
mod cpu_features;
mod declarations;
mod static_init;
mod trait_objects;
mod types;

pub(crate) use trait_objects::{
    checked_vtable_array_len, checked_vtable_index, checked_vtable_slot_array_len,
};

pub(crate) use c_abi::CParam;
pub(crate) use types::{AbiParam, AbiReturn, ValueRepr};

use std::{cell::RefCell, collections::HashMap};

use crate::declaration_membership::CodegenDeclarationMembership;
use crate::function_codegen::{FunctionCodegen, FunctionCodegenInput};
use crate::program_index::ProgramIndex;
use crate::time_codegen_module_stage;
use nia_backend_ir::{
    BackendClosureEntryKey, BackendClosureEntryOwner, BackendFunction, BackendModule, BackendParam,
    CodegenPartition,
};
use nia_diagnostic::Diagnostic;
use nia_function_ir::{FunctionInstanceKey, PromotedAllocationId};
use nia_ids::{GlobalDefId, InternedTyId, ModuleId};
use nia_layout::{TypeLayout, array_layout, range_layout, sequential_layout, tagged_union_layout};
use nia_llvm::{
    Context, LlvmError,
    module::Linkage,
    pipeline::{PipelineLevel, emit_full_lto_bitcode, emit_thin_lto_bitcode, optimize_module},
    target::TargetMachine,
    types::{FunctionType, StructType},
    values::{BasicValueEnum, FunctionValue, GlobalValue, PointerValue},
};
use nia_mangle::{
    MangleModuleId, MangleResolvers, MangleSymbolKind, mangle_definition_symbol_canonical,
    mangle_derived_symbol_canonical, mangle_symbol_id, mangle_type_with,
};
use nia_query::{FingerprintDomain, QueryFingerprintBuilder};
use nia_source::SourceLocation;
use nia_span::Span;
use nia_symbol::SymbolId;
use nia_ty::{ConstGenericArg, PrimitiveTy, TyKind};

type InstanceKey = (GlobalDefId, Vec<InternedTyId>, Vec<ConstGenericArg>);
/// A constructor helper is an ABI for one concrete enum instance, not for the
/// source variant alone.
type EnumConstructorKey = (GlobalDefId, InternedTyId);
type AggregateInstanceArgs = (Vec<InternedTyId>, Vec<ConstGenericArg>);
type AggregateInstanceMap<T> = HashMap<GlobalDefId, HashMap<AggregateInstanceArgs, T>>;
type AggregateInstancesByDef<T> =
    HashMap<GlobalDefId, Vec<(Vec<InternedTyId>, Vec<ConstGenericArg>, T)>>;
type FunctionInstanceArgs = (
    Option<InternedTyId>,
    Vec<InternedTyId>,
    Vec<ConstGenericArg>,
);
type FunctionInstanceMap<'ctx> =
    HashMap<(GlobalDefId, ModuleId), HashMap<FunctionInstanceArgs, FunctionValue<'ctx>>>;
type FunctionInstancesByDef<'ctx> = HashMap<
    GlobalDefId,
    Vec<(
        ModuleId,
        Option<InternedTyId>,
        Vec<InternedTyId>,
        Vec<ConstGenericArg>,
        FunctionValue<'ctx>,
    )>,
>;
type GlobalInstanceKey = (
    GlobalDefId,
    ModuleId,
    Vec<InternedTyId>,
    Vec<ConstGenericArg>,
);
type InstanceTypeLookup<'ctx> = RefCell<HashMap<InstanceKey, Option<StructType<'ctx>>>>;
type FunctionInstanceLookup<'ctx> =
    RefCell<HashMap<FunctionInstanceKey, Option<FunctionValue<'ctx>>>>;
type AggregateLayoutLookup = RefCell<HashMap<InstanceKey, Option<Vec<InternedTyId>>>>;
type TraitObjectAdapterKey = (
    InternedTyId,
    GlobalDefId,
    ModuleId,
    Option<InternedTyId>,
    Vec<InternedTyId>,
    Vec<ConstGenericArg>,
);
type PromotedAllocationKey = (PromotedAllocationId, Option<FunctionInstanceKey>);
type PromotedAllocationEntry<'ctx> = (InternedTyId, BasicValueEnum<'ctx>);

const SOURCE_FILE_GLOBAL_DOMAIN: FingerprintDomain =
    FingerprintDomain::new("nia.llvm.source-file-global");
const SOURCE_LOCATION_GLOBAL_DOMAIN: FingerprintDomain =
    FingerprintDomain::new("nia.llvm.source-location-global");
const PACKAGE_GLOBAL_DOMAIN: FingerprintDomain =
    FingerprintDomain::new("nia.llvm.package-global");

fn source_global_symbol(
    name: &str,
    domain: FingerprintDomain,
    write: impl FnOnce(&mut QueryFingerprintBuilder),
) -> nia_ice::IceResult<String> {
    let mut fingerprint = QueryFingerprintBuilder::new(domain);
    write(&mut fingerprint);
    let [first, second] = fingerprint.finish().parts();
    mangle_derived_symbol_canonical(
        nia_mangle::COMPILER_GENERATED_PACKAGE_IDENTITY,
        MangleModuleId::from_normalized_source_path("nia:source-metadata"),
        format!("fingerprint:{first:016x}{second:016x}"),
        name,
        MangleSymbolKind::Global,
        std::iter::empty(),
    )
}

struct FunctionSignature<P> {
    param_tys: P,
    return_type: InternedTyId,
    is_extern: bool,
    is_variadic: bool,
    tracks_caller: bool,
    span: Span,
}

pub(super) enum PromotedAllocationInitializer<'ctx> {
    Native(BasicValueEnum<'ctx>),
    // Byte-exact storage may differ from the nominal pointee type under opaque pointers.
    ArtifactStorage(BasicValueEnum<'ctx>),
}

pub(super) struct ModuleCodegen<'ctx, 'a> {
    pub(super) context: &'ctx Context,
    pub(super) source: &'a BackendModule,
    pub(super) partition: &'a CodegenPartition,
    pub(super) declarations: &'a CodegenDeclarationMembership,
    pub(super) program: &'a ProgramIndex,
    pub(super) module: nia_llvm::module::Module<'ctx>,
    pub(super) structs: HashMap<GlobalDefId, StructType<'ctx>>,
    pub(super) unions: HashMap<GlobalDefId, StructType<'ctx>>,
    pub(super) struct_instances: AggregateInstanceMap<StructType<'ctx>>,
    pub(super) struct_instances_by_def: AggregateInstancesByDef<StructType<'ctx>>,
    pub(super) union_instances: AggregateInstanceMap<StructType<'ctx>>,
    pub(super) union_instances_by_def: AggregateInstancesByDef<StructType<'ctx>>,
    struct_instance_type_lookups: InstanceTypeLookup<'ctx>,
    union_instance_type_lookups: InstanceTypeLookup<'ctx>,
    pub(super) functions: HashMap<GlobalDefId, FunctionValue<'ctx>>,
    /// Feature-specific `@[inlineAlways]` functions and their features.
    feature_inline_functions: HashMap<FunctionValue<'ctx>, nia_target::CpuFeatures>,
    cpu_identity: nia_llvm::target::TargetMachineIdentity,
    build_cpu_features: nia_target::CpuFeatures,
    pub(super) function_instances: FunctionInstanceMap<'ctx>,
    pub(super) function_instances_by_def: FunctionInstancesByDef<'ctx>,
    function_instance_value_lookups: FunctionInstanceLookup<'ctx>,
    pub(super) closure_entries: RefCell<HashMap<BackendClosureEntryKey, FunctionValue<'ctx>>>,
    closure_function_pointer_adapters:
        RefCell<HashMap<BackendClosureEntryKey, FunctionValue<'ctx>>>,
    function_pointer_callable_adapters: RefCell<HashMap<InternedTyId, FunctionValue<'ctx>>>,
    enum_constructor_functions: RefCell<HashMap<EnumConstructorKey, FunctionValue<'ctx>>>,
    pub(super) globals: HashMap<GlobalDefId, GlobalValue<'ctx>>,
    pub(super) global_instances: HashMap<GlobalInstanceKey, GlobalValue<'ctx>>,
    promoted_allocations: RefCell<HashMap<PromotedAllocationKey, PromotedAllocationEntry<'ctx>>>,
    source_files: RefCell<HashMap<String, GlobalValue<'ctx>>>,
    source_locations: RefCell<HashMap<SourceLocation, GlobalValue<'ctx>>>,
    layouts: RefCell<HashMap<InternedTyId, Option<TypeLayout>>>,
    same_type_cache: RefCell<HashMap<(InternedTyId, InternedTyId), bool>>,
    mangled_types: RefCell<HashMap<InternedTyId, String>>,
    struct_layout_lookups: AggregateLayoutLookup,
    union_layout_lookups: AggregateLayoutLookup,
    pub(super) trait_object_vtables: HashMap<(InternedTyId, InternedTyId), GlobalValue<'ctx>>,
    trait_object_vtable_lookups:
        RefCell<HashMap<(InternedTyId, InternedTyId), Option<GlobalValue<'ctx>>>>,
    trait_object_adapters: RefCell<HashMap<TraitObjectAdapterKey, FunctionValue<'ctx>>>,
    timings: nia_timing::TimingMode,
    // Artifact target; inline assembly syntax depends on its architecture.
    pub(super) target: nia_target::TargetConfig,
}

impl<'ctx, 'a> ModuleCodegen<'ctx, 'a> {
    pub(super) fn new(
        context: &'ctx Context,
        source: &'a BackendModule,
        partition: &'a CodegenPartition,
        declarations: &'a CodegenDeclarationMembership,
        program: &'a ProgramIndex,
        options: crate::output::LlvmCodegenOptions,
    ) -> Result<Self, Diagnostic> {
        declarations.validate_dependencies(partition, program)?;
        let cpu_identity = options
            .target_machine_identity()
            .map_err(Self::diagnostic_from_llvm_error)?;
        let build_cpu_features = nia_target::CpuFeatures::for_level(options.target, options.cpu)
            .unwrap_or_else(|| {
                nia_target::CpuFeatures::from_llvm_features(options.target, &cpu_identity.features)
            });
        let module = context
            .create_module(&source.name)
            .map_err(Self::diagnostic_from_llvm_error)?;
        // Any unit may call the support routines, so each object carries the
        // directives that let it find them.
        crate::compiler_builtins::add_fallback_directives(&module, options.target);
        Ok(Self {
            context,
            source,
            partition,
            declarations,
            program,
            module,
            structs: HashMap::new(),
            unions: HashMap::new(),
            struct_instances: HashMap::new(),
            struct_instances_by_def: HashMap::new(),
            union_instances: HashMap::new(),
            union_instances_by_def: HashMap::new(),
            struct_instance_type_lookups: RefCell::new(HashMap::new()),
            union_instance_type_lookups: RefCell::new(HashMap::new()),
            functions: HashMap::new(),
            feature_inline_functions: HashMap::new(),
            cpu_identity,
            build_cpu_features,
            function_instances: HashMap::new(),
            function_instances_by_def: HashMap::new(),
            function_instance_value_lookups: RefCell::new(HashMap::new()),
            closure_entries: RefCell::new(HashMap::new()),
            closure_function_pointer_adapters: RefCell::new(HashMap::new()),
            function_pointer_callable_adapters: RefCell::new(HashMap::new()),
            enum_constructor_functions: RefCell::new(HashMap::new()),
            globals: HashMap::new(),
            global_instances: HashMap::new(),
            promoted_allocations: RefCell::new(HashMap::new()),
            source_files: RefCell::new(HashMap::new()),
            source_locations: RefCell::new(HashMap::new()),
            layouts: RefCell::new(HashMap::new()),
            same_type_cache: RefCell::new(HashMap::new()),
            mangled_types: RefCell::new(HashMap::new()),
            struct_layout_lookups: RefCell::new(HashMap::new()),
            union_layout_lookups: RefCell::new(HashMap::new()),
            trait_object_vtables: HashMap::new(),
            trait_object_vtable_lookups: RefCell::new(HashMap::new()),
            trait_object_adapters: RefCell::new(HashMap::new()),
            timings: options.timings,
            target: options.target,
        })
    }

    /// A read-only image of the constant `value`, which code copies into
    /// fresh storage, as C compilers do for `char buf[] = "..."`. The image
    /// belongs to this module and has no address identity: a copy, not the
    /// image, is the value's storage.
    pub(crate) fn constant_image(
        &self,
        value: BasicValueEnum<'ctx>,
        align: u64,
        span: Span,
    ) -> Result<PointerValue<'ctx>, Diagnostic> {
        let ty = value.get_type().map_err(Self::diagnostic_from_llvm_error)?;
        let global = self
            .module
            .add_global(ty, None, "const.image")
            .map_err(Self::diagnostic_from_llvm_error)?;
        global.set_linkage(Linkage::Private);
        global.set_unnamed_addr();
        global.set_constant(true);
        let align = u32::try_from(align)
            .map_err(|_| self.error(span, "constant alignment is too large"))?;
        global
            .set_alignment(align)
            .map_err(Self::diagnostic_from_llvm_error)?;
        global
            .set_initializer(&value)
            .map_err(Self::diagnostic_from_llvm_error)?;
        Ok(global.as_pointer_value())
    }

    pub(super) fn materialize_source_location(
        &self,
        location: &SourceLocation,
        span: Span,
    ) -> Result<PointerValue<'ctx>, Diagnostic> {
        if let Some(global) = self.source_locations.borrow().get(location).copied() {
            return Ok(global.as_pointer_value());
        }

        let file_global =
            if let Some(global) = self.source_files.borrow().get(&location.file).copied() {
                global
            } else {
                let initializer = self
                    .context
                    .const_string(location.file.as_bytes(), true)
                    .map_err(Self::diagnostic_from_llvm_error)?;
                let initializer_value: BasicValueEnum<'ctx> = initializer.into();
                let file_ty = initializer_value
                    .get_type()
                    .map_err(Self::diagnostic_from_llvm_error)?;
                let symbol =
                    source_global_symbol("source_file", SOURCE_FILE_GLOBAL_DOMAIN, |fingerprint| {
                        fingerprint.write_str(&location.file)
                    })
                    .map_err(Diagnostic::from)?;
                let global = self
                    .module
                    .add_global(file_ty, None, &symbol)
                    .map_err(Self::diagnostic_from_llvm_error)?;
                // Caller-location constants are owned by this LLVM module.
                // The value is passed across function boundaries as an
                // ordinary pointer; it does not need a link-time identity.
                // Giving each object a private definition also avoids COFF's
                // duplicate weak-data symbol behavior when several modules
                // contain the same logical source path.
                // Internal linkage keeps default visibility: hidden local
                // data is a private-extern symbol on Mach-O, which collides
                // between objects that name the same source file.
                global.set_linkage(Linkage::Internal);
                global.set_constant(true);
                global
                    .set_initializer(&initializer)
                    .map_err(Self::diagnostic_from_llvm_error)?;
                self.source_files
                    .borrow_mut()
                    .insert(location.file.clone(), global);
                global
            };

        let usize_ty = self.usize_llvm_type(span)?;
        let file_len = u64::try_from(location.file.len())
            .map_err(|_| self.error(span, "source identity is too long for LLVM"))?;
        let file_slice = self
            .slice_type(span)?
            .const_named_struct(&[
                file_global.as_pointer_value().into(),
                usize_ty.const_int(file_len, false)?.into(),
            ])
            .map_err(Self::diagnostic_from_llvm_error)?;
        let u32_ty = self.context.i32_type();
        let location_ty = self
            .context
            .struct_type(
                &[self.slice_type(span)?.into(), u32_ty.into(), u32_ty.into()],
                false,
            )
            .map_err(Self::diagnostic_from_llvm_error)?;
        let initializer = location_ty
            .const_named_struct(&[
                file_slice.into(),
                u32_ty.const_int(u64::from(location.line), false)?.into(),
                u32_ty.const_int(u64::from(location.column), false)?.into(),
            ])
            .map_err(Self::diagnostic_from_llvm_error)?;
        let symbol = source_global_symbol(
            "source_location",
            SOURCE_LOCATION_GLOBAL_DOMAIN,
            |fingerprint| {
                fingerprint.write_str(&location.file);
                fingerprint.write_u64(u64::from(location.line));
                fingerprint.write_u64(u64::from(location.column));
            },
        )
        .map_err(Diagnostic::from)?;
        let global = self
            .module
            .add_global(location_ty.into(), None, &symbol)
            .map_err(Self::diagnostic_from_llvm_error)?;
        // Each module owns its caller-location records. Their addresses are
        // runtime values, not symbols that should be coalesced by the linker.
        global.set_linkage(Linkage::Internal);
        global.set_constant(true);
        global
            .set_initializer(&initializer)
            .map_err(Self::diagnostic_from_llvm_error)?;
        self.source_locations
            .borrow_mut()
            .insert(location.clone(), global);
        Ok(global.as_pointer_value())
    }

    /// Materializes a `Package { namespace: &[u8], name: &[u8], version: &[u8] }`
    /// constant for `std::package::currentPackage()`.
    pub(super) fn materialize_current_package(
        &self,
        namespace: &str,
        name: &str,
        version: &str,
        span: Span,
    ) -> Result<PointerValue<'ctx>, Diagnostic> {
        let make_str_global = |text: &str| -> Result<GlobalValue<'ctx>, Diagnostic> {
            let initializer = self
                .context
                .const_string(text.as_bytes(), true)
                .map_err(Self::diagnostic_from_llvm_error)?;
            let initializer_value: BasicValueEnum<'ctx> = initializer.into();
            let str_ty = initializer_value
                .get_type()
                .map_err(Self::diagnostic_from_llvm_error)?;
            let symbol = source_global_symbol(
                "package_str",
                PACKAGE_GLOBAL_DOMAIN,
                |fingerprint| fingerprint.write_str(text),
            )
            .map_err(Diagnostic::from)?;
            let global = self
                .module
                .add_global(str_ty, None, &symbol)
                .map_err(Self::diagnostic_from_llvm_error)?;
            global.set_linkage(Linkage::Internal);
            global.set_constant(true);
            global
                .set_initializer(&initializer)
                .map_err(Self::diagnostic_from_llvm_error)?;
            Ok(global)
        };

        let usize_ty = self.usize_llvm_type(span)?;
        let slice_ty = self.slice_type(span)?;

        let make_slice = |text: &str| -> Result<BasicValueEnum<'ctx>, Diagnostic> {
            let global = make_str_global(text)?;
            let len = u64::try_from(text.len())
                .map_err(|_| self.error(span, "package string is too long for LLVM"))?;
            Ok(slice_ty
                .const_named_struct(&[
                    global.as_pointer_value().into(),
                    usize_ty.const_int(len, false)?.into(),
                ])
                .map_err(Self::diagnostic_from_llvm_error)?
                .into())
        };

        let ns_slice = make_slice(namespace)?;
        let name_slice = make_slice(name)?;
        let ver_slice = make_slice(version)?;

        let pkg_ty = self
            .context
            .struct_type(
                &[slice_ty.into(), slice_ty.into(), slice_ty.into()],
                false,
            )
            .map_err(Self::diagnostic_from_llvm_error)?;
        let initializer = pkg_ty
            .const_named_struct(&[ns_slice, name_slice, ver_slice])
            .map_err(Self::diagnostic_from_llvm_error)?;
        let symbol = source_global_symbol("package", PACKAGE_GLOBAL_DOMAIN, |fp| {
            fp.write_str(namespace);
            fp.write_str(name);
            fp.write_str(version);
        })
        .map_err(Diagnostic::from)?;
        let global = self
            .module
            .add_global(pkg_ty.into(), None, &symbol)
            .map_err(Self::diagnostic_from_llvm_error)?;
        global.set_linkage(Linkage::Internal);
        global.set_constant(true);
        global
            .set_initializer(&initializer)
            .map_err(Self::diagnostic_from_llvm_error)?;
        Ok(global.as_pointer_value())
    }

    pub(super) fn emit_ir(&mut self) -> Result<String, Diagnostic> {
        time_codegen_module_stage(self.timings, "emit_module", &self.source.name, || {
            self.emit_module()
        })?;
        time_codegen_module_stage(self.timings, "ir_string", &self.source.name, || {
            self.module
                .ir_string()
                .map_err(Self::diagnostic_from_llvm_error)
        })
    }

    pub(super) fn materialize_promoted_allocation(
        &self,
        owner: &BackendClosureEntryOwner,
        allocation: PromotedAllocationId,
        pointee_ty: InternedTyId,
        initializer: PromotedAllocationInitializer<'ctx>,
        span: Span,
    ) -> Result<PointerValue<'ctx>, Diagnostic> {
        let instance_scope = self.promoted_allocation_instance_scope(owner, allocation, span)?;
        let key = (
            allocation,
            instance_scope.as_ref().map(|(key, _)| key.clone()),
        );
        let symbol = self.promoted_allocation_symbol(
            allocation,
            instance_scope.as_ref().map(|(_, symbol)| symbol.as_str()),
        )?;
        let layout = self.layout_of(pointee_ty);
        let existing = self.promoted_allocations.borrow().get(&key).copied();
        if let Some((existing_ty, _)) = existing
            && !self.same_type(existing_ty, pointee_ty)
        {
            return Err(self.error(
                span,
                "promoted allocation identity was reused with a different pointee type",
            ));
        }

        let pointee_llvm_ty = self.llvm_basic_type(pointee_ty, span)?;
        let (value, storage_ty) = if layout.as_ref().is_some_and(|layout| layout.size == 0) {
            // A semantic allocation still needs a distinct runtime address when its pointee is a ZST.
            let byte_ty = self.context.i8_type();
            let storage_ty = self
                .context
                .struct_type(&[byte_ty.into()], true)
                .map_err(Self::diagnostic_from_llvm_error)?;
            (
                storage_ty
                    .const_named_struct(&[byte_ty
                        .const_zero()
                        .map_err(Self::diagnostic_from_llvm_error)?
                        .into()])
                    .map_err(Self::diagnostic_from_llvm_error)?
                    .into(),
                storage_ty.into(),
            )
        } else {
            match initializer {
                PromotedAllocationInitializer::Native(value) => (value, pointee_llvm_ty),
                PromotedAllocationInitializer::ArtifactStorage(value) => {
                    let storage_ty = value.get_type().map_err(|error| {
                        self.error(
                            span,
                            format!("failed to inspect promoted allocation storage: {error:?}"),
                        )
                    })?;
                    let storage_struct = storage_ty.into_struct_type().map_err(|_| {
                        self.error(span, "promoted allocation storage is not a packed struct")
                    })?;
                    if !storage_struct.is_packed() {
                        return Err(
                            self.error(span, "promoted allocation storage is not a packed struct")
                        );
                    }
                    (value, storage_ty)
                }
            }
        };
        let value_ty = value.get_type().map_err(|error| {
            self.error(
                span,
                format!("failed to inspect promoted allocation value: {error:?}"),
            )
        })?;
        if value_ty != storage_ty {
            return Err(self.error(
                span,
                "promoted allocation initializer has the wrong LLVM type",
            ));
        }
        if let Some((_, existing_value)) = existing {
            if existing_value != value {
                return Err(Diagnostic::internal_error_at(
                    nia_diagnostic::codes::INVALID_BACKEND_IR,
                    span,
                    "promoted allocation identity was reused with a different initializer",
                ));
            }
            return self
                .module
                .get_global(&symbol)
                .map_err(Self::diagnostic_from_llvm_error)?
                .map(|global| global.as_pointer_value())
                .ok_or_else(|| self.error(span, "promoted allocation registry lost its global"));
        }
        let global = self
            .module
            .add_global(storage_ty, None, &symbol)
            .map_err(Self::diagnostic_from_llvm_error)?;
        global.set_linkage(Linkage::LinkOnceOdr);
        declarations::hide_compiler_symbol(global);
        global.set_constant(true);
        if let Some(layout) = layout {
            let align = u32::try_from(layout.align)
                .map_err(|_| self.error(span, "promoted allocation alignment is too large"))?;
            global
                .set_alignment(align)
                .map_err(Self::diagnostic_from_llvm_error)?;
        }
        global
            .set_initializer(&value)
            .map_err(Self::diagnostic_from_llvm_error)?;
        self.promoted_allocations
            .borrow_mut()
            .insert(key, (pointee_ty, value));
        Ok(global.as_pointer_value())
    }

    fn promoted_allocation_instance_scope(
        &self,
        owner: &BackendClosureEntryOwner,
        allocation: PromotedAllocationId,
        span: Span,
    ) -> Result<Option<(FunctionInstanceKey, String)>, Diagnostic> {
        let BackendClosureEntryOwner::FunctionInstance(owner) = owner else {
            return Ok(None);
        };
        let template = self.program.function(owner.def_id).ok_or_else(|| {
            self.error(
                span,
                "promoted allocation references a missing function template owner",
            )
        })?;
        let origin = allocation.span();
        if allocation.module_id() != owner.def_id.module_id
            || origin.start < template.span.start
            || origin.end > template.span.end
        {
            return Ok(None);
        }
        let instance = self
            .program
            .function_instance(
                owner.def_id,
                owner.arg_module_id,
                owner.self_arg,
                &owner.args,
                &owner.const_args,
            )
            .ok_or_else(|| {
                self.error(
                    span,
                    "promoted allocation references a missing function instance owner",
                )
            })?;
        Ok(Some((owner.clone(), instance.symbol.clone())))
    }

    fn promoted_allocation_symbol(
        &self,
        allocation: PromotedAllocationId,
        instance_symbol: Option<&str>,
    ) -> Result<String, Diagnostic> {
        let module = self.mangle_module_id(allocation.module_id());
        let span = allocation.span();
        mangle_derived_symbol_canonical(
            self.symbol_package_identity(allocation.module_id(), span)?,
            module,
            format!("promoted:{}:{}", span.start, span.end),
            "promoted_allocation",
            MangleSymbolKind::Global,
            instance_symbol.into_iter().map(ToOwned::to_owned),
        )
        .map_err(Diagnostic::from)
    }

    fn verify_aggregate_bodies_for(&self, target: &TargetMachine) -> Result<(), Diagnostic> {
        let data = target
            .target_data()
            .map_err(Self::diagnostic_from_llvm_error)?;
        self.verify_aggregate_bodies(&data)
    }

    pub(super) fn emit_object(
        &mut self,
        target: &TargetMachine,
        level: PipelineLevel,
    ) -> Result<Vec<u8>, Diagnostic> {
        time_codegen_module_stage(self.timings, "emit_module", &self.source.name, || {
            self.emit_module()
        })?;
        self.verify_aggregate_bodies_for(target)?;
        time_codegen_module_stage(self.timings, "optimize_module", &self.source.name, || {
            optimize_module(&self.module, target, level).map_err(Self::diagnostic_from_llvm_error)
        })?;
        self.verify_inline_always_calls()?;
        time_codegen_module_stage(self.timings, "emit_object", &self.source.name, || {
            target
                .emit_object(&self.module)
                .map_err(Self::diagnostic_from_llvm_error)
        })
    }

    pub(super) fn emit_lto_bitcode(
        &mut self,
        target: &TargetMachine,
        module_identifier: &str,
        level: PipelineLevel,
        pre_link: crate::LtoMode,
    ) -> Result<Vec<u8>, Diagnostic> {
        time_codegen_module_stage(self.timings, "emit_module", &self.source.name, || {
            self.emit_module()
        })?;
        self.verify_aggregate_bodies_for(target)?;
        self.module.set_identifier(module_identifier);
        let stage = match pre_link {
            crate::LtoMode::Thin => "thin_lto_prelink",
            crate::LtoMode::Full => "full_lto_prelink",
        };
        let bitcode = time_codegen_module_stage(self.timings, stage, &self.source.name, || {
            match pre_link {
                crate::LtoMode::Thin => emit_thin_lto_bitcode(&self.module, target, level),
                crate::LtoMode::Full => emit_full_lto_bitcode(&self.module, target, level),
            }
            .map_err(Self::diagnostic_from_llvm_error)
        })?;
        self.verify_inline_always_calls()?;
        Ok(bitcode)
    }

    /// `@[inlineAlways]` promises that no direct call to the function
    /// remains. Every callee's body is in this unit, defined here or copied
    /// in, and cycles are rejected before code generation, so a call left
    /// after optimization is a compiler defect, never a property of the
    /// program; it is reported instead of producing a binary that breaks the
    /// promise.
    fn verify_inline_always_calls(&self) -> Result<(), Diagnostic> {
        let remaining = self
            .module
            .direct_calls_to_functions_with_attribute("alwaysinline");
        let Some((caller, callee)) = remaining.first() else {
            return Ok(());
        };
        Err(Diagnostic::internal_error_at(
            nia_diagnostic::codes::INVALID_BACKEND_IR,
            Span::default(),
            format!(
                "LLVM left {} call(s) to `@[inlineAlways]` functions, first `{callee}` in `{caller}`",
                remaining.len()
            ),
        ))
    }

    fn emit_module(&mut self) -> Result<(), Diagnostic> {
        time_codegen_module_stage(self.timings, "declare_structs", &self.source.name, || {
            self.declare_structs()
        })?;
        time_codegen_module_stage(
            self.timings,
            "define_struct_bodies",
            &self.source.name,
            || self.define_struct_bodies(),
        )?;
        time_codegen_module_stage(self.timings, "declare_functions", &self.source.name, || {
            self.declare_functions()
        })?;
        time_codegen_module_stage(self.timings, "declare_globals", &self.source.name, || {
            self.declare_globals()
        })?;
        time_codegen_module_stage(
            self.timings,
            "declare_trait_object_vtables",
            &self.source.name,
            || self.declare_trait_object_vtables(),
        )?;
        time_codegen_module_stage(
            self.timings,
            "retain_external_definitions",
            &self.source.name,
            || self.retain_external_definitions(),
        )?;
        time_codegen_module_stage(
            self.timings,
            "emit_function_bodies",
            &self.source.name,
            || self.emit_function_bodies(),
        )?;
        time_codegen_module_stage(self.timings, "verify", &self.source.name, || {
            self.module
                .verify()
                .map_err(Self::diagnostic_from_llvm_error)
        })
    }

    pub(super) fn layout_of(&self, ty: InternedTyId) -> Option<TypeLayout> {
        if let Some(layout) = self.layouts.borrow().get(&ty) {
            return layout.clone();
        }
        let layout = self.compute_layout_of(ty);
        self.layouts.borrow_mut().insert(ty, layout.clone());
        layout
    }

    fn compute_layout_of(&self, ty: InternedTyId) -> Option<TypeLayout> {
        if let Some(layout) = self.program.type_layout(ty) {
            return Some(layout.clone());
        }
        let target = &self.source.layouts.target;
        match self.ty_kind(ty) {
            Some(TyKind::Tuple(elems)) => {
                let mut layouts = Vec::with_capacity(elems.len());
                for elem in elems {
                    layouts.push(self.layout_of(*elem)?);
                }
                sequential_layout(&layouts)
            }
            Some(TyKind::ClosureState { captures, .. }) => {
                let mut layouts = Vec::with_capacity(captures.len());
                for capture in captures {
                    layouts.push(self.layout_of(*capture)?);
                }
                sequential_layout(&layouts)
            }
            Some(TyKind::FunctionItem { .. }) => Some(TypeLayout { size: 0, align: 1 }),
            Some(TyKind::Primitive(primitive)) => self.primitive_layout(*primitive),
            Some(TyKind::Vector { elem, lanes }) => self.vector_layout(*elem, *lanes),
            Some(
                TyKind::Pointer { .. }
                | TyKind::VolatilePointer { .. }
                | TyKind::FunctionPointer { .. },
            ) => Some(TypeLayout {
                size: target.pointer_size,
                align: target.pointer_align,
            }),
            Some(TyKind::Slice { .. } | TyKind::TraitObject { .. } | TyKind::Callable { .. }) => {
                nia_layout::fat_pointer_layout(*target)
            }
            Some(
                TyKind::Opaque
                | TyKind::SlicePointee { .. }
                | TyKind::TraitObjectPointee { .. }
                | TyKind::CallablePointee { .. },
            ) => None,
            Some(TyKind::Range { kind, bound }) => {
                let bound_layout = match bound {
                    Some(bound) => Some(self.layout_of(*bound)?),
                    None => None,
                };
                range_layout(*kind, bound_layout.as_ref())
            }
            Some(TyKind::Array { len, elem }) => {
                let len = self.array_len_in(len, Span::default()).ok()?;
                let elem = self.layout_of(*elem)?;
                array_layout(&elem, len)
            }
            Some(TyKind::Optional { elem }) => {
                let elem = self.layout_of(*elem)?;
                tagged_union_layout(&[elem])
            }
            Some(TyKind::ErrorUnion { error, value }) => {
                let error = self.layout_of(*error)?;
                let value = self.layout_of(*value)?;
                tagged_union_layout(&[error, value])
            }
            Some(TyKind::Nominal {
                def_id,
                args,
                const_args,
            }) if args.is_empty() && const_args.is_empty() => self
                .program
                .struct_layout(*def_id)
                .or_else(|| self.program.union_layout(*def_id))
                .map(|layout| layout.layout.clone())
                .or_else(|| {
                    self.program
                        .enum_layout(*def_id)
                        .map(|layout| layout.layout.clone())
                }),
            Some(TyKind::Nominal {
                def_id,
                args,
                const_args,
            }) => self
                .program
                .struct_instance_layout(*def_id, args, const_args)
                .map(|layout| layout.layout.clone())
                .or_else(|| {
                    self.program
                        .struct_instance_layouts(*def_id)
                        .find_map(|item| {
                            (self.same_type_args(&item.key.args, args)
                                && self.same_const_args(&item.key.const_args, const_args))
                            .then_some(item.layout.layout.clone())
                        })
                })
                .or_else(|| {
                    self.program
                        .union_instance_layout(*def_id, args, const_args)
                        .map(|layout| layout.layout.clone())
                })
                .or_else(|| {
                    self.program
                        .union_instance_layouts(*def_id)
                        .find_map(|item| {
                            (self.same_type_args(&item.key.args, args)
                                && self.same_const_args(&item.key.const_args, const_args))
                            .then_some(item.layout.layout.clone())
                        })
                }),
            Some(
                TyKind::GenericParam(_)
                | TyKind::SelfParam
                | TyKind::BuiltinType(_)
                | TyKind::BuiltinTrait { .. }
                | TyKind::Projection { .. }
                | TyKind::ConstOnly
                | TyKind::Error,
            )
            | None => None,
        }
    }

    fn primitive_layout(&self, primitive: PrimitiveTy) -> Option<TypeLayout> {
        Some(nia_layout::primitive_layout(
            primitive,
            self.source.layouts.target,
        ))
    }

    fn vector_layout(&self, elem: PrimitiveTy, lanes: u32) -> Option<TypeLayout> {
        nia_layout::vector_layout(elem, lanes, self.source.layouts.target)
    }

    pub(super) fn integer_llvm_type(
        &self,
        primitive: PrimitiveTy,
        span: Span,
    ) -> Result<nia_llvm::types::IntType<'ctx>, Diagnostic> {
        match primitive {
            PrimitiveTy::I8 | PrimitiveTy::U8 => Ok(self.context.i8_type()),
            PrimitiveTy::I16 | PrimitiveTy::U16 => Ok(self.context.i16_type()),
            PrimitiveTy::I32 | PrimitiveTy::U32 | PrimitiveTy::Char => Ok(self.context.i32_type()),
            PrimitiveTy::I64 | PrimitiveTy::U64 => Ok(self.context.i64_type()),
            PrimitiveTy::Isize | PrimitiveTy::Usize => self.usize_llvm_type(span),
            PrimitiveTy::I128 | PrimitiveTy::U128 => Ok(self.context.i128_type()),
            PrimitiveTy::Bool => Ok(self.context.bool_type()),
            PrimitiveTy::F32 | PrimitiveTy::F64 | PrimitiveTy::Never => {
                Err(self.error(span, "expected integer primitive type"))
            }
        }
    }

    pub(super) fn usize_llvm_type(
        &self,
        span: Span,
    ) -> Result<nia_llvm::types::IntType<'ctx>, Diagnostic> {
        let bits = self
            .source
            .layouts
            .target
            .pointer_size
            .checked_mul(8)
            .and_then(|bits| u32::try_from(bits).ok())
            .filter(|bits| matches!(bits, 8 | 16 | 32 | 64 | 128))
            .ok_or_else(|| self.error(span, "target pointer width is not an LLVM integer width"))?;
        self.context
            .custom_width_int_type(bits)
            .map_err(Self::diagnostic_from_llvm_error)
    }

    fn emit_function_instance_body(
        &mut self,
        instance: &'a nia_backend_ir::BackendFunctionInstance,
    ) -> Result<(), Diagnostic> {
        let Some(function_body) = &instance.function_body else {
            if !instance.linkage.is_extern() {
                return Err(self.error(
                    instance.span,
                    format!(
                        "missing function instance body for `{}` {:?} with args {:?}",
                        self.symbol_debug_name(instance.name),
                        instance.def_id,
                        instance.args
                    ),
                ));
            }
            return Ok(());
        };
        let Some(llvm_function) = self.function_instance_value(
            instance.def_id,
            instance.arg_module_id,
            instance.self_arg,
            &instance.args,
            &instance.const_args,
        ) else {
            return Err(self.error(instance.span, "missing function instance"));
        };
        let mut codegen = FunctionCodegen::new(
            self,
            FunctionCodegenInput {
                params: &instance.params,
                return_type: instance.return_type,
                local_names: &instance.local_names,
                span: instance.span,
                closure_owner: BackendClosureEntryOwner::FunctionInstance(
                    nia_function_ir::FunctionInstanceKey {
                        def_id: instance.def_id,
                        arg_module_id: instance.arg_module_id,
                        self_arg: instance.self_arg,
                        args: instance.args.clone(),
                        const_args: instance.const_args.clone(),
                    },
                ),
                tracks_caller: instance
                    .attributes
                    .contains(&nia_backend_ir::BackendFunctionAttribute::TrackCaller),
                is_extern: instance.linkage.is_extern(),
            },
            llvm_function,
        )?;
        codegen.emit_function_body(function_body)?;
        Ok(())
    }

    fn emit_function_bodies(&mut self) -> Result<(), Diagnostic> {
        for &index in self.partition.function_definitions() {
            let function = &self.source.functions[index];
            let Some(function_body) = &function.function_body else {
                if !function.linkage.is_extern() {
                    return Err(self.error(
                        function.span,
                        format!(
                            "missing function body for `{}` {:?}",
                            self.symbol_debug_name(function.name),
                            function.def_id
                        ),
                    ));
                }
                continue;
            };
            let Some(llvm_function) = self.functions.get(&function.def_id).copied() else {
                return Err(self.error(
                    function.span,
                    format!(
                        "missing function `{}`",
                        self.symbol_debug_name(function.name)
                    ),
                ));
            };
            let mut codegen = FunctionCodegen::new(self, function, llvm_function)?;
            codegen.emit_function_body(function_body)?;
        }
        for &index in self.partition.function_instance_definitions() {
            let instance = &self.source.function_instances[index];
            self.emit_function_instance_body(instance)?;
        }
        // Copies of `@[inlineAlways]` functions defined in other units. Each
        // call to them in this unit is inlined; the copy itself produces no
        // symbol, so the owner's definition stays the only one.
        for def_id in &self.declarations.available_functions {
            let Some(function) = self.program.function(*def_id) else {
                return Err(self.error(Span::default(), "missing inlined function copy"));
            };
            let Some(function_body) = &function.function_body else {
                return Err(self.error(function.span, "inlined function copy has no body"));
            };
            let Some(llvm_function) = self.functions.get(def_id).copied() else {
                return Err(self.error(function.span, "missing inlined function declaration"));
            };
            llvm_function
                .as_global_value()
                .set_linkage(Linkage::AvailableExternally);
            let mut codegen = FunctionCodegen::new(self, function, llvm_function)?;
            codegen.emit_function_body(function_body)?;
        }
        for key in &self.declarations.available_function_instances {
            let Some(instance) = self.program.function_instance(
                key.def_id,
                key.arg_module_id,
                key.self_arg,
                &key.args,
                &key.const_args,
            ) else {
                return Err(self.error(Span::default(), "missing inlined function instance copy"));
            };
            self.emit_function_instance_body(instance)?;
            if let Some(llvm_function) = self.function_instance_value(
                instance.def_id,
                instance.arg_module_id,
                instance.self_arg,
                &instance.args,
                &instance.const_args,
            ) {
                llvm_function
                    .as_global_value()
                    .set_linkage(Linkage::AvailableExternally);
            }
        }
        for &index in self.partition.closure_entry_definitions() {
            let entry = &self.source.closure_entries[index];
            let Some(llvm_function) = self.closure_entries.borrow().get(&entry.key).copied() else {
                return Err(self.error(entry.span, "missing generated closure entry"));
            };
            let mut params = Vec::with_capacity(entry.params.len() + 1);
            params.push(BackendParam {
                local_id: Some(entry.state_param),
                name: None,
                receiver: None,
                passing_ty: entry.abi.state_pointer_type,
                local_ty: entry.abi.state_pointer_type,
                span: entry.span,
            });
            params.extend(entry.params.iter().copied().zip(&entry.abi.params).map(
                |(local_id, &ty)| BackendParam {
                    local_id: Some(local_id),
                    name: None,
                    receiver: None,
                    passing_ty: ty,
                    local_ty: ty,
                    span: entry.span,
                },
            ));
            let mut codegen = FunctionCodegen::new(
                self,
                FunctionCodegenInput {
                    params: &params,
                    return_type: entry.abi.return_type,
                    local_names: &entry.local_names,
                    span: entry.span,
                    closure_owner: entry.key.owner.clone(),
                    tracks_caller: false,
                    is_extern: false,
                },
                llvm_function,
            )?;
            codegen.emit_function_body(&entry.function_body)?;
        }
        Ok(())
    }

    pub(super) fn symbol_debug_name(&self, name: SymbolId) -> String {
        mangle_symbol_id(name)
    }

    fn symbol_name(
        &self,
        def_id: GlobalDefId,
        name: SymbolId,
        kind: MangleSymbolKind,
    ) -> Result<String, Diagnostic> {
        mangle_definition_symbol_canonical(
            self.symbol_package_identity(def_id.module_id, Span::default())?,
            def_id,
            self.mangle_module_id(def_id.module_id),
            mangle_symbol_id(name),
            kind,
        )
        .map_err(Diagnostic::from)
    }

    fn mangle_module_id(&self, module_id: ModuleId) -> MangleModuleId {
        let path = self
            .program
            .module(module_id)
            .map(|module| module.source_identity.normalized_path());
        mangle_module_id_path(module_id, path)
    }

    fn symbol_package_identity(&self, module_id: ModuleId, span: Span) -> Result<&str, Diagnostic> {
        self.program
            .module(module_id)
            .map(|module| module.symbol_package_identity.as_str())
            .ok_or_else(|| self.error(span, "codegen module is missing package symbol identity"))
    }

    fn struct_symbol_name(
        &self,
        def_id: GlobalDefId,
        name: SymbolId,
    ) -> Result<String, Diagnostic> {
        self.symbol_name(def_id, name, MangleSymbolKind::Type)
    }

    fn function_symbol_name(&self, function: &BackendFunction) -> Result<String, Diagnostic> {
        if let Some(symbol) = function.linkage.external_symbol() {
            Ok(symbol.to_string())
        } else {
            self.symbol_name(function.def_id, function.name, MangleSymbolKind::Function)
        }
    }

    fn global_symbol_name(
        &self,
        global: &nia_backend_ir::BackendGlobal,
    ) -> Result<String, Diagnostic> {
        if let Some(symbol) = global.linkage.external_symbol() {
            Ok(symbol.to_string())
        } else {
            self.symbol_name(global.def_id, global.name, MangleSymbolKind::Global)
        }
    }

    pub(super) fn trait_object_vtable_symbol(
        &self,
        self_ty: InternedTyId,
        object_ty: InternedTyId,
    ) -> Result<String, Diagnostic> {
        let self_part = self.mangle_ty(self_ty);
        let object_part = self.mangle_ty(object_ty);
        mangle_derived_symbol_canonical(
            nia_mangle::COMPILER_GENERATED_PACKAGE_IDENTITY,
            MangleModuleId::from_normalized_source_path("nia:vtable"),
            "vtable",
            "trait_object",
            nia_mangle::MangleSymbolKind::Vtable,
            [self_part, object_part],
        )
        .map_err(Diagnostic::from)
    }

    pub(super) fn add_internal_helper_function(
        &self,
        name: &str,
        ty: FunctionType<'ctx>,
    ) -> Result<FunctionValue<'ctx>, Diagnostic> {
        self.module
            .add_function(name, ty, Some(Linkage::Internal))
            .map_err(Self::diagnostic_from_llvm_error)
    }

    fn mangle_ty(&self, ty: InternedTyId) -> String {
        if let Some(mangled) = self.mangled_types.borrow().get(&ty) {
            return mangled.clone();
        }
        let mangled = mangle_type_with(
            self.program.type_store(),
            ty,
            MangleResolvers::new(
                |module_id| self.mangle_module_id(module_id),
                |def_id| {
                    self.program
                        .struct_item(def_id)
                        .map(|item| mangle_symbol_id(item.name))
                        .or_else(|| {
                            self.program
                                .union_item(def_id)
                                .map(|item| mangle_symbol_id(item.name))
                        })
                        .or_else(|| {
                            self.program
                                .enum_item(def_id)
                                .map(|item| mangle_symbol_id(item.name))
                        })
                        .or_else(|| {
                            self.program
                                .function(def_id)
                                .map(|item| mangle_symbol_id(item.name))
                        })
                        .unwrap_or_else(|| format!("def{}", def_id.def_id.0))
                },
                |const_expr: nia_ids::GlobalConstExprId| {
                    self.program
                        .module(const_expr.module_id)
                        .and_then(|module| {
                            module.const_eval.array_lengths.get(&const_expr).copied()
                        })
                },
            ),
        );
        self.mangled_types.borrow_mut().insert(ty, mangled.clone());
        mangled
    }

    pub(super) fn error(&self, span: Span, message: impl Into<String>) -> Diagnostic {
        let message = message.into();
        Diagnostic::internal_error(nia_diagnostic::codes::INTERNAL_LLVM_API, message.clone())
            .primary(span, message)
            .note(
                "LLVM code generation reached an operation whose preconditions were not satisfied after semantic and backend validation",
            )
            .note("this indicates a compiler defect rather than a source-level type or name error")
            .finish()
    }

    pub(super) fn diagnostic_from_llvm_error(error: LlvmError) -> Diagnostic {
        error.diagnostic()
    }
}

fn mangle_module_id_path(module_id: ModuleId, normalized_path: Option<&str>) -> MangleModuleId {
    let path = normalized_path
        .map(str::to_owned)
        .unwrap_or_else(|| format!("<missing-module-{}>", module_id.local_index()));
    MangleModuleId::from_normalized_source_path(&path)
}

#[cfg(test)]
mod tests {
    use super::mangle_module_id_path;
    use nia_ids::ModuleIdAllocator;

    #[test]
    fn missing_module_mangle_path_is_stable_and_distinct() {
        let modules = ModuleIdAllocator::new().expect("create module ID allocator");
        let first = modules.allocate().expect("allocate module ID");
        let second = modules.allocate().expect("allocate module ID");

        assert_eq!(
            mangle_module_id_path(first, None).raw(),
            mangle_module_id_path(first, None).raw()
        );
        assert_ne!(
            mangle_module_id_path(first, None).raw(),
            mangle_module_id_path(second, None).raw()
        );
        assert_eq!(
            mangle_module_id_path(first, Some("src/main.nia")).raw(),
            nia_mangle::MangleModuleId::from_normalized_source_path("src/main.nia").raw()
        );
    }
}
