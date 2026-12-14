// SPDX-License-Identifier: GPL-3.0-or-later
use nia_ast::{AssignOp, BinaryOp, UnaryOp};
use nia_backend_ir::*;
use nia_function_ir::*;
use nia_ids::{GlobalConstExprId, GlobalDefId, InternedTyId, ModuleId, ReceiverKind};
use nia_layout::{StructLayout, TypeLayout};
use nia_llvm::target::TargetMachineIdentity;
use nia_opt::{
    InlineThreshold, NiaOptimizationLevel, OptimizationDepth, OptimizationPolicy,
    SpecializationPolicy,
};
use nia_query::{FingerprintDomain, QueryFingerprintBuilder};
use nia_static_ir::{StaticAddressElem, StaticDataAddress, StaticInit};
use nia_ty::{
    ArrayLenTy, AssociatedTypeBindingTy, ConstGenericArg, ConstGenericValue, IntConst, TraitId,
    TyKind,
};

use crate::{
    CodegenUnitFingerprintComponents, CodegenUnitFingerprintSet, LlvmCodegenOptions,
    backend_validate::validate_backend_partition_declarations,
    compiler_builtins::CompilerBuiltinSymbols,
    declaration_membership::CodegenDeclarationMembership, program_index::ProgramIndex,
};

mod declarations;

const SOURCE_POLICY_DOMAIN: FingerprintDomain = FingerprintDomain::new("nia.llvm.source-policy");
const SOURCE_DEFINITION_DOMAIN: FingerprintDomain =
    FingerprintDomain::new("nia.llvm.source-definition");
const SOURCE_DECLARATIONS_DOMAIN: FingerprintDomain =
    FingerprintDomain::new("nia.llvm.source-declarations");
const SOURCE_TARGET_DOMAIN: FingerprintDomain = FingerprintDomain::new("nia.llvm.source-target");
const BUILTINS_POLICY_DOMAIN: FingerprintDomain =
    FingerprintDomain::new("nia.llvm.builtins-policy");
const BUILTINS_DEFINITION_DOMAIN: FingerprintDomain =
    FingerprintDomain::new("nia.llvm.builtins-definition");
const BUILTINS_DECLARATIONS_DOMAIN: FingerprintDomain =
    FingerprintDomain::new("nia.llvm.builtins-declarations");
const BUILTINS_TARGET_DOMAIN: FingerprintDomain =
    FingerprintDomain::new("nia.llvm.builtins-target");
#[cfg(test)]
const TEST_EXPRESSION_DOMAIN: FingerprintDomain = FingerprintDomain::new("nia.llvm.test-expr");

#[derive(Clone, Copy)]
pub(super) enum ArtifactTarget<'a> {
    LlvmIr,
    LtoBitcode(crate::LtoMode, &'a TargetMachineIdentity),
    NativeObject(&'a TargetMachineIdentity),
}

pub(super) fn source_unit_fingerprint(
    partition: &CodegenPartition,
    declarations: &CodegenDeclarationMembership,
    index: &ProgramIndex,
    options: LlvmCodegenOptions,
    target: ArtifactTarget<'_>,
) -> Result<CodegenUnitFingerprintSet, Vec<nia_diagnostic::Diagnostic>> {
    if let Err(diagnostic) = declarations.validate_dependencies(partition, index) {
        return Err(vec![diagnostic]);
    }
    let Some(owner) = index.module_for_partition(partition) else {
        return Err(vec![nia_diagnostic::Diagnostic::internal_error_at(
            nia_diagnostic::codes::INVALID_BACKEND_IR,
            nia_span::Span::default(),
            "codegen partition has no matching published owner module",
        )]);
    };
    let diagnostics =
        validate_backend_partition_declarations(declarations, index, owner.layouts.target);
    if !diagnostics.is_empty() {
        return Err(diagnostics);
    }
    let mut policy = Encoder::new(SOURCE_POLICY_DOMAIN, index);
    policy.compiler_contract(options.toolchain_identity);
    policy.codegen_unit_key(&partition.key);
    policy.optimization(options.optimization);
    policy.artifact_kind(target);
    // Objects and pre-link bitcode are the output of an LLVM pipeline, so a
    // change to how that pipeline is assembled invalidates them.
    if !matches!(target, ArtifactTarget::LlvmIr) {
        policy
            .builder
            .write_str(crate::llvm_pipeline_level(options.optimization.level).identity());
    }

    let mut definition = Encoder::new(SOURCE_DEFINITION_DOMAIN, index);
    definition.partition_definitions(partition, owner);
    // Bodies copied in for `@[inlineAlways]` are compiled into this unit, so
    // a change to one of them must rebuild it.
    definition
        .available_copies(declarations)
        .map_err(|diagnostic| vec![diagnostic])?;

    let mut declaration = Encoder::new(SOURCE_DECLARATIONS_DOMAIN, index);
    declaration
        .declaration_membership(declarations, owner.layouts.target)
        .map_err(|diagnostic| vec![diagnostic])?;

    let mut target_component = Encoder::new(SOURCE_TARGET_DOMAIN, index);
    target_component.artifact_target(target);
    Ok(CodegenUnitFingerprintSet::new(
        CodegenUnitFingerprintComponents {
            policy: policy.finish(),
            definition: definition.finish(),
            declarations: declaration.finish(),
            target: target_component.finish(),
        },
    ))
}

pub(super) fn compiler_builtins_fingerprint(
    symbols: &CompilerBuiltinSymbols,
    options: LlvmCodegenOptions,
    target: &TargetMachineIdentity,
) -> CodegenUnitFingerprintSet {
    let mut policy = QueryFingerprintBuilder::new(BUILTINS_POLICY_DOMAIN);
    write_toolchain_identity(&mut policy, options.toolchain_identity);
    policy.write_u64(llvm_sys_version());
    write_optimization(&mut policy, options.optimization);
    policy
        .write_str(crate::compiler_builtins::pipeline_level(options.optimization.level).identity());

    let mut definition = QueryFingerprintBuilder::new(BUILTINS_DEFINITION_DOMAIN);
    definition.write_str(symbols.zero_fill.unwrap_or_default());
    definition.write_u8(u8::from(symbols.windows_fltused));
    definition.write_u8(u8::from(symbols.u64_div_rem));
    definition.write_u8(u8::from(symbols.i64_div_rem));
    definition.write_u8(u8::from(symbols.u128_div_rem));
    definition.write_u8(u8::from(symbols.u64_shifts));
    definition.write_u8(u8::from(symbols.u128_shifts));
    definition.write_u8(u8::from(symbols.i128_div_rem));
    definition.write_u8(u8::from(symbols.u128_from_f32));
    definition.write_u8(u8::from(symbols.u128_from_f64));
    definition.write_u8(u8::from(symbols.i128_from_f32));
    definition.write_u8(u8::from(symbols.i128_from_f64));
    definition.write_u8(u8::from(symbols.f32_from_u128));
    definition.write_u8(u8::from(symbols.f64_from_u128));
    definition.write_u8(u8::from(symbols.f32_from_i128));
    definition.write_u8(u8::from(symbols.f64_from_i128));

    let declarations = QueryFingerprintBuilder::new(BUILTINS_DECLARATIONS_DOMAIN);
    let mut target_component = QueryFingerprintBuilder::new(BUILTINS_TARGET_DOMAIN);
    write_target_identity(&mut target_component, target);
    CodegenUnitFingerprintSet::new(CodegenUnitFingerprintComponents {
        policy: finish_builder(policy),
        definition: finish_builder(definition),
        declarations: finish_builder(declarations),
        target: finish_builder(target_component),
    })
}

fn finish_builder(builder: QueryFingerprintBuilder) -> CodegenUnitFingerprint {
    CodegenUnitFingerprint::from_parts(builder.finish().parts())
}

/// Fingerprinted fields shared by nominal struct and union definitions.
///
/// Both IR types encode the same identity; the view keeps that field list in
/// one place so a field added to either type is not silently omitted.
struct AggregateDefinition<'a> {
    def_id: GlobalDefId,
    name: nia_symbol::SymbolId,
    generics: &'a [nia_symbol::SymbolId],
    fields: &'a [BackendField],
    is_extern: bool,
}

impl<'a> From<&'a BackendStruct> for AggregateDefinition<'a> {
    fn from(item: &'a BackendStruct) -> Self {
        let BackendStruct {
            def_id,
            name,
            generics,
            fields,
            is_extern,
            span: _,
        } = item;
        Self {
            def_id: *def_id,
            name: *name,
            generics,
            fields,
            is_extern: *is_extern,
        }
    }
}

impl<'a> From<&'a BackendUnion> for AggregateDefinition<'a> {
    fn from(item: &'a BackendUnion) -> Self {
        let BackendUnion {
            def_id,
            name,
            generics,
            fields,
            is_extern,
            span: _,
        } = item;
        Self {
            def_id: *def_id,
            name: *name,
            generics,
            fields,
            is_extern: *is_extern,
        }
    }
}

/// Fingerprinted fields shared by concrete struct and union instances.
struct AggregateInstance<'a> {
    def_id: GlobalDefId,
    name: nia_symbol::SymbolId,
    args: &'a [InternedTyId],
    const_args: &'a [ConstGenericArg],
    symbol: &'a str,
    fields: &'a [BackendField],
    is_extern: bool,
}

impl<'a> From<&'a BackendStructInstance> for AggregateInstance<'a> {
    fn from(item: &'a BackendStructInstance) -> Self {
        let BackendStructInstance {
            def_id,
            name,
            args,
            const_args,
            symbol,
            fields,
            is_extern,
            span: _,
        } = item;
        Self {
            def_id: *def_id,
            name: *name,
            args,
            const_args,
            symbol,
            fields,
            is_extern: *is_extern,
        }
    }
}

impl<'a> From<&'a BackendUnionInstance> for AggregateInstance<'a> {
    fn from(item: &'a BackendUnionInstance) -> Self {
        let BackendUnionInstance {
            def_id,
            name,
            args,
            const_args,
            symbol,
            fields,
            is_extern,
            span: _,
        } = item;
        Self {
            def_id: *def_id,
            name: *name,
            args,
            const_args,
            symbol,
            fields,
            is_extern: *is_extern,
        }
    }
}

struct Encoder<'a> {
    builder: QueryFingerprintBuilder,
    index: &'a ProgramIndex,
}

impl<'a> Encoder<'a> {
    fn new(domain: FingerprintDomain, index: &'a ProgramIndex) -> Self {
        Self {
            builder: QueryFingerprintBuilder::new(domain),
            index,
        }
    }

    fn finish(self) -> CodegenUnitFingerprint {
        CodegenUnitFingerprint::from_parts(self.builder.finish().parts())
    }

    fn compiler_contract(
        &mut self,
        toolchain_identity: nia_toolchain::ToolchainIdentityFingerprint,
    ) {
        write_toolchain_identity(&mut self.builder, toolchain_identity);
        self.builder.write_u64(llvm_sys_version());
        self.builder.write_u64(nia_compat::abi::MANGLE);
        self.builder.write_u64(u64::from(nia_compat::abi::LAYOUT));
    }

    fn tag(&mut self, tag: u8) {
        self.builder.write_u8(tag);
    }

    fn bool(&mut self, value: bool) {
        self.builder.write_u8(u8::from(value));
    }

    fn u32(&mut self, value: u32) {
        self.builder.write_u64(u64::from(value));
    }

    fn usize(&mut self, value: usize) {
        self.builder.write_u64(value as u64);
    }

    fn len(&mut self, value: usize) {
        self.usize(value);
    }

    fn u128(&mut self, value: u128) {
        self.builder.write_u64(value as u64);
        self.builder.write_u64((value >> 64) as u64);
    }

    fn symbol(&mut self, symbol: nia_symbol::SymbolId) {
        self.builder.write_u64(symbol.raw());
    }

    fn module_id(&mut self, module_id: ModuleId) {
        if let Some(module) = self.index.module(module_id) {
            self.builder.write_str(&module.symbol_package_identity);
            self.builder
                .write_str(module.source_identity.normalized_path());
        } else {
            self.builder
                .write_str(&format!("<missing-module-{}>", module_id.local_index()));
        }
    }

    fn global_def(&mut self, def_id: GlobalDefId) {
        self.module_id(def_id.module_id);
        self.builder.write_u64(def_id.def_id.0);
    }

    fn global_const_expr(&mut self, expr: GlobalConstExprId) {
        self.module_id(expr.module_id);
        self.builder.write_str(&expr.const_expr_id.stable_label());
    }

    fn codegen_unit_key(&mut self, key: &CodegenUnitKey) {
        match key {
            CodegenUnitKey::SourceModule {
                source_identity,
                ordinal,
            } => {
                self.tag(0);
                self.builder.write_str(source_identity.normalized_path());
                self.u32(*ordinal);
            }
            CodegenUnitKey::CompilerBuiltins => self.tag(1),
            CodegenUnitKey::LinkageUnit {
                source_identity,
                ordinal,
            } => {
                self.tag(2);
                self.builder.write_str(source_identity.normalized_path());
                self.u32(*ordinal);
            }
        }
    }

    fn optimization(&mut self, policy: OptimizationPolicy) {
        write_optimization(&mut self.builder, policy);
    }

    fn artifact_target(&mut self, target: ArtifactTarget<'_>) {
        match target {
            ArtifactTarget::LlvmIr => self.tag(0),
            ArtifactTarget::LtoBitcode(pre_link, identity) => {
                match pre_link {
                    crate::LtoMode::Thin => {
                        self.tag(2);
                        self.builder.write_str("artifact:thin-lto-prelink");
                    }
                    crate::LtoMode::Full => {
                        self.tag(3);
                        self.builder.write_str("artifact:full-lto-prelink");
                    }
                }
                write_target_identity(&mut self.builder, identity);
            }
            ArtifactTarget::NativeObject(identity) => {
                self.tag(1);
                write_target_identity(&mut self.builder, identity);
            }
        }
    }

    fn artifact_kind(&mut self, target: ArtifactTarget<'_>) {
        self.tag(match target {
            ArtifactTarget::LlvmIr => 0,
            ArtifactTarget::LtoBitcode(crate::LtoMode::Thin, _) => 2,
            ArtifactTarget::LtoBitcode(crate::LtoMode::Full, _) => 3,
            ArtifactTarget::NativeObject(_) => 1,
        });
    }

    fn available_copies(
        &mut self,
        declarations: &CodegenDeclarationMembership,
    ) -> Result<(), nia_diagnostic::Diagnostic> {
        let missing = || {
            nia_diagnostic::Diagnostic::internal_error_at(
                nia_diagnostic::codes::INVALID_BACKEND_IR,
                nia_span::Span::default(),
                "inlined function copy is missing from the backend program",
            )
        };
        let index = self.index;
        // A copied body reports its failed checks at its own module's
        // locations, so those locations are part of this unit.
        let module_locations = |module_id| {
            index
                .module(module_id)
                .and_then(|module| module.trap_locations.as_deref())
        };
        self.len(declarations.available_functions.len());
        for def_id in &declarations.available_functions {
            self.function(index.function(*def_id).ok_or_else(missing)?);
            self.trap_locations(module_locations(def_id.module_id));
        }
        self.len(declarations.available_function_instances.len());
        for key in &declarations.available_function_instances {
            self.function_instance(
                index
                    .function_instance(
                        key.def_id,
                        key.arg_module_id,
                        key.self_arg,
                        &key.args,
                        &key.const_args,
                    )
                    .ok_or_else(missing)?,
            );
            self.trap_locations(module_locations(key.def_id.module_id));
        }
        Ok(())
    }

    /// Whether failed checks report, and every location they can report.
    fn trap_locations(&mut self, locations: Option<&nia_source::SourceLineIndex>) {
        let Some(locations) = locations else {
            self.builder.write_u8(0);
            return;
        };
        self.builder.write_u8(1);
        self.builder.write_str(locations.file());
        let (line_starts, wide_chars) = locations.layout();
        self.len(line_starts.len());
        for start in line_starts {
            self.u32(*start);
        }
        self.len(wide_chars.len());
        for (offset, extra) in wide_chars {
            self.u32(*offset);
            self.builder.write_u8(*extra);
        }
    }

    fn partition_definitions(&mut self, partition: &CodegenPartition, module: &BackendModule) {
        self.trap_locations(module.trap_locations.as_deref());
        self.len(partition.global_definitions().len());
        for &index in partition.global_definitions() {
            self.global(&module.globals[index]);
        }
        self.len(partition.global_instance_definitions().len());
        for &index in partition.global_instance_definitions() {
            self.global_instance(&module.global_instances[index]);
        }
        self.len(partition.function_definitions().len());
        for &index in partition.function_definitions() {
            self.function(&module.functions[index]);
        }
        self.len(partition.function_instance_definitions().len());
        for &index in partition.function_instance_definitions() {
            self.function_instance(&module.function_instances[index]);
        }
        self.len(partition.closure_entry_definitions().len());
        for &index in partition.closure_entry_definitions() {
            self.closure_entry(&module.closure_entries[index]);
        }
        self.len(partition.vtable_definitions().len());
        for &index in partition.vtable_definitions() {
            self.trait_object_vtable(&module.trait_object_vtables[index]);
        }
    }

    fn global(&mut self, item: &BackendGlobal) {
        self.global_def(item.def_id);
        self.symbol(item.name);
        self.linkage(&item.linkage);
        self.ty(item.ty);
        self.bool(item.is_let);
        self.optional_static_init(item.init.as_ref());
    }

    fn global_instance(&mut self, item: &BackendGlobalInstance) {
        self.global_def(item.def_id);
        self.symbol(item.name);
        self.module_id(item.arg_module_id);
        self.types(&item.args);
        self.const_args(&item.const_args);
        self.builder.write_str(&item.symbol);
        self.ty(item.ty);
        self.bool(item.is_let);
        self.optional_static_init(item.init.as_ref());
    }

    fn function_instance(&mut self, item: &BackendFunctionInstance) {
        self.global_def(item.def_id);
        self.symbol(item.name);
        self.module_id(item.arg_module_id);
        self.optional_ty(item.self_arg);
        self.types(&item.args);
        self.const_args(&item.const_args);
        self.builder.write_str(&item.symbol);
        self.params(&item.params);
        self.ty(item.return_type);
        self.linkage(&item.linkage);
        self.bool(item.is_variadic);
        self.function_attributes(&item.attributes);
        self.optional_function_body(item.function_body.as_ref());
    }

    fn closure_entry(&mut self, item: &BackendClosureEntry) {
        self.function_attributes(&item.attributes);
        self.global_def(item.key.closure_id.owner);
        self.u32(item.key.closure_id.ordinal);
        match &item.key.owner {
            BackendClosureEntryOwner::Source(def_id) => {
                self.tag(0);
                self.global_def(*def_id);
            }
            BackendClosureEntryOwner::FunctionInstance(owner) => {
                self.tag(1);
                self.global_def(owner.def_id);
                self.module_id(owner.arg_module_id);
                self.optional_ty(owner.self_arg);
                self.types(&owner.args);
                self.const_args(&owner.const_args);
            }
        }
        self.builder.write_str(&item.symbol);
        self.ty(item.abi.state_type);
        self.ty(item.abi.state_pointer_type);
        self.types(&item.abi.params);
        self.ty(item.abi.return_type);
        self.local(item.state_param);
        self.len(item.params.len());
        for param in &item.params {
            self.local(*param);
        }
        self.function_body(&item.function_body);
    }

    fn trait_object_vtable(&mut self, item: &BackendTraitObjectVtable) {
        self.ty(item.key.self_ty);
        self.ty(item.key.object_ty);
        self.trait_id(item.trait_id);
        self.types(&item.trait_args);
        self.const_args(&item.trait_const_args);
        self.len(item.entries.len());
        for entry in &item.entries {
            self.trait_id(entry.trait_id);
            self.types(&entry.trait_args);
            self.const_args(&entry.trait_const_args);
            self.global_def(entry.method_id);
            self.symbol(entry.method_name);
            self.usize(entry.slot);
            match &entry.function {
                BackendTraitObjectVtableFunction::Function(def_id) => {
                    self.tag(0);
                    self.global_def(*def_id);
                }
                BackendTraitObjectVtableFunction::FunctionInstance {
                    def_id,
                    arg_module_id,
                    self_arg,
                    args,
                    const_args,
                } => {
                    self.tag(1);
                    self.global_def(*def_id);
                    self.module_id(*arg_module_id);
                    self.optional_ty(*self_arg);
                    self.types(args);
                    self.const_args(const_args);
                }
            }
        }
    }

    fn aggregate(&mut self, item: AggregateDefinition<'_>) {
        self.global_def(item.def_id);
        self.symbol(item.name);
        self.symbols(item.generics);
        self.fields(item.fields);
        self.bool(item.is_extern);
    }

    fn aggregate_instance(&mut self, item: AggregateInstance<'_>) {
        self.global_def(item.def_id);
        self.symbol(item.name);
        self.types(item.args);
        self.const_args(item.const_args);
        self.builder.write_str(item.symbol);
        self.fields(item.fields);
        self.bool(item.is_extern);
    }

    fn linkage(&mut self, linkage: &BackendLinkage) {
        match linkage {
            BackendLinkage::Nia => self.tag(0),
            BackendLinkage::ExternImport { symbol } => {
                self.tag(1);
                self.builder.write_str(symbol);
            }
            BackendLinkage::ExternExport { symbol, section } => {
                self.tag(2);
                self.builder.write_str(symbol);
                match section {
                    Some(section) => {
                        self.tag(1);
                        self.builder.write_str(section);
                    }
                    None => self.tag(0),
                }
            }
        }
    }

    fn fields(&mut self, fields: &[BackendField]) {
        self.len(fields.len());
        for field in fields {
            self.global_def(field.def_id);
            self.symbol(field.name);
            self.ty(field.ty);
        }
    }

    fn function(&mut self, item: &BackendFunction) {
        self.global_def(item.def_id);
        self.symbol(item.name);
        self.linkage(&item.linkage);
        self.symbols(&item.generics);
        self.params(&item.params);
        self.ty(item.return_type);
        self.bool(item.is_variadic);
        self.function_attributes(&item.attributes);
        self.optional_function_body(item.function_body.as_ref());
    }

    fn params(&mut self, params: &[BackendParam]) {
        self.len(params.len());
        for param in params {
            self.optional_local(param.local_id);
            self.optional_symbol(param.name);
            self.optional_receiver(param.receiver);
            self.ty(param.passing_ty);
            self.ty(param.local_ty);
        }
    }

    fn function_attributes(&mut self, attributes: &[BackendFunctionAttribute]) {
        self.len(attributes.len());
        for attribute in attributes {
            self.tag(match attribute {
                BackendFunctionAttribute::Naked => 0,
                BackendFunctionAttribute::TrackCaller => 1,
                BackendFunctionAttribute::InlineNever => 2,
                BackendFunctionAttribute::InlineAlways => 3,
                BackendFunctionAttribute::CpuFeatures(_) => 4,
            });
            if let BackendFunctionAttribute::CpuFeatures(features) = attribute {
                self.u32(features.bits());
            }
        }
    }

    fn optional_function_body(&mut self, body: Option<&FunctionBody>) {
        match body {
            Some(body) => {
                self.tag(1);
                self.function_body(body);
            }
            None => self.tag(0),
        }
    }

    fn function_body(&mut self, body: &FunctionBody) {
        self.len(body.locals.len());
        for local in &body.locals {
            self.local(local.id);
            self.tag(local.kind as u8);
            self.ty(local.ty);
        }
        self.scopes(&body.scopes);
        self.blocks(&body.blocks);
        self.block_id(body.entry);
        self.ty(body.ty);
    }

    fn scopes(&mut self, scopes: &[FunctionScope]) {
        self.len(scopes.len());
        for scope in scopes {
            self.scope_id(scope.id);
            match scope.parent {
                Some(parent) => {
                    self.tag(1);
                    self.scope_id(parent);
                }
                None => self.tag(0),
            }
        }
    }

    fn blocks(&mut self, blocks: &[FunctionBlock]) {
        self.len(blocks.len());
        for block in blocks {
            self.block_id(block.id);
            self.scope_id(block.scope);
            self.len(block.ops.len());
            for op in &block.ops {
                self.function_op(op);
            }
            self.terminator(&block.terminator);
        }
    }

    fn function_op(&mut self, op: &FunctionOp) {
        match op {
            FunctionOp::Binding(binding) => {
                self.tag(0);
                self.local(binding.local_id);
                self.ty(binding.ty);
                self.optional_expr(binding.value.as_ref());
                self.bool(binding.is_let);
            }
            FunctionOp::StoreLocal {
                local_id, value, ..
            } => {
                self.tag(1);
                self.local(*local_id);
                self.expr(value);
            }
            FunctionOp::MemoryIntrinsic(intrinsic) => {
                self.tag(2);
                self.tag(intrinsic.op as u8);
                self.ty(intrinsic.elem_ty);
                self.expr(&intrinsic.dest);
                match &intrinsic.source {
                    FunctionMemoryIntrinsicSource::Slice(value) => {
                        self.tag(0);
                        self.expr(value);
                    }
                    FunctionMemoryIntrinsicSource::Byte(value) => {
                        self.tag(1);
                        self.expr(value);
                    }
                }
            }
            FunctionOp::Expr(expr) => {
                self.tag(3);
                self.expr(expr);
            }
            FunctionOp::Defer(body) => {
                self.tag(4);
                self.scopes(&body.scopes);
                self.blocks(&body.blocks);
                self.block_id(body.entry);
            }
        }
    }

    fn terminator(&mut self, terminator: &FunctionTerminator) {
        match terminator {
            FunctionTerminator::Error { .. } => self.tag(0),
            FunctionTerminator::Branch { target, .. } => {
                self.tag(1);
                self.block_id(*target);
            }
            FunctionTerminator::Next { target, .. } => {
                self.tag(2);
                self.block_id(*target);
            }
            FunctionTerminator::If {
                cond,
                then_target,
                else_target,
                ..
            } => {
                self.tag(3);
                self.expr(cond);
                self.block_id(*then_target);
                self.block_id(*else_target);
            }
            FunctionTerminator::Switch {
                target,
                arms,
                default,
                fallback,
                ..
            } => {
                self.tag(4);
                self.expr(target);
                self.len(arms.len());
                for arm in arms {
                    self.expr(&arm.pattern);
                    self.block_id(arm.target);
                }
                self.optional_block(*default);
                self.block_id(*fallback);
            }
            FunctionTerminator::Try {
                value,
                kind,
                error_conversion,
                success_local,
                success_target,
                ..
            } => {
                self.tag(5);
                self.expr(value);
                self.tag(*kind as u8);
                self.optional_expr(error_conversion.as_deref());
                self.local(*success_local);
                self.block_id(*success_target);
            }
            FunctionTerminator::Loop {
                header,
                body,
                continue_target,
                break_target,
                ..
            } => {
                self.tag(6);
                match header {
                    FunctionForHeader::Infinite => self.tag(0),
                    FunctionForHeader::Condition(condition) => {
                        self.tag(1);
                        self.expr(condition);
                    }
                }
                self.block_id(*body);
                self.block_id(*continue_target);
                self.block_id(*break_target);
            }
            FunctionTerminator::Return { value, .. } => {
                self.tag(7);
                self.optional_expr(value.as_ref());
            }
            FunctionTerminator::Tail { value, .. } => {
                self.tag(8);
                self.optional_expr(value.as_ref());
            }
        }
    }

    fn expr(&mut self, expr: &FunctionExpr) {
        self.ty(expr.ty);
        self.expr_kind(&expr.kind);
    }

    fn expr_kind(&mut self, kind: &FunctionExprKind) {
        match kind {
            FunctionExprKind::Error => self.tag(0),
            FunctionExprKind::Integer(value) => {
                self.tag(1);
                self.builder.write_str(value);
            }
            FunctionExprKind::Float(value) => {
                self.tag(2);
                self.builder.write_str(value);
            }
            FunctionExprKind::String(value) => {
                self.tag(3);
                self.u32s(value);
            }
            FunctionExprKind::ByteString(value) => {
                self.tag(4);
                self.builder.write_bytes(value);
            }
            FunctionExprKind::Char(value) => {
                self.tag(5);
                self.u32(*value);
            }
            FunctionExprKind::ByteChar(value) => {
                self.tag(6);
                self.builder.write_str(value);
            }
            FunctionExprKind::Bool(value) => {
                self.tag(7);
                self.bool(*value);
            }
            FunctionExprKind::Null => self.tag(8),
            FunctionExprKind::CallerLocation(location) => {
                self.tag(51);
                self.builder.write_str(&location.file);
                self.u32(location.line);
                self.u32(location.column);
            }
            FunctionExprKind::CurrentPackage {
                namespace,
                name,
                version,
            } => {
                self.tag(52);
                self.builder.write_str(namespace);
                self.builder.write_str(name);
                self.builder.write_str(version);
            }
            FunctionExprKind::Local(local) => {
                self.tag(9);
                self.local(*local);
            }
            FunctionExprKind::Global(def_id) => {
                self.tag(10);
                self.global_def(*def_id);
            }
            FunctionExprKind::ConstGeneric(arg) => {
                self.tag(11);
                self.const_arg(arg);
            }
            FunctionExprKind::AssociatedConstProjection(projection) => {
                self.tag(70);
                self.ty(projection.self_ty);
                self.trait_id(projection.trait_id);
                self.types(&projection.trait_args);
                self.const_args(&projection.trait_const_args);
                self.symbol(projection.name);
            }
            FunctionExprKind::GlobalInstance {
                def_id,
                arg_module_id,
                args,
                const_args,
            } => {
                self.tag(12);
                self.global_def(*def_id);
                self.module_id(*arg_module_id);
                self.types(args);
                self.const_args(const_args);
            }
            FunctionExprKind::Function(def_id) => {
                self.tag(13);
                self.global_def(*def_id);
            }
            FunctionExprKind::EnumConstructor(variant) => {
                self.tag(60);
                self.global_def(*variant);
            }
            FunctionExprKind::FunctionInstance {
                def_id,
                arg_module_id,
                self_arg,
                args,
                const_args,
            } => {
                self.tag(14);
                self.global_def(*def_id);
                self.module_id(*arg_module_id);
                self.optional_ty(*self_arg);
                self.types(args);
                self.const_args(const_args);
            }
            FunctionExprKind::EnumVariant { variant, fields } => {
                self.tag(15);
                self.global_def(*variant);
                self.exprs(fields);
            }
            FunctionExprKind::EnumVariantTag(variant) => {
                self.tag(51);
                self.global_def(*variant);
            }
            FunctionExprKind::EnumTag { value } => {
                self.tag(52);
                self.expr(value);
            }
            FunctionExprKind::EnumPayloadField {
                value,
                variant,
                field,
            } => {
                self.tag(53);
                self.expr(value);
                self.global_def(*variant);
                self.usize(*field);
            }
            FunctionExprKind::BuiltinValue(value) => {
                self.tag(16);
                self.builtin_value(value);
            }
            FunctionExprKind::Trap => self.tag(17),
            FunctionExprKind::Range(range) => {
                self.tag(18);
                self.optional_expr(range.start.as_deref());
                self.optional_expr(range.end.as_deref());
                self.bool(range.inclusive);
            }
            FunctionExprKind::RangeBound { range, bound } => {
                self.tag(19);
                self.expr(range);
                self.tag(*bound as u8);
            }
            FunctionExprKind::InlineAsm(asm) => {
                self.tag(20);
                self.inline_asm(asm);
            }
            FunctionExprKind::Atomic(atomic) => {
                self.tag(21);
                self.atomic(atomic);
            }
            FunctionExprKind::Intrinsic { op, args } => {
                self.tag(22);
                self.tag(op.stable_tag());
                self.len(args.len());
                for arg in args {
                    self.expr(arg);
                }
            }
            FunctionExprKind::CharFromU32 { value } => {
                self.tag(28);
                self.expr(value);
            }
            FunctionExprKind::StaticArrayPointer {
                allocation,
                array,
                is_readonly,
            } => {
                self.tag(29);
                self.module_id(allocation.module_id());
                self.usize(allocation.span().start);
                self.usize(allocation.span().end);
                self.expr(array);
                self.bool(*is_readonly);
            }
            FunctionExprKind::ArrayLiteral { elems } => {
                self.tag(30);
                match elems {
                    FunctionArrayElements::List(values) => {
                        self.tag(0);
                        self.exprs(values);
                    }
                    FunctionArrayElements::Repeat { value, count } => {
                        self.tag(1);
                        self.expr(value);
                        self.array_len(count);
                    }
                }
            }
            FunctionExprKind::Tuple(elems) => {
                self.tag(55);
                self.exprs(elems);
            }
            FunctionExprKind::TupleField { value, index } => {
                self.tag(56);
                self.expr(value);
                self.usize(*index);
            }
            FunctionExprKind::StructLiteral { def_id, fields } => {
                self.tag(31);
                self.global_def(*def_id);
                self.function_fields(fields);
            }
            FunctionExprKind::UnionLiteral { def_id, field } => {
                self.tag(32);
                self.global_def(*def_id);
                self.function_field(field);
            }
            FunctionExprKind::UnionStorageLiteral { bytes, relocations } => {
                self.tag(54);
                self.len(bytes.len());
                for byte in bytes {
                    self.bool(byte.is_some());
                    if let Some(byte) = byte {
                        self.tag(*byte);
                    }
                }
                self.len(relocations.len());
                for relocation in relocations {
                    self.usize(relocation.offset);
                    self.usize(relocation.width);
                    self.module_id(relocation.allocation.module_id());
                    self.usize(relocation.allocation.span().start);
                    self.usize(relocation.allocation.span().end);
                    self.expr(&relocation.pointee);
                }
            }
            FunctionExprKind::Unary { op, expr } => {
                self.tag(33);
                self.unary(*op);
                self.expr(expr);
            }
            FunctionExprKind::OptionalSome { expr } => {
                self.tag(34);
                self.expr(expr);
            }
            FunctionExprKind::ErrorOk { expr } => {
                self.tag(35);
                self.expr(expr);
            }
            FunctionExprKind::ErrorErr { expr } => {
                self.tag(36);
                self.expr(expr);
            }
            FunctionExprKind::TaggedUnionTag { expr } => {
                self.tag(37);
                self.expr(expr);
            }
            FunctionExprKind::TaggedUnionPayload { expr } => {
                self.tag(38);
                self.expr(expr);
            }
            FunctionExprKind::Try { expr } => {
                self.tag(39);
                self.expr(expr);
            }
            FunctionExprKind::AddrOf(place) => {
                self.tag(40);
                self.place(place);
            }
            FunctionExprKind::Binary { lhs, op, rhs } => {
                self.tag(41);
                self.expr(lhs);
                self.binary(*op);
                self.expr(rhs);
            }
            FunctionExprKind::Assign { place, op, rhs } => {
                self.tag(42);
                self.place(place);
                self.assign(*op);
                self.expr(rhs);
            }
            FunctionExprKind::Discard(expr) => {
                self.tag(43);
                self.expr(expr);
            }
            FunctionExprKind::Cast { expr, ty } => {
                self.tag(44);
                self.expr(expr);
                self.ty(*ty);
            }
            FunctionExprKind::TraitObjectUpcast {
                expr,
                source_ty,
                target_ty,
            } => {
                self.tag(45);
                self.expr(expr);
                self.ty(*source_ty);
                self.ty(*target_ty);
            }
            FunctionExprKind::TraitObjectCoercion {
                expr,
                target_ty,
                self_ty,
            } => {
                self.tag(46);
                self.expr(expr);
                self.ty(*target_ty);
                self.ty(*self_ty);
            }
            FunctionExprKind::CallableCoercion { state, closure_id } => {
                self.tag(57);
                self.expr(state);
                self.global_def(closure_id.owner);
                self.u32(closure_id.ordinal);
            }
            FunctionExprKind::FunctionCallable { function } => {
                self.tag(59);
                self.expr(function);
            }
            FunctionExprKind::ClosureFunctionPointer { closure_id } => {
                self.tag(58);
                self.global_def(closure_id.owner);
                self.u32(closure_id.ordinal);
            }
            FunctionExprKind::Call { callee, args } => {
                self.tag(47);
                self.callee(callee);
                self.exprs(args);
            }
            FunctionExprKind::Field { lhs, field } => {
                self.tag(48);
                self.expr(lhs);
                self.global_def(*field);
            }
            FunctionExprKind::Index { lhs, index } => {
                self.tag(49);
                self.expr(lhs);
                self.expr(index);
            }
            FunctionExprKind::Slice {
                lhs,
                range,
                is_readonly,
            } => {
                self.tag(50);
                self.expr(lhs);
                self.optional_expr(range.start.as_deref());
                self.optional_expr(range.end.as_deref());
                self.bool(range.inclusive);
                self.bool(*is_readonly);
            }
        }
    }

    fn builtin_value(&mut self, value: &FunctionBuiltinValue) {
        match value {
            FunctionBuiltinValue::Usize(value) => {
                self.tag(0);
                self.builder.write_u64(*value);
            }
            FunctionBuiltinValue::Layout { builtin, ty } => {
                self.tag(1);
                self.tag(*builtin as u8);
                self.ty(*ty);
            }
            FunctionBuiltinValue::FieldOffset { ty, field } => {
                self.tag(2);
                self.ty(*ty);
                self.global_def(*field);
            }
            FunctionBuiltinValue::Int(value) => {
                self.tag(3);
                self.int_const(*value);
            }
        }
    }

    fn inline_asm(&mut self, asm: &FunctionInlineAsm) {
        self.builder.write_str(&asm.code);
        self.len(asm.inputs.len());
        for input in &asm.inputs {
            self.builder.write_str(&input.constraint);
            self.expr(&input.value);
        }
        self.len(asm.outputs.len());
        for output in &asm.outputs {
            self.builder.write_str(&output.constraint);
            self.place(&output.place);
        }
        self.len(asm.clobbers.len());
        for clobber in &asm.clobbers {
            self.builder.write_str(clobber);
        }
        self.len(asm.options.len());
        for option in &asm.options {
            self.tag(*option as u8);
        }
    }

    fn atomic(&mut self, atomic: &FunctionAtomic) {
        match atomic {
            FunctionAtomic::Load { ty, ptr, order } => {
                self.tag(0);
                self.ty(*ty);
                self.expr(ptr);
                self.tag(*order as u8);
            }
            FunctionAtomic::Store {
                ty,
                ptr,
                value,
                order,
            } => {
                self.tag(1);
                self.ty(*ty);
                self.expr(ptr);
                self.expr(value);
                self.tag(*order as u8);
            }
            FunctionAtomic::Rmw {
                ty,
                ptr,
                op,
                value,
                order,
            } => {
                self.tag(2);
                self.ty(*ty);
                self.expr(ptr);
                self.tag(*op as u8);
                self.expr(value);
                self.tag(*order as u8);
            }
            FunctionAtomic::Cmpxchg {
                ty,
                ptr,
                expected,
                desired,
                success,
                failure,
                weak,
            } => {
                self.tag(3);
                self.ty(*ty);
                self.expr(ptr);
                self.expr(expected);
                self.expr(desired);
                self.tag(*success as u8);
                self.tag(*failure as u8);
                self.bool(*weak);
            }
            FunctionAtomic::Fence { order } => {
                self.tag(4);
                self.tag(*order as u8);
            }
        }
    }

    fn function_fields(&mut self, fields: &[FunctionFieldInit]) {
        self.len(fields.len());
        for field in fields {
            self.function_field(field);
        }
    }

    fn function_field(&mut self, field: &FunctionFieldInit) {
        self.optional_global_def(field.field);
        self.expr(&field.value);
    }

    fn callee(&mut self, callee: &FunctionCallee) {
        match callee {
            FunctionCallee::Tracked { callee, location } => {
                self.tag(12);
                self.builder.write_str(&location.file);
                self.u32(location.line);
                self.u32(location.column);
                self.callee(callee);
            }
            FunctionCallee::ClosureEntry { closure_id, state } => {
                self.tag(10);
                self.global_def(closure_id.owner);
                self.u32(closure_id.ordinal);
                self.expr(state);
            }
            FunctionCallee::Function(def_id) => {
                self.tag(0);
                self.global_def(*def_id);
            }
            FunctionCallee::FunctionInstance {
                def_id,
                arg_module_id,
                self_arg,
                args,
                const_args,
            } => {
                self.tag(1);
                self.global_def(*def_id);
                self.module_id(*arg_module_id);
                self.optional_ty(*self_arg);
                self.types(args);
                self.const_args(const_args);
            }
            FunctionCallee::Method {
                def_id,
                arg_module_id,
                self_arg,
                args,
                const_args,
                receiver_kind,
                receiver,
            } => {
                self.tag(2);
                self.global_def(*def_id);
                self.module_id(*arg_module_id);
                self.optional_ty(*self_arg);
                self.types(args);
                self.const_args(const_args);
                self.receiver(*receiver_kind);
                self.expr(receiver);
            }
            FunctionCallee::TraitMethod {
                trait_id,
                method_id,
                method_name,
                self_ty,
                trait_args,
                trait_const_args,
                args,
                const_args,
                receiver_kind,
                receiver,
            } => {
                self.tag(3);
                self.global_def(*trait_id);
                self.global_def(*method_id);
                self.symbol(*method_name);
                self.ty(*self_ty);
                self.types(trait_args);
                self.const_args(trait_const_args);
                self.types(args);
                self.const_args(const_args);
                self.receiver(*receiver_kind);
                self.expr(receiver);
            }
            FunctionCallee::TraitAssociatedFunction {
                trait_id,
                method_id,
                method_name,
                self_ty,
                trait_args,
                trait_const_args,
                args,
                const_args,
            } => {
                self.tag(4);
                self.global_def(*trait_id);
                self.global_def(*method_id);
                self.symbol(*method_name);
                self.ty(*self_ty);
                self.types(trait_args);
                self.const_args(trait_const_args);
                self.types(args);
                self.const_args(const_args);
            }
            FunctionCallee::DynamicTraitMethod {
                object_ty,
                trait_id,
                method_id,
                method_name,
                trait_args,
                trait_const_args,
                slot,
                params,
                return_type,
                receiver_kind,
                receiver,
            } => {
                self.tag(5);
                self.ty(*object_ty);
                self.trait_id(*trait_id);
                self.global_def(*method_id);
                self.symbol(*method_name);
                self.types(trait_args);
                self.const_args(trait_const_args);
                self.usize(*slot);
                self.types(params);
                self.ty(*return_type);
                self.receiver(*receiver_kind);
                self.expr(receiver);
            }
            FunctionCallee::BuiltinMethod {
                method,
                self_ty,
                receiver,
            } => {
                self.tag(6);
                self.tag(*method as u8);
                self.ty(*self_ty);
                self.expr(receiver);
            }
            FunctionCallee::BuiltinTraitMethodCall {
                trait_id,
                method,
                self_ty,
                trait_args,
                receiver,
            } => {
                self.tag(7);
                self.tag(*trait_id as u8);
                self.tag(*method as u8);
                self.ty(*self_ty);
                self.types(trait_args);
                self.expr(receiver);
            }
            FunctionCallee::BuiltinOperator(operator) => {
                self.tag(8);
                self.tag(operator.trait_id as u8);
                match operator.op {
                    FunctionBuiltinOperatorOp::Unary(op) => {
                        self.tag(0);
                        self.unary(op);
                    }
                    FunctionBuiltinOperatorOp::Binary(op) => {
                        self.tag(1);
                        self.binary(op);
                    }
                }
            }
            FunctionCallee::FunctionPointer(expr) => {
                self.tag(9);
                self.expr(expr);
            }
            FunctionCallee::Callable(expr) => {
                self.tag(11);
                self.expr(expr);
            }
        }
    }

    fn place(&mut self, place: &FunctionPlace) {
        self.ty(place.ty);
        match &place.base {
            FunctionPlaceBase::Local(local) => {
                self.tag(0);
                self.local(*local);
            }
            FunctionPlaceBase::Global(def_id) => {
                self.tag(1);
                self.global_def(*def_id);
            }
            FunctionPlaceBase::GlobalInstance {
                def_id,
                arg_module_id,
                args,
                const_args,
            } => {
                self.tag(2);
                self.global_def(*def_id);
                self.module_id(*arg_module_id);
                self.types(args);
                self.const_args(const_args);
            }
            FunctionPlaceBase::Deref(expr) => {
                self.tag(3);
                self.expr(expr);
            }
            FunctionPlaceBase::Error => self.tag(4),
        }
        self.len(place.elems.len());
        for elem in &place.elems {
            match elem {
                FunctionPlaceElem::Field(def_id) => {
                    self.tag(0);
                    self.global_def(*def_id);
                }
                FunctionPlaceElem::Index(expr) => {
                    self.tag(1);
                    self.expr(expr);
                }
                FunctionPlaceElem::Error => self.tag(2),
                FunctionPlaceElem::TupleField(index) => {
                    self.tag(3);
                    self.usize(*index);
                }
            }
        }
    }

    fn ty(&mut self, ty: InternedTyId) {
        if let Some(kind) = self.index.ty_kind(ty) {
            self.ty_kind(kind);
            self.optional_type_layout(self.index.type_layout(ty));
        } else {
            // Reserve a tag outside the valid TyKind range so stale handles
            // remain distinguishable without aborting fingerprint generation.
            self.tag(u8::MAX);
            self.u32(ty.index.index());
            self.optional_type_layout(None);
        }
    }

    fn ty_kind(&mut self, kind: &TyKind) {
        match kind {
            TyKind::Error => self.tag(0),
            TyKind::ConstOnly => self.tag(1),
            TyKind::Primitive(primitive) => {
                self.tag(2);
                self.tag(*primitive as u8);
            }
            TyKind::Pointer { is_readonly, elem } => {
                self.tag(3);
                self.bool(*is_readonly);
                self.ty(*elem);
            }
            TyKind::VolatilePointer { is_readonly, elem } => {
                self.tag(4);
                self.bool(*is_readonly);
                self.ty(*elem);
            }
            TyKind::Slice { is_readonly, elem } => {
                self.tag(5);
                self.bool(*is_readonly);
                self.ty(*elem);
            }
            TyKind::SlicePointee { elem } => {
                self.tag(6);
                self.ty(*elem);
            }
            TyKind::Array { len, elem } => {
                self.tag(7);
                self.array_len(len);
                self.ty(*elem);
            }
            TyKind::Vector { elem, lanes } => {
                self.tag(8);
                self.tag(*elem as u8);
                self.u32(*lanes);
            }
            TyKind::Range { kind, bound } => {
                self.tag(9);
                self.tag(*kind as u8);
                self.optional_ty(*bound);
            }
            TyKind::FunctionPointer {
                params,
                return_type,
                is_variadic,
                abi,
            } => {
                self.tag(10);
                self.types(params);
                self.ty(*return_type);
                self.bool(*is_variadic);
                self.tag(match abi {
                    nia_ty::FunctionPointerAbi::Nia => 0,
                    nia_ty::FunctionPointerAbi::C => 1,
                });
            }
            TyKind::Optional { elem } => {
                self.tag(11);
                self.ty(*elem);
            }
            TyKind::ErrorUnion { error, value } => {
                self.tag(12);
                self.ty(*error);
                self.ty(*value);
            }
            TyKind::Nominal {
                def_id,
                args,
                const_args,
            } => {
                self.tag(13);
                self.global_def(*def_id);
                self.types(args);
                self.const_args(const_args);
            }
            TyKind::BuiltinType(builtin) => {
                self.tag(14);
                self.tag(*builtin as u8);
            }
            TyKind::BuiltinTrait { trait_id, args } => {
                self.tag(15);
                self.tag(*trait_id as u8);
                self.types(args);
            }
            TyKind::TraitObject {
                is_readonly,
                trait_id,
                trait_args,
                trait_const_args,
                associated_type_bindings,
            } => {
                self.tag(16);
                self.bool(*is_readonly);
                self.trait_object(
                    *trait_id,
                    trait_args,
                    trait_const_args,
                    associated_type_bindings,
                );
            }
            TyKind::TraitObjectPointee {
                trait_id,
                trait_args,
                trait_const_args,
                associated_type_bindings,
            } => {
                self.tag(17);
                self.trait_object(
                    *trait_id,
                    trait_args,
                    trait_const_args,
                    associated_type_bindings,
                );
            }
            TyKind::Projection {
                self_ty,
                trait_id,
                trait_args,
                trait_const_args,
                name,
            } => {
                self.tag(18);
                self.ty(*self_ty);
                self.trait_id(*trait_id);
                self.types(trait_args);
                self.const_args(trait_const_args);
                self.symbol(*name);
            }
            TyKind::GenericParam(name) => {
                self.tag(19);
                self.symbol(*name);
            }
            TyKind::SelfParam => self.tag(20),
            TyKind::Opaque => self.tag(21),
            TyKind::Tuple(elems) => {
                self.tag(22);
                self.types(elems);
            }
            TyKind::ClosureState {
                closure_id,
                captures,
                params,
                return_type,
                owner_instance,
            } => {
                self.tag(23);
                self.global_def(closure_id.owner);
                self.u32(closure_id.ordinal);
                match owner_instance {
                    Some(owner) => {
                        self.tag(1);
                        self.module_id(owner.arg_module_id);
                        self.optional_ty(owner.self_arg);
                        self.types(&owner.args);
                        self.const_args(&owner.const_args);
                    }
                    None => self.tag(0),
                }
                self.types(captures);
                self.types(params);
                self.ty(*return_type);
            }
            TyKind::Callable {
                is_readonly,
                params,
                return_type,
            } => {
                self.tag(24);
                self.bool(*is_readonly);
                self.types(params);
                self.ty(*return_type);
            }
            TyKind::CallablePointee {
                params,
                return_type,
            } => {
                self.tag(25);
                self.types(params);
                self.ty(*return_type);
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
                self.tag(26);
                self.global_def(*def_id);
                self.module_id(*arg_module_id);
                self.optional_ty(*self_arg);
                self.types(args);
                self.const_args(const_args);
                self.types(params);
                self.ty(*return_type);
                self.bool(*is_variadic);
            }
        }
    }

    fn trait_object(
        &mut self,
        trait_id: TraitId,
        trait_args: &[InternedTyId],
        trait_const_args: &[ConstGenericArg],
        bindings: &[AssociatedTypeBindingTy],
    ) {
        self.trait_id(trait_id);
        self.types(trait_args);
        self.const_args(trait_const_args);
        self.len(bindings.len());
        for binding in bindings {
            match binding.trait_id {
                Some(trait_id) => {
                    self.tag(1);
                    self.trait_id(trait_id);
                }
                None => self.tag(0),
            }
            self.types(&binding.trait_args);
            self.const_args(&binding.trait_const_args);
            self.symbol(binding.name);
            self.ty(binding.ty);
        }
    }

    fn trait_id(&mut self, trait_id: TraitId) {
        match trait_id {
            TraitId::Source(def_id) => {
                self.tag(0);
                self.global_def(def_id);
            }
            TraitId::Builtin(builtin) => {
                self.tag(1);
                self.tag(builtin as u8);
            }
        }
    }

    fn types(&mut self, types: &[InternedTyId]) {
        self.len(types.len());
        for ty in types {
            self.ty(*ty);
        }
    }

    fn const_args(&mut self, args: &[ConstGenericArg]) {
        self.len(args.len());
        for arg in args {
            self.const_arg(arg);
        }
    }

    fn const_arg(&mut self, arg: &ConstGenericArg) {
        self.ty(arg.ty);
        match &arg.value {
            ConstGenericValue::Computation(expr) => {
                self.tag(6);
                self.const_computation(expr);
            }
            ConstGenericValue::GenericParam(name) => {
                self.tag(0);
                self.symbol(*name);
            }
            ConstGenericValue::ConstExpr(expr) => {
                self.tag(1);
                self.global_const_expr(expr.clone());
            }
            ConstGenericValue::Int(value) => {
                self.tag(2);
                self.int_const(*value);
            }
            ConstGenericValue::Bool(value) => {
                self.tag(3);
                self.bool(*value);
            }
            ConstGenericValue::Char(value) => {
                self.tag(4);
                self.u32(u32::from(*value));
            }
            ConstGenericValue::Layout { builtin, ty } => {
                self.tag(5);
                self.tag(*builtin as u8);
                self.ty(*ty);
            }
        }
    }

    fn array_len(&mut self, len: &ArrayLenTy) {
        match len {
            ArrayLenTy::Computation(expr) => {
                self.tag(5);
                self.const_computation(expr);
            }
            ArrayLenTy::Infer => self.tag(0),
            ArrayLenTy::GenericParam(name) => {
                self.tag(1);
                self.symbol(*name);
            }
            ArrayLenTy::ConstValue(value) => {
                self.tag(2);
                self.builder.write_u64(*value);
            }
            ArrayLenTy::ConstExpr(expr) => {
                self.tag(3);
                self.global_const_expr(expr.clone());
            }
            ArrayLenTy::Builtin { builtin, ty } => {
                self.tag(4);
                self.tag(*builtin as u8);
                self.ty(*ty);
            }
        }
    }

    fn const_computation(&mut self, expr: &nia_ty::ConstComputation) {
        use nia_ty::ConstComputationKind as C;
        match &expr.kind {
            C::AssociatedConst(projection) => {
                self.tag(9);
                match projection.trait_id {
                    nia_ids::TraitId::Source(def_id) => {
                        self.tag(0);
                        self.global_def(def_id);
                    }
                    nia_ids::TraitId::Builtin(trait_id) => {
                        self.tag(1);
                        self.builder.write_u64(u64::from(trait_id.stable_tag()));
                    }
                }
                self.symbol(projection.name);
                self.ty(projection.self_ty);
                self.len(projection.trait_args.len());
                for ty in &projection.trait_args {
                    self.ty(*ty);
                }
                self.len(projection.trait_const_args.len());
            }
            C::Unary { op, .. } => {
                self.tag(0);
                self.tag(*op as u8);
            }
            C::Binary { op, .. } => {
                self.tag(1);
                self.tag(*op as u8);
            }
            C::Cast(_) => self.tag(2),
            C::If { .. } => self.tag(3),
            C::ArrayList(values) => {
                self.tag(5);
                self.len(values.len());
            }
            C::ArrayRepeat { .. } => self.tag(6),
            C::Index { .. } => self.tag(7),
            C::Call {
                function,
                type_args,
                const_args,
                args,
            } => {
                self.tag(4);
                self.global_def(*function);
                self.len(type_args.len());
                for (name, ty) in type_args {
                    self.symbol(*name);
                    self.ty(*ty);
                }
                self.len(const_args.len());
                for (name, _) in const_args {
                    self.symbol(*name);
                }
                self.len(args.len());
            }
            C::Match { arms, .. } => {
                self.tag(8);
                self.len(arms.len());
                for arm in arms {
                    self.len(arm.patterns.len());
                    for pattern in &arm.patterns {
                        match pattern {
                            nia_ty::ConstPattern::Wildcard => self.tag(0),
                            nia_ty::ConstPattern::Value(_) => self.tag(1),
                            nia_ty::ConstPattern::Range { inclusive, .. } => {
                                self.tag(2);
                                self.bool(*inclusive);
                            }
                        }
                    }
                }
            }
            C::Fail(message) => {
                self.tag(10);
                self.builder.write_str(message);
            }
        }
        let operands = expr.operands();
        self.len(operands.len());
        for arg in operands {
            self.const_arg(arg);
        }
    }

    fn optional_static_init(&mut self, init: Option<&StaticInit>) {
        match init {
            Some(init) => {
                self.tag(1);
                self.static_init(init);
            }
            None => self.tag(0),
        }
    }

    fn static_init(&mut self, init: &StaticInit) {
        match init {
            StaticInit::Zero => self.tag(0),
            StaticInit::Int(value) => {
                self.tag(1);
                self.int_const(*value);
            }
            StaticInit::Float(value) => {
                self.tag(2);
                self.builder.write_str(value);
            }
            StaticInit::Bool(value) => {
                self.tag(3);
                self.bool(*value);
            }
            StaticInit::Char(value) => {
                self.tag(4);
                self.u32(*value);
            }
            StaticInit::Byte(value) => {
                self.tag(5);
                self.tag(*value);
            }
            StaticInit::Chars(values) => {
                self.tag(6);
                self.u32s(values);
            }
            StaticInit::Bytes(values) => {
                self.tag(7);
                self.builder.write_bytes(values);
            }
            StaticInit::Array(values) => {
                self.tag(8);
                self.len(values.len());
                for value in values {
                    self.static_init(value);
                }
            }
            StaticInit::Vector(values) => {
                self.tag(14);
                self.len(values.len());
                for value in values {
                    self.static_init(value);
                }
            }
            StaticInit::Tuple(values) => {
                self.tag(15);
                self.len(values.len());
                for value in values {
                    self.static_init(value);
                }
            }
            StaticInit::Repeat { value, count } => {
                self.tag(9);
                self.static_init(value);
                self.builder.write_u64(*count);
            }
            StaticInit::Struct(fields) => {
                self.tag(10);
                self.len(fields.len());
                for field in fields {
                    self.optional_global_def(field.field);
                    self.static_init(&field.value);
                }
            }
            StaticInit::NullPtr => self.tag(11),
            StaticInit::AddrOfData(data) => {
                self.tag(12);
                self.static_data_address(data);
            }
            StaticInit::Slice { data, len } => {
                self.tag(14);
                self.static_data_address(data);
                self.builder.write_u64(*len);
            }
            StaticInit::AddrOfFunction {
                function,
                args,
                const_args,
            } => {
                self.tag(13);
                self.global_def(*function);
                self.types(args);
                self.const_args(const_args);
            }
        }
    }

    fn static_data_address(&mut self, data: &StaticDataAddress) {
        match data {
            StaticDataAddress::Global { global, path } => {
                self.tag(0);
                self.global_def(*global);
                self.len(path.len());
                for elem in path {
                    match elem {
                        StaticAddressElem::Field(field) => {
                            self.tag(0);
                            self.global_def(*field);
                        }
                        StaticAddressElem::Index(index) => {
                            self.tag(1);
                            self.builder.write_u64(*index);
                        }
                        StaticAddressElem::Error => self.tag(2),
                    }
                }
            }
            StaticDataAddress::Temporary { ty, value, mutable } => {
                self.tag(1);
                self.ty(*ty);
                self.static_init(value);
                self.bool(*mutable);
            }
        }
    }

    fn optional_struct_layout(&mut self, layout: Option<&StructLayout>) {
        match layout {
            Some(layout) => {
                self.tag(1);
                self.type_layout(&layout.layout);
                self.len(layout.fields.len());
                for field in &layout.fields {
                    self.builder.write_u64(field.def_id.0);
                    self.builder.write_u64(field.offset);
                    self.type_layout(&field.layout);
                }
            }
            None => self.tag(0),
        }
    }

    fn optional_type_layout(&mut self, layout: Option<&TypeLayout>) {
        match layout {
            Some(layout) => {
                self.tag(1);
                self.type_layout(layout);
            }
            None => self.tag(0),
        }
    }

    fn type_layout(&mut self, layout: &TypeLayout) {
        self.builder.write_u64(layout.size);
        self.builder.write_u64(layout.align);
    }

    fn int_const(&mut self, value: IntConst) {
        self.u128(value.bits());
        self.bool(value.is_signed());
    }

    fn optional_expr(&mut self, expr: Option<&FunctionExpr>) {
        match expr {
            Some(expr) => {
                self.tag(1);
                self.expr(expr);
            }
            None => self.tag(0),
        }
    }

    fn exprs(&mut self, exprs: &[FunctionExpr]) {
        self.len(exprs.len());
        for expr in exprs {
            self.expr(expr);
        }
    }

    fn symbols(&mut self, symbols: &[nia_symbol::SymbolId]) {
        self.len(symbols.len());
        for symbol in symbols {
            self.symbol(*symbol);
        }
    }

    fn optional_ty(&mut self, ty: Option<InternedTyId>) {
        match ty {
            Some(ty) => {
                self.tag(1);
                self.ty(ty);
            }
            None => self.tag(0),
        }
    }

    fn optional_global_def(&mut self, def_id: Option<GlobalDefId>) {
        match def_id {
            Some(def_id) => {
                self.tag(1);
                self.global_def(def_id);
            }
            None => self.tag(0),
        }
    }

    fn optional_local(&mut self, local: Option<nia_ids::LocalId>) {
        match local {
            Some(local) => {
                self.tag(1);
                self.local(local);
            }
            None => self.tag(0),
        }
    }

    fn optional_symbol(&mut self, symbol: Option<nia_symbol::SymbolId>) {
        match symbol {
            Some(symbol) => {
                self.tag(1);
                self.symbol(symbol);
            }
            None => self.tag(0),
        }
    }

    fn optional_receiver(&mut self, receiver: Option<ReceiverKind>) {
        match receiver {
            Some(receiver) => {
                self.tag(1);
                self.receiver(receiver);
            }
            None => self.tag(0),
        }
    }

    fn receiver(&mut self, receiver: ReceiverKind) {
        self.tag(receiver as u8);
    }

    fn local(&mut self, local: nia_ids::LocalId) {
        self.u32(local.0);
    }

    fn block_id(&mut self, block: FunctionBlockId) {
        self.u32(block.0);
    }

    fn optional_block(&mut self, block: Option<FunctionBlockId>) {
        match block {
            Some(block) => {
                self.tag(1);
                self.block_id(block);
            }
            None => self.tag(0),
        }
    }

    fn scope_id(&mut self, scope: FunctionScopeId) {
        self.u32(scope.0);
    }

    fn u32s(&mut self, values: &[u32]) {
        self.len(values.len());
        for value in values {
            self.u32(*value);
        }
    }

    fn unary(&mut self, op: UnaryOp) {
        self.tag(op as u8);
    }

    fn binary(&mut self, op: BinaryOp) {
        self.tag(op as u8);
    }

    fn assign(&mut self, op: AssignOp) {
        self.tag(op as u8);
    }
}

pub(super) fn write_toolchain_identity(
    builder: &mut QueryFingerprintBuilder,
    identity: nia_toolchain::ToolchainIdentityFingerprint,
) {
    for part in identity.parts() {
        builder.write_u64(part);
    }
}

pub(super) fn write_optimization(
    builder: &mut QueryFingerprintBuilder,
    policy: OptimizationPolicy,
) {
    builder.write_u8(match policy.level {
        NiaOptimizationLevel::O0 => 0,
        NiaOptimizationLevel::O1 => 1,
        NiaOptimizationLevel::O2 => 2,
        NiaOptimizationLevel::O3 => 3,
        NiaOptimizationLevel::Os => 4,
        NiaOptimizationLevel::Oz => 5,
    });
    for depth in [
        policy.simplify_cfg,
        policy.const_fold,
        policy.dead_code_elim,
        policy.local_copy_prop,
    ] {
        builder.write_u8(match depth {
            OptimizationDepth::Disabled => 0,
            OptimizationDepth::Required => 1,
            OptimizationDepth::Cheap => 2,
            OptimizationDepth::Full => 3,
            OptimizationDepth::Aggressive => 4,
        });
    }
    builder.write_u8(match policy.inline_threshold {
        InlineThreshold::Never => 0,
        InlineThreshold::Minimal => 1,
        InlineThreshold::Size => 2,
        InlineThreshold::Small => 3,
        InlineThreshold::Normal => 4,
        InlineThreshold::Aggressive => 5,
    });
    builder.write_u8(match policy.specialize_generics {
        SpecializationPolicy::RequiredOnly => 0,
        SpecializationPolicy::SizeAware => 1,
        SpecializationPolicy::Normal => 2,
        SpecializationPolicy::Aggressive => 3,
    });
    builder.write_u8(u8::from(policy.dedup_monomorphized_instances));
    builder.write_u8(u8::from(policy.prefer_size));
}

pub(super) fn write_target_identity(
    builder: &mut QueryFingerprintBuilder,
    identity: &TargetMachineIdentity,
) {
    builder.write_str(&identity.triple);
    builder.write_str(&identity.cpu);
    builder.write_str(&identity.features);
    builder.write_u8(match identity.relocation_model {
        nia_llvm::target::TargetRelocationModel::Pic => 0,
        nia_llvm::target::TargetRelocationModel::Static => 1,
        nia_llvm::target::TargetRelocationModel::DynamicNoPic => 2,
    });
    builder.write_u8(match identity.code_model {
        nia_llvm::target::TargetCodeModel::Default => 0,
        nia_llvm::target::TargetCodeModel::Small => 1,
        nia_llvm::target::TargetCodeModel::Large => 2,
    });
    builder.write_str(nia_llvm::target::OBJECT_SECTION_LAYOUT);
}

const fn llvm_sys_version() -> u64 {
    nia_compat::abi::LLVM_CODEGEN
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use crate::declaration_membership::CodegenDeclarationMembershipBuild;
    use nia_ids::{ClosureId, DefId, GlobalDefId, LocalId, ModuleIdAllocator, TypeStoreIndex};
    use nia_layout::{TargetDataLayout, TypeLayout};
    use nia_source::SourceIdentity;
    use nia_span::Span;
    use nia_symbol::SymbolId;
    use nia_ty::{PrimitiveTy, TypeStore};

    use super::*;

    trait TestTypeStoreAppend {
        fn test_intern(&self, kind: TyKind) -> InternedTyId;
        fn test_primitive(&self, primitive: PrimitiveTy) -> InternedTyId;
    }

    impl TestTypeStoreAppend for nia_ty::TypeStoreAppend {
        fn test_intern(&self, kind: TyKind) -> InternedTyId {
            self.intern(kind).expect("intern fingerprint test type")
        }

        fn test_primitive(&self, primitive: PrimitiveTy) -> InternedTyId {
            self.primitive(primitive)
                .expect("intern primitive fingerprint test type")
        }
    }

    struct Fixture {
        index: Arc<ProgramIndex>,
        partition: CodegenPartition,
        owners: BackendModuleOwnerDirectory,
    }

    fn module_with_global(
        module_id: ModuleId,
        identity: &str,
        ty: InternedTyId,
        init: i128,
    ) -> BackendModule {
        BackendModule {
            id: module_id,
            source_identity: SourceIdentity::new(identity),
            symbol_package_identity: "test/package@0".into(),
            name: identity.to_string(),
            trap_locations: None,
            const_eval: BackendConstFacts::default(),
            layouts: BackendLayouts {
                target: TargetDataLayout::LP64,
                types: vec![(ty, TypeLayout { size: 4, align: 4 })],
                structs: Vec::new(),
                unions: Vec::new(),
                enums: Vec::new(),
                enum_instances: Vec::new(),
                struct_instances: Vec::new(),
                union_instances: Vec::new(),
            },
            structs: Vec::new(),
            unions: Vec::new(),
            struct_instances: Vec::new(),
            union_instances: Vec::new(),
            enums: Vec::new(),
            globals: vec![BackendGlobal {
                def_id: GlobalDefId {
                    module_id,
                    def_id: DefId(0),
                },
                name: SymbolId::EMPTY,
                linkage: BackendLinkage::Nia,
                ty,
                is_let: true,
                init: Some(StaticInit::Int(IntConst::signed(init))),
                span: Span::default(),
            }],
            global_instances: Vec::new(),
            functions: Vec::new(),
            function_instances: Vec::new(),
            closure_entries: Vec::new(),
            trait_object_vtables: Vec::new(),
            generic_instantiations: Vec::new(),
        }
    }

    fn declaration_module(
        module_id: ModuleId,
        identity: &str,
        types: Vec<(InternedTyId, TypeLayout)>,
        return_type: InternedTyId,
    ) -> BackendModule {
        BackendModule {
            id: module_id,
            source_identity: SourceIdentity::new(identity),
            symbol_package_identity: "test/package@0".into(),
            name: identity.to_string(),
            trap_locations: None,
            const_eval: BackendConstFacts::default(),
            layouts: BackendLayouts {
                target: TargetDataLayout::LP64,
                types,
                structs: Vec::new(),
                unions: Vec::new(),
                enums: Vec::new(),
                enum_instances: Vec::new(),
                struct_instances: Vec::new(),
                union_instances: Vec::new(),
            },
            structs: Vec::new(),
            unions: Vec::new(),
            struct_instances: Vec::new(),
            union_instances: Vec::new(),
            enums: Vec::new(),
            globals: Vec::new(),
            global_instances: Vec::new(),
            functions: vec![BackendFunction {
                def_id: GlobalDefId {
                    module_id,
                    def_id: DefId(0),
                },
                name: SymbolId::EMPTY,
                linkage: BackendLinkage::ExternImport {
                    symbol: "foreign_value".to_string(),
                },
                generics: Vec::new(),
                params: Vec::new(),
                return_type,
                is_variadic: false,
                attributes: Vec::new(),
                local_names: Default::default(),
                function_body: None,
                span: Span::default(),
            }],
            function_instances: Vec::new(),
            closure_entries: Vec::new(),
            trait_object_vtables: Vec::new(),
            generic_instantiations: Vec::new(),
        }
    }

    fn fixture(program: BackendProgram, type_store: TypeStore, owner: &str) -> Fixture {
        let owners = BackendModuleOwnerDirectory::from_modules(&program.modules)
            .expect("build backend owner directory");
        let plan = program
            .codegen_partition_plan()
            .expect("plan backend program");
        let partition = plan
            .partitions()
            .iter()
            .find(|partition| {
                matches!(
                    &partition.key,
                    CodegenUnitKey::SourceModule { source_identity, .. }
                        if source_identity.normalized_path() == owner
                )
            })
            .expect("owner partition")
            .clone();
        let (index, mut publisher) =
            ProgramIndex::new(program.module_store(), Arc::new(type_store));
        for module_id in index.module_ids().to_vec() {
            publisher.publish(module_id).expect("publish module");
        }
        Fixture {
            index,
            partition,
            owners,
        }
    }

    fn declarations(fixture: &Fixture) -> CodegenDeclarationMembership {
        let CodegenDeclarationMembershipBuild::Ready(declarations) =
            CodegenDeclarationMembership::build(
                &fixture.partition,
                &fixture.index,
                &fixture.owners,
            )
            .expect("build declaration membership")
        else {
            panic!("complete fingerprint fixture produced pending declaration membership")
        };
        *declarations
    }

    fn ir_fingerprints(
        fixture: &Fixture,
        options: LlvmCodegenOptions,
    ) -> CodegenUnitFingerprintSet {
        let declarations = declarations(fixture);
        source_unit_fingerprint(
            &fixture.partition,
            &declarations,
            &fixture.index,
            options,
            ArtifactTarget::LlvmIr,
        )
        .expect("valid fingerprint fixture")
    }

    #[test]
    fn linkage_fingerprint_distinguishes_imports_from_exports() {
        let module_id = ModuleIdAllocator::new()
            .expect("create module ID allocator")
            .allocate()
            .expect("allocate module ID");
        let store = TypeStore::new().expect("create type store");
        let ty = store
            .append_for_module(module_id)
            .test_primitive(PrimitiveTy::I32);
        let fixture = fixture(
            BackendProgram {
                modules: vec![module_with_global(module_id, "main.nia", ty, 0)]
                    .try_into()
                    .expect("build backend modules"),
            },
            store,
            "main.nia",
        );
        let fingerprint = |linkage: BackendLinkage| {
            let mut encoder = Encoder::new(TEST_EXPRESSION_DOMAIN, &fixture.index);
            encoder.linkage(&linkage);
            encoder.finish()
        };

        assert_ne!(
            fingerprint(BackendLinkage::ExternImport {
                symbol: "shared".into(),
            }),
            fingerprint(BackendLinkage::ExternExport {
                symbol: "shared".into(),
                section: None,
            })
        );
        // The section a definition is placed in is part of its object.
        assert_ne!(
            fingerprint(BackendLinkage::ExternExport {
                symbol: "shared".into(),
                section: None,
            }),
            fingerprint(BackendLinkage::ExternExport {
                symbol: "shared".into(),
                section: Some(".vectors".into()),
            })
        );
    }

    #[test]
    fn encoder_recovers_missing_module_and_type_handles() {
        let module_ids = ModuleIdAllocator::new().expect("create module ID allocator");
        let missing_module = module_ids.allocate().expect("allocate module ID");
        let store = TypeStore::new().expect("create type store");
        let missing_type = InternedTyId::new(store.id(), TypeStoreIndex::from_store_index(77));
        let modules = Arc::new(
            nia_backend_ir::BackendModuleStore::new([]).expect("create backend module store"),
        );
        let (index, _publisher) = ProgramIndex::new(modules, Arc::new(store));

        let mut first = Encoder::new(TEST_EXPRESSION_DOMAIN, &index);
        first.module_id(missing_module);
        first.ty(missing_type);
        let first = first.finish();
        let mut second = Encoder::new(TEST_EXPRESSION_DOMAIN, &index);
        second.module_id(missing_module);
        second.ty(missing_type);
        let second = second.finish();

        assert_eq!(first, second);
    }

    #[test]
    fn fingerprint_rejects_stale_declaration_membership() {
        let modules = ModuleIdAllocator::new().expect("create module ID allocator");
        let module_id = modules.allocate().expect("allocate module ID");
        let store = TypeStore::new().expect("create type store");
        let ty = store
            .append_for_module(module_id)
            .test_primitive(PrimitiveTy::I32);
        let fixture = fixture(
            BackendProgram {
                modules: vec![module_with_global(module_id, "stale.nia", ty, 0)]
                    .try_into()
                    .expect("build backend modules"),
            },
            store,
            "stale.nia",
        );
        let mut declarations = declarations(&fixture);
        declarations.functions.push(GlobalDefId {
            module_id,
            def_id: DefId(99),
        });

        let diagnostics = source_unit_fingerprint(
            &fixture.partition,
            &declarations,
            &fixture.index,
            LlvmCodegenOptions::default(),
            ArtifactTarget::LlvmIr,
        )
        .expect_err("stale declarations must be diagnosed");
        assert_eq!(diagnostics.len(), 1);
        assert!(diagnostics[0].summary.contains("references function"));
    }

    fn ir_fingerprint(fixture: &Fixture, options: LlvmCodegenOptions) -> CodegenUnitFingerprint {
        ir_fingerprints(fixture, options).fingerprint
    }

    fn dependencies(fixture: &Fixture) -> CodegenUnitDependencies {
        declarations(fixture).dependencies
    }

    fn expr_fingerprint(index: &ProgramIndex, expr: &FunctionExpr) -> CodegenUnitFingerprint {
        let mut encoder = Encoder::new(TEST_EXPRESSION_DOMAIN, index);
        encoder.expr(expr);
        encoder.finish()
    }

    fn union_storage_expr(
        ty: InternedTyId,
        allocation_module: ModuleId,
        allocation_span: Span,
        offset: usize,
        pointee: u128,
    ) -> FunctionExpr {
        FunctionExpr {
            span: Span::default(),
            ty,
            kind: FunctionExprKind::UnionStorageLiteral {
                bytes: vec![None; 8],
                relocations: vec![FunctionUnionRelocation {
                    offset,
                    width: 8,
                    allocation: PromotedAllocationId::new(allocation_module, allocation_span),
                    pointee: Box::new(FunctionExpr {
                        span: allocation_span,
                        ty,
                        kind: FunctionExprKind::BuiltinValue(FunctionBuiltinValue::Int(
                            IntConst::unsigned(pointee),
                        )),
                    }),
                }],
            },
        }
    }

    fn relocation_fingerprint_fixture(
        main_id: ModuleId,
        origin_id: ModuleId,
    ) -> (Fixture, InternedTyId) {
        let store = TypeStore::new().expect("create type store");
        let ty = store
            .append_for_module(main_id)
            .test_primitive(PrimitiveTy::Usize);
        let fixture = fixture(
            BackendProgram {
                modules: vec![
                    module_with_global(main_id, "main.nia", ty, 1),
                    module_with_global(origin_id, "origin.nia", ty, 2),
                ]
                .try_into()
                .expect("build backend modules"),
            },
            store,
            "main.nia",
        );
        (fixture, ty)
    }

    #[test]
    fn union_relocation_fingerprint_uses_stable_source_identity() {
        let first_ids = ModuleIdAllocator::new().expect("create module ID allocator");
        let (first, first_ty) = relocation_fingerprint_fixture(
            first_ids.allocate().expect("allocate module ID"),
            first_ids.allocate().expect("allocate module ID"),
        );
        let second_ids = ModuleIdAllocator::new().expect("create module ID allocator");
        let _unused = second_ids.allocate().expect("allocate module ID");
        let (second, second_ty) = relocation_fingerprint_fixture(
            second_ids.allocate().expect("allocate module ID"),
            second_ids.allocate().expect("allocate module ID"),
        );
        let first_expr = union_storage_expr(
            first_ty,
            first.index.module_ids()[1],
            Span::new(10, 14),
            0,
            7,
        );
        let second_expr = union_storage_expr(
            second_ty,
            second.index.module_ids()[1],
            Span::new(10, 14),
            0,
            7,
        );

        assert_eq!(
            expr_fingerprint(&first.index, &first_expr),
            expr_fingerprint(&second.index, &second_expr),
        );
    }

    #[test]
    fn union_relocation_fingerprint_covers_identity_layout_and_pointee() {
        let ids = ModuleIdAllocator::new().expect("create module ID allocator");
        let (fixture, ty) = relocation_fingerprint_fixture(
            ids.allocate().expect("allocate module ID"),
            ids.allocate().expect("allocate module ID"),
        );
        let origin = fixture.index.module_ids()[1];
        let baseline = union_storage_expr(ty, origin, Span::new(10, 14), 0, 7);

        for changed in [
            union_storage_expr(ty, origin, Span::new(11, 14), 0, 7),
            union_storage_expr(ty, origin, Span::new(10, 14), 1, 7),
            union_storage_expr(ty, origin, Span::new(10, 14), 0, 8),
        ] {
            assert_ne!(
                expr_fingerprint(&fixture.index, &baseline),
                expr_fingerprint(&fixture.index, &changed),
            );
        }
    }

    #[test]
    fn declaration_dependencies_include_only_referenced_module_owners() {
        let ids = ModuleIdAllocator::new().expect("create module ID allocator");
        let main_id = ids.allocate().expect("allocate module ID");
        let foreign_id = ids.allocate().expect("allocate module ID");
        let unrelated_id = ids.allocate().expect("allocate module ID");
        let store = TypeStore::new().expect("create type store");
        let ty = store
            .append_for_module(main_id)
            .test_primitive(PrimitiveTy::I32);
        let foreign_def = GlobalDefId {
            module_id: foreign_id,
            def_id: DefId(0),
        };
        let mut main = module_with_global(main_id, "main.nia", ty, 1);
        main.globals[0].init = Some(StaticInit::AddrOfFunction {
            function: foreign_def,
            args: Vec::new(),
            const_args: Vec::new(),
        });
        let fixture = fixture(
            BackendProgram {
                modules: vec![
                    main,
                    declaration_module(
                        foreign_id,
                        "foreign.nia",
                        vec![(ty, TypeLayout { size: 4, align: 4 })],
                        ty,
                    ),
                    module_with_global(unrelated_id, "unrelated.nia", ty, 2),
                ]
                .try_into()
                .expect("build backend modules"),
            },
            store,
            "main.nia",
        );

        let dependencies = dependencies(&fixture);

        assert_eq!(dependencies.unit(), fixture.partition.id);
        assert_eq!(dependencies.modules(), &[main_id, foreign_id]);
        assert!(!dependencies.contains(unrelated_id));
    }

    #[test]
    fn declaration_dependencies_are_self_contained_without_foreign_refs() {
        let ids = ModuleIdAllocator::new().expect("create module ID allocator");
        let main_id = ids.allocate().expect("allocate module ID");
        let unrelated_id = ids.allocate().expect("allocate module ID");
        let store = TypeStore::new().expect("create type store");
        let ty = store
            .append_for_module(main_id)
            .test_primitive(PrimitiveTy::I32);
        let fixture = fixture(
            BackendProgram {
                modules: vec![
                    module_with_global(main_id, "main.nia", ty, 1),
                    module_with_global(unrelated_id, "unrelated.nia", ty, 2),
                ]
                .try_into()
                .expect("build backend modules"),
            },
            store,
            "main.nia",
        );

        let dependencies = dependencies(&fixture);

        assert_eq!(dependencies.unit(), fixture.partition.id);
        assert_eq!(dependencies.modules(), &[main_id]);
    }

    #[test]
    fn source_unit_fingerprint_ignores_session_local_handle_allocation() {
        let first_ids = ModuleIdAllocator::new().expect("create module ID allocator");
        let first_id = first_ids.allocate().expect("allocate module ID");
        let first_store = TypeStore::new().expect("create type store");
        let first_ty = first_store
            .append_for_module(first_id)
            .test_primitive(PrimitiveTy::I32);
        let first = fixture(
            BackendProgram {
                modules: vec![module_with_global(first_id, "main.nia", first_ty, 1)]
                    .try_into()
                    .expect("build backend modules"),
            },
            first_store,
            "main.nia",
        );

        let second_ids = ModuleIdAllocator::new().expect("create module ID allocator");
        let _unrelated = second_ids.allocate().expect("allocate module ID");
        let second_id = second_ids.allocate().expect("allocate module ID");
        let second_store = TypeStore::new().expect("create type store");
        let _unrelated_ty = second_store
            .append_for_module(second_id)
            .test_primitive(PrimitiveTy::U8);
        let second_ty = second_store
            .append_for_module(second_id)
            .test_primitive(PrimitiveTy::I32);
        let second = fixture(
            BackendProgram {
                modules: vec![module_with_global(second_id, "main.nia", second_ty, 1)]
                    .try_into()
                    .expect("build backend modules"),
            },
            second_store,
            "main.nia",
        );

        assert_eq!(
            ir_fingerprint(&first, LlvmCodegenOptions::default()),
            ir_fingerprint(&second, LlvmCodegenOptions::default())
        );
    }

    #[test]
    fn source_unit_fingerprint_is_independent_of_module_input_order() {
        let ids = ModuleIdAllocator::new().expect("create module ID allocator");
        let main_id = ids.allocate().expect("allocate module ID");
        let helper_id = ids.allocate().expect("allocate module ID");
        let store = TypeStore::new().expect("create type store");
        let ty = store
            .append_for_module(main_id)
            .test_primitive(PrimitiveTy::I32);
        let main = module_with_global(main_id, "main.nia", ty, 1);
        let helper = module_with_global(helper_id, "helper.nia", ty, 2);
        let first = fixture(
            BackendProgram {
                modules: vec![main, helper]
                    .try_into()
                    .expect("build backend modules"),
            },
            store,
            "main.nia",
        );

        let ids = ModuleIdAllocator::new().expect("create module ID allocator");
        let main_id = ids.allocate().expect("allocate module ID");
        let helper_id = ids.allocate().expect("allocate module ID");
        let store = TypeStore::new().expect("create type store");
        let ty = store
            .append_for_module(main_id)
            .test_primitive(PrimitiveTy::I32);
        let second = fixture(
            BackendProgram {
                modules: vec![
                    module_with_global(helper_id, "helper.nia", ty, 2),
                    module_with_global(main_id, "main.nia", ty, 1),
                ]
                .try_into()
                .expect("build backend modules"),
            },
            store,
            "main.nia",
        );

        assert_eq!(
            ir_fingerprint(&first, LlvmCodegenOptions::default()),
            ir_fingerprint(&second, LlvmCodegenOptions::default())
        );
    }

    #[test]
    fn source_unit_fingerprint_tracks_definition_and_ignores_span() {
        let ids = ModuleIdAllocator::new().expect("create module ID allocator");
        let module_id = ids.allocate().expect("allocate module ID");
        let store = TypeStore::new().expect("create type store");
        let ty = store
            .append_for_module(module_id)
            .test_primitive(PrimitiveTy::I32);
        let baseline = fixture(
            BackendProgram {
                modules: vec![module_with_global(module_id, "main.nia", ty, 1)]
                    .try_into()
                    .expect("build backend modules"),
            },
            store,
            "main.nia",
        );

        let ids = ModuleIdAllocator::new().expect("create module ID allocator");
        let module_id = ids.allocate().expect("allocate module ID");
        let store = TypeStore::new().expect("create type store");
        let ty = store
            .append_for_module(module_id)
            .test_primitive(PrimitiveTy::I32);
        let mut span_only_module = module_with_global(module_id, "main.nia", ty, 1);
        span_only_module.globals[0].span = Span::new(100, 200);
        let span_only = fixture(
            BackendProgram {
                modules: vec![span_only_module]
                    .try_into()
                    .expect("build backend modules"),
            },
            store,
            "main.nia",
        );

        let ids = ModuleIdAllocator::new().expect("create module ID allocator");
        let module_id = ids.allocate().expect("allocate module ID");
        let store = TypeStore::new().expect("create type store");
        let ty = store
            .append_for_module(module_id)
            .test_primitive(PrimitiveTy::I32);
        let changed = fixture(
            BackendProgram {
                modules: vec![module_with_global(module_id, "main.nia", ty, 2)]
                    .try_into()
                    .expect("build backend modules"),
            },
            store,
            "main.nia",
        );

        let baseline = ir_fingerprints(&baseline, LlvmCodegenOptions::default());
        assert_eq!(
            baseline,
            ir_fingerprints(&span_only, LlvmCodegenOptions::default())
        );
        let changed = ir_fingerprints(&changed, LlvmCodegenOptions::default());
        assert_ne!(baseline.fingerprint, changed.fingerprint);
        assert_ne!(
            baseline.components.definition,
            changed.components.definition
        );
        assert_eq!(baseline.components.policy, changed.components.policy);
        assert_eq!(
            baseline.components.declarations,
            changed.components.declarations
        );
        assert_eq!(baseline.components.target, changed.components.target);
    }

    #[test]
    fn source_unit_fingerprint_tracks_closure_entry_abi_and_body() {
        fn make(value: &str, span: Span) -> Fixture {
            let module_id = ModuleIdAllocator::new()
                .expect("create module ID allocator")
                .allocate()
                .expect("allocate module ID");
            let store = TypeStore::new().expect("create type store");
            let append = store.append_for_module(module_id);
            let i32_ty = append.test_primitive(PrimitiveTy::I32);
            let state_ty = append.test_intern(TyKind::ClosureState {
                closure_id: ClosureId {
                    owner: GlobalDefId {
                        module_id,
                        def_id: DefId(7),
                    },
                    ordinal: 0,
                },
                owner_instance: None,
                captures: Vec::new(),
                params: Vec::new(),
                return_type: i32_ty,
            });
            let state_pointer_ty = append.test_intern(TyKind::Pointer {
                is_readonly: true,
                elem: state_ty,
            });
            let closure_id = ClosureId {
                owner: GlobalDefId {
                    module_id,
                    def_id: DefId(7),
                },
                ordinal: 0,
            };
            let state_param = LocalId(0);
            let body = FunctionBody {
                span,
                locals: vec![FunctionLocal {
                    id: state_param,
                    name: LocalName::Anonymous,
                    kind: FunctionLocalKind::Param,
                    ty: state_pointer_ty,
                    span,
                }],
                scopes: vec![FunctionScope {
                    id: FunctionScopeId(0),
                    parent: None,
                    span,
                }],
                blocks: vec![FunctionBlock {
                    id: FunctionBlockId(0),
                    scope: FunctionScopeId(0),
                    span,
                    ops: Vec::new(),
                    terminator: FunctionTerminator::Tail {
                        value: Some(FunctionExpr {
                            span,
                            ty: i32_ty,
                            kind: FunctionExprKind::Integer(value.to_string()),
                        }),
                        span,
                    },
                }],
                entry: FunctionBlockId(0),
                ty: i32_ty,
            };
            let mut module = module_with_global(module_id, "main.nia", i32_ty, 1);
            module.functions.push(BackendFunction {
                def_id: closure_id.owner,
                name: SymbolId::EMPTY,
                linkage: BackendLinkage::ExternImport {
                    symbol: "closure_owner".to_string(),
                },
                generics: Vec::new(),
                params: Vec::new(),
                return_type: i32_ty,
                is_variadic: false,
                attributes: Vec::new(),
                local_names: Default::default(),
                function_body: None,
                span,
            });
            module.closure_entries.push(BackendClosureEntry {
                attributes: Vec::new(),
                key: BackendClosureEntryKey {
                    closure_id,
                    owner: BackendClosureEntryOwner::Source(closure_id.owner),
                },
                symbol: nia_mangle::mangle_derived_symbol_canonical(
                    "test/package@0",
                    nia_mangle::MangleModuleId::from_normalized_source_path("main.nia"),
                    "closure_fixture",
                    "closure_fixture",
                    nia_mangle::MangleSymbolKind::ClosureEntry,
                    ["ordinal:0".to_string()],
                )
                .expect("mangle closure fixture"),
                abi: BackendClosureEntryAbi {
                    state_type: state_ty,
                    state_pointer_type: state_pointer_ty,
                    params: Vec::new(),
                    return_type: i32_ty,
                },
                state_param,
                params: Vec::new(),
                local_names: Default::default(),
                function_body: body,
                span,
            });
            fixture(
                BackendProgram {
                    modules: vec![module].try_into().expect("build backend modules"),
                },
                store,
                "main.nia",
            )
        }

        let baseline = make("1", Span::default());
        assert_eq!(baseline.partition.closure_entry_definitions(), &[0]);
        let baseline = ir_fingerprints(&baseline, LlvmCodegenOptions::default());
        let span_only =
            ir_fingerprints(&make("1", Span::new(10, 20)), LlvmCodegenOptions::default());
        let changed = ir_fingerprints(&make("2", Span::default()), LlvmCodegenOptions::default());

        assert_eq!(baseline, span_only);
        assert_ne!(baseline.fingerprint, changed.fingerprint);
        assert_ne!(
            baseline.components.definition,
            changed.components.definition
        );
        assert_eq!(baseline.components.policy, changed.components.policy);
    }

    #[test]
    fn source_unit_fingerprint_ignores_unreferenced_cross_module_abi() {
        fn make(return_ty: PrimitiveTy) -> Fixture {
            let ids = ModuleIdAllocator::new().expect("create module ID allocator");
            let main_id = ids.allocate().expect("allocate module ID");
            let foreign_id = ids.allocate().expect("allocate module ID");
            let store = TypeStore::new().expect("create type store");
            let append = store.append_for_module(main_id);
            let i32_ty = append.test_primitive(PrimitiveTy::I32);
            let i64_ty = append.test_primitive(PrimitiveTy::I64);
            let selected = match return_ty {
                PrimitiveTy::I32 => i32_ty,
                PrimitiveTy::I64 => i64_ty,
                _ => unreachable!(),
            };
            fixture(
                BackendProgram {
                    modules: vec![
                        module_with_global(main_id, "main.nia", i32_ty, 1),
                        declaration_module(
                            foreign_id,
                            "foreign.nia",
                            vec![
                                (i32_ty, TypeLayout { size: 4, align: 4 }),
                                (i64_ty, TypeLayout { size: 8, align: 8 }),
                            ],
                            selected,
                        ),
                    ]
                    .try_into()
                    .expect("build backend modules"),
                },
                store,
                "main.nia",
            )
        }

        let baseline = make(PrimitiveTy::I32);
        let changed_abi = make(PrimitiveTy::I64);
        let baseline_fingerprints = ir_fingerprints(&baseline, LlvmCodegenOptions::default());
        let changed_abi = ir_fingerprints(&changed_abi, LlvmCodegenOptions::default());
        assert_eq!(baseline_fingerprints.fingerprint, changed_abi.fingerprint);
        assert_eq!(
            baseline_fingerprints.components.definition,
            changed_abi.components.definition
        );
        assert_eq!(
            baseline_fingerprints.components.declarations,
            changed_abi.components.declarations
        );
        let changed_optimization = ir_fingerprints(
            &baseline,
            LlvmCodegenOptions {
                optimization: NiaOptimizationLevel::O2.policy(),
                ..LlvmCodegenOptions::default()
            },
        );
        assert_ne!(
            baseline_fingerprints.fingerprint,
            changed_optimization.fingerprint
        );
        assert_ne!(
            baseline_fingerprints.components.policy,
            changed_optimization.components.policy
        );
        assert_eq!(
            baseline_fingerprints.components.definition,
            changed_optimization.components.definition
        );
        assert_eq!(
            baseline_fingerprints.components.declarations,
            changed_optimization.components.declarations
        );
        assert_eq!(
            baseline_fingerprints.components.target,
            changed_optimization.components.target
        );
    }

    #[test]
    fn source_unit_fingerprint_tracks_referenced_cross_module_abi() {
        fn make(return_ty: PrimitiveTy) -> Fixture {
            let ids = ModuleIdAllocator::new().expect("create module ID allocator");
            let main_id = ids.allocate().expect("allocate module ID");
            let foreign_id = ids.allocate().expect("allocate module ID");
            let store = TypeStore::new().expect("create type store");
            let append = store.append_for_module(main_id);
            let i32_ty = append.test_primitive(PrimitiveTy::I32);
            let i64_ty = append.test_primitive(PrimitiveTy::I64);
            let selected = match return_ty {
                PrimitiveTy::I32 => i32_ty,
                PrimitiveTy::I64 => i64_ty,
                _ => unreachable!(),
            };
            let foreign_def = GlobalDefId {
                module_id: foreign_id,
                def_id: DefId(0),
            };
            let mut main = module_with_global(main_id, "main.nia", i32_ty, 1);
            main.globals[0].init = Some(StaticInit::AddrOfFunction {
                function: foreign_def,
                args: Vec::new(),
                const_args: Vec::new(),
            });
            fixture(
                BackendProgram {
                    modules: vec![
                        main,
                        declaration_module(
                            foreign_id,
                            "foreign.nia",
                            vec![
                                (i32_ty, TypeLayout { size: 4, align: 4 }),
                                (i64_ty, TypeLayout { size: 8, align: 8 }),
                            ],
                            selected,
                        ),
                    ]
                    .try_into()
                    .expect("build backend modules"),
                },
                store,
                "main.nia",
            )
        }

        let baseline = ir_fingerprints(&make(PrimitiveTy::I32), LlvmCodegenOptions::default());
        let changed = ir_fingerprints(&make(PrimitiveTy::I64), LlvmCodegenOptions::default());

        assert_ne!(baseline.fingerprint, changed.fingerprint);
        assert_eq!(
            baseline.components.definition,
            changed.components.definition
        );
        assert_ne!(
            baseline.components.declarations,
            changed.components.declarations
        );
        assert_eq!(baseline.components.policy, changed.components.policy);
        assert_eq!(baseline.components.target, changed.components.target);
    }

    #[test]
    fn source_unit_fingerprint_ignores_foreign_parameter_local_type() {
        fn make(local_ty: PrimitiveTy) -> Fixture {
            let ids = ModuleIdAllocator::new().expect("create module ID allocator");
            let main_id = ids.allocate().expect("allocate module ID");
            let foreign_id = ids.allocate().expect("allocate module ID");
            let store = TypeStore::new().expect("create type store");
            let append = store.append_for_module(main_id);
            let i32_ty = append.test_primitive(PrimitiveTy::I32);
            let i64_ty = append.test_primitive(PrimitiveTy::I64);
            let selected = match local_ty {
                PrimitiveTy::I32 => i32_ty,
                PrimitiveTy::I64 => i64_ty,
                _ => unreachable!(),
            };
            let foreign_def = GlobalDefId {
                module_id: foreign_id,
                def_id: DefId(0),
            };
            let mut main = module_with_global(main_id, "main.nia", i32_ty, 1);
            main.globals[0].init = Some(StaticInit::AddrOfFunction {
                function: foreign_def,
                args: Vec::new(),
                const_args: Vec::new(),
            });
            let mut foreign = declaration_module(
                foreign_id,
                "foreign.nia",
                vec![
                    (i32_ty, TypeLayout { size: 4, align: 4 }),
                    (i64_ty, TypeLayout { size: 8, align: 8 }),
                ],
                i32_ty,
            );
            foreign.functions[0].params.push(BackendParam {
                local_id: None,
                name: None,
                receiver: None,
                passing_ty: i32_ty,
                local_ty: selected,
                span: Span::default(),
            });
            fixture(
                BackendProgram {
                    modules: vec![main, foreign]
                        .try_into()
                        .expect("build backend modules"),
                },
                store,
                "main.nia",
            )
        }

        assert_eq!(
            ir_fingerprints(&make(PrimitiveTy::I32), LlvmCodegenOptions::default()),
            ir_fingerprints(&make(PrimitiveTy::I64), LlvmCodegenOptions::default())
        );
    }

    #[test]
    fn builtin_fingerprints_distinguish_wide_runtime_dependencies() {
        let target = TargetMachineIdentity {
            triple: "i686-unknown-linux-gnu".to_string(),
            cpu: "generic".to_string(),
            features: String::new(),
            relocation_model: nia_llvm::target::TargetRelocationModel::Pic,
            code_model: nia_llvm::target::TargetCodeModel::Default,
        };
        let baseline = CompilerBuiltinSymbols::default();
        let variants = [
            CompilerBuiltinSymbols {
                u64_div_rem: true,
                ..baseline
            },
            CompilerBuiltinSymbols {
                i64_div_rem: true,
                ..baseline
            },
            CompilerBuiltinSymbols {
                u64_shifts: true,
                ..baseline
            },
            CompilerBuiltinSymbols {
                u128_shifts: true,
                ..baseline
            },
        ];
        let fingerprint = |symbols: &CompilerBuiltinSymbols| {
            compiler_builtins_fingerprint(symbols, LlvmCodegenOptions::default(), &target)
                .fingerprint
        };
        let mut distinct = std::collections::HashSet::new();
        distinct.insert(fingerprint(&baseline));
        for symbols in variants {
            assert!(distinct.insert(fingerprint(&symbols)), "{symbols:?}");
        }
    }

    #[test]
    fn native_object_fingerprint_tracks_exact_target_identity() {
        let ids = ModuleIdAllocator::new().expect("create module ID allocator");
        let module_id = ids.allocate().expect("allocate module ID");
        let store = TypeStore::new().expect("create type store");
        let ty = store
            .append_for_module(module_id)
            .test_primitive(PrimitiveTy::I32);
        let fixture = fixture(
            BackendProgram {
                modules: vec![module_with_global(module_id, "main.nia", ty, 1)]
                    .try_into()
                    .expect("build backend modules"),
            },
            store,
            "main.nia",
        );
        let target = TargetMachineIdentity {
            triple: "x86_64-unknown-linux-gnu".to_string(),
            cpu: "generic".to_string(),
            features: "+sse2".to_string(),
            relocation_model: nia_llvm::target::TargetRelocationModel::Pic,
            code_model: nia_llvm::target::TargetCodeModel::Default,
        };
        let changed_target = TargetMachineIdentity {
            features: "+sse2,+avx2".to_string(),
            ..target.clone()
        };
        let changed_relocation = TargetMachineIdentity {
            relocation_model: nia_llvm::target::TargetRelocationModel::Static,
            ..target.clone()
        };
        let changed_code_model = TargetMachineIdentity {
            code_model: nia_llvm::target::TargetCodeModel::Small,
            ..target.clone()
        };

        let declarations = declarations(&fixture);
        let baseline = source_unit_fingerprint(
            &fixture.partition,
            &declarations,
            &fixture.index,
            LlvmCodegenOptions::default(),
            ArtifactTarget::NativeObject(&target),
        )
        .expect("valid fingerprint fixture");
        let thin_lto = source_unit_fingerprint(
            &fixture.partition,
            &declarations,
            &fixture.index,
            LlvmCodegenOptions::default(),
            ArtifactTarget::LtoBitcode(crate::LtoMode::Thin, &target),
        )
        .expect("valid ThinLTO fingerprint fixture");
        let size_level = source_unit_fingerprint(
            &fixture.partition,
            &declarations,
            &fixture.index,
            LlvmCodegenOptions {
                optimization: nia_opt::NiaOptimizationLevel::Oz.policy(),
                ..LlvmCodegenOptions::default()
            },
            ArtifactTarget::NativeObject(&target),
        )
        .expect("valid size-level fingerprint fixture");
        assert_ne!(baseline.fingerprint, thin_lto.fingerprint);
        assert_ne!(baseline.components.policy, size_level.components.policy);
        assert_ne!(baseline.components.policy, thin_lto.components.policy);
        assert_ne!(baseline.components.target, thin_lto.components.target);
        assert_eq!(
            baseline.components.definition,
            thin_lto.components.definition
        );
        assert_eq!(
            baseline.components.declarations,
            thin_lto.components.declarations
        );
        let changed = source_unit_fingerprint(
            &fixture.partition,
            &declarations,
            &fixture.index,
            LlvmCodegenOptions::default(),
            ArtifactTarget::NativeObject(&changed_target),
        )
        .expect("valid fingerprint fixture");
        assert_ne!(baseline.fingerprint, changed.fingerprint);
        assert_ne!(baseline.components.target, changed.components.target);
        assert_eq!(baseline.components.policy, changed.components.policy);
        assert_eq!(
            baseline.components.definition,
            changed.components.definition
        );
        assert_eq!(
            baseline.components.declarations,
            changed.components.declarations
        );
        let changed_relocation_fingerprint = source_unit_fingerprint(
            &fixture.partition,
            &declarations,
            &fixture.index,
            LlvmCodegenOptions::default(),
            ArtifactTarget::NativeObject(&changed_relocation),
        )
        .expect("valid changed-relocation fingerprint fixture");
        assert_ne!(
            baseline.fingerprint,
            changed_relocation_fingerprint.fingerprint
        );
        assert_ne!(
            baseline.components.target,
            changed_relocation_fingerprint.components.target
        );
        let changed_code_model_fingerprint = source_unit_fingerprint(
            &fixture.partition,
            &declarations,
            &fixture.index,
            LlvmCodegenOptions::default(),
            ArtifactTarget::NativeObject(&changed_code_model),
        )
        .expect("valid changed-code-model fingerprint fixture");
        assert_ne!(
            baseline.fingerprint,
            changed_code_model_fingerprint.fingerprint
        );
        assert_ne!(
            baseline.components.target,
            changed_code_model_fingerprint.components.target
        );

        let changed_toolchain = source_unit_fingerprint(
            &fixture.partition,
            &declarations,
            &fixture.index,
            LlvmCodegenOptions {
                toolchain_identity: nia_toolchain::ToolchainIdentityFingerprint::from_parts([
                    9, 11,
                ]),
                ..LlvmCodegenOptions::default()
            },
            ArtifactTarget::NativeObject(&target),
        )
        .expect("valid fingerprint fixture");
        assert_ne!(baseline.fingerprint, changed_toolchain.fingerprint);
        assert_ne!(
            baseline.components.policy,
            changed_toolchain.components.policy
        );
        assert_eq!(
            baseline.components.definition,
            changed_toolchain.components.definition
        );
        assert_eq!(
            baseline.components.declarations,
            changed_toolchain.components.declarations
        );
        assert_eq!(
            baseline.components.target,
            changed_toolchain.components.target
        );
    }
}
