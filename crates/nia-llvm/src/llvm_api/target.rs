// SPDX-License-Identifier: GPL-3.0-or-later
//! Target machine wrapper for object emission.

use llvm_sys::core::{
    LLVMDisposeMemoryBuffer, LLVMDisposeMessage, LLVMGetBufferSize, LLVMGetBufferStart,
};
use llvm_sys::target::{
    LLVM_InitializeAllAsmParsers, LLVM_InitializeAllAsmPrinters, LLVM_InitializeAllTargetInfos,
    LLVM_InitializeAllTargetMCs, LLVM_InitializeAllTargets, LLVMABIAlignmentOfType,
    LLVMABISizeOfType, LLVMDisposeTargetData, LLVMOffsetOfElement, LLVMTargetDataRef,
};
use llvm_sys::target_machine::{
    LLVMCodeGenFileType, LLVMCodeGenOptLevel, LLVMCodeModel, LLVMCreateTargetDataLayout,
    LLVMCreateTargetMachine, LLVMDisposeTargetMachine, LLVMGetTargetFromTriple, LLVMRelocMode,
    LLVMTargetMachineEmitToMemoryBuffer, LLVMTargetMachineRef, LLVMTargetRef,
};
use std::ffi::CStr;
use std::ptr;
use std::slice;
use std::sync::OnceLock;

use super::{
    AsTypeRef, BasicType, LlvmError, LlvmResult, Module, OptimizationLevel, StructType, to_c_string,
};

unsafe extern "C" {
    fn nia_llvm_target_machine_use_object_sections(machine: LLVMTargetMachineRef);
}

#[derive(Debug)]
/// Owned LLVM target machine used to configure modules and emit objects.
pub struct TargetMachine {
    pub(super) raw: LLVMTargetMachineRef,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
/// Relocation model used when LLVM emits target objects.
pub enum TargetRelocationModel {
    /// Position-independent code suitable for static-pie and dynamic links.
    Pic,
    /// Fixed-address code with static relocations.
    Static,
    /// Dynamically loaded code without position-independent code.
    DynamicNoPic,
}

impl TargetRelocationModel {
    fn llvm(self) -> LLVMRelocMode {
        match self {
            Self::Pic => LLVMRelocMode::LLVMRelocPIC,
            Self::Static => LLVMRelocMode::LLVMRelocStatic,
            Self::DynamicNoPic => LLVMRelocMode::LLVMRelocDynamicNoPic,
        }
    }

    pub(crate) fn lto_tag(self) -> u32 {
        match self {
            Self::Static => 0,
            Self::Pic => 1,
            Self::DynamicNoPic => 2,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
/// Code model used when LLVM emits target objects.
pub enum TargetCodeModel {
    /// Let LLVM select the target's normal code model.
    Default,
    /// Use the target's small code model.
    Small,
    /// Use the target's large code model.
    Large,
}

impl TargetCodeModel {
    fn llvm(self) -> LLVMCodeModel {
        match self {
            Self::Default => LLVMCodeModel::LLVMCodeModelDefault,
            Self::Small => LLVMCodeModel::LLVMCodeModelSmall,
            Self::Large => LLVMCodeModel::LLVMCodeModelLarge,
        }
    }

    pub(crate) fn lto_tag(self) -> u32 {
        match self {
            Self::Default => u32::MAX,
            Self::Small => 1,
            Self::Large => 4,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
/// Stable inputs required to recreate a target machine for cached codegen.
pub struct TargetMachineIdentity {
    /// LLVM target triple, such as `x86_64-unknown-linux-gnu`.
    pub triple: String,
    /// CPU model passed to LLVM's target machine constructor.
    pub cpu: String,
    /// LLVM feature string, including enabled and disabled target features.
    pub features: String,
    /// Relocation model used for emitted objects.
    pub relocation_model: TargetRelocationModel,
    /// Code model used for emitted objects.
    pub code_model: TargetCodeModel,
}

impl TargetMachine {
    /// Names the machine for `triple` by its CPU model alone, with no
    /// further features, so an artifact runs on every processor that model
    /// describes rather than only on the build host.
    pub fn cpu_identity(triple: &str, cpu: &str) -> TargetMachineIdentity {
        TargetMachineIdentity {
            triple: triple.to_string(),
            cpu: cpu.to_string(),
            features: String::new(),
            relocation_model: TargetRelocationModel::Pic,
            code_model: TargetCodeModel::Default,
        }
    }

    /// Names the processor of the machine running the compiler, with every
    /// feature LLVM detects on it. The identity spells out the model and
    /// features, not "native", so artifacts built on two different machines
    /// never share a cache entry.
    pub fn host_identity(triple: &str) -> LlvmResult<TargetMachineIdentity> {
        let cpu = llvm_owned_string(unsafe { llvm_sys::target_machine::LLVMGetHostCPUName() })?;
        let features =
            llvm_owned_string(unsafe { llvm_sys::target_machine::LLVMGetHostCPUFeatures() })?;
        Ok(TargetMachineIdentity {
            features,
            ..Self::cpu_identity(triple, &cpu)
        })
    }

    /// Recreates a target machine from an exact previously captured identity.
    pub fn for_identity(
        identity: &TargetMachineIdentity,
        opt_level: OptimizationLevel,
    ) -> LlvmResult<Self> {
        Self::for_triple_with_models(
            &identity.triple,
            &identity.cpu,
            &identity.features,
            opt_level,
            identity.relocation_model,
            identity.code_model,
        )
    }

    /// Creates a target machine from explicit LLVM target inputs using Nia's
    /// default position-independent object contract.
    pub fn for_triple(
        triple: &str,
        cpu: &str,
        features: &str,
        opt_level: OptimizationLevel,
    ) -> LlvmResult<Self> {
        Self::for_triple_with_models(
            triple,
            cpu,
            features,
            opt_level,
            TargetRelocationModel::Pic,
            TargetCodeModel::Default,
        )
    }

    fn for_triple_with_models(
        triple: &str,
        cpu: &str,
        features: &str,
        opt_level: OptimizationLevel,
        relocation_model: TargetRelocationModel,
        code_model: TargetCodeModel,
    ) -> LlvmResult<Self> {
        initialize_targets();

        let triple_c = to_c_string(triple)?;
        let mut target: LLVMTargetRef = ptr::null_mut();
        let mut message = ptr::null_mut();
        let failed =
            unsafe { LLVMGetTargetFromTriple(triple_c.as_ptr(), &mut target, &mut message) } != 0;
        if failed {
            return Err(LlvmError::error(take_llvm_message(
                message,
                "LLVM failed to find target for triple",
            )));
        }
        if target.is_null() {
            dispose_llvm_message(message);
            return Err(LlvmError::error(format!(
                "LLVM returned no target for triple `{triple}`"
            )));
        }
        // The API documents the message as an error result, but retain full
        // ownership discipline if a future LLVM version supplies one together
        // with a successful target lookup.
        dispose_llvm_message(message);

        let cpu_c = to_c_string(cpu)?;
        let features_c = to_c_string(features)?;
        let machine = unsafe {
            LLVMCreateTargetMachine(
                target,
                triple_c.as_ptr(),
                cpu_c.as_ptr(),
                features_c.as_ptr(),
                codegen_opt_level(opt_level),
                relocation_model.llvm(),
                code_model.llvm(),
            )
        };
        if machine.is_null() {
            return Err(LlvmError::error(format!(
                "LLVM failed to create target machine for triple `{triple}`"
            )));
        }
        // SAFETY: `machine` is a live target machine that nothing else uses yet.
        unsafe { nia_llvm_target_machine_use_object_sections(machine) };
        Ok(Self { raw: machine })
    }

    /// Attach this machine's target layout and triple to `module`.
    ///
    /// A target data layout is part of the module/codegen contract, not an
    /// optional optimization hint. LLVM can return a null layout handle for a
    /// malformed or unusable target machine; surface that failure instead of
    /// allowing later size/alignment queries to observe a stale layout.
    pub fn configure_module<'ctx>(&self, module: &Module<'ctx>) -> LlvmResult<()> {
        let target_data = self.target_data()?;
        unsafe { module.set_data_layout_from_target(target_data.raw) };
        let triple = unsafe { llvm_sys::target_machine::LLVMGetTargetMachineTriple(self.raw) };
        let triple = llvm_owned_string(triple)?;
        module.set_triple(&triple)?;
        Ok(())
    }

    /// Returns the triple configured on this target machine.
    pub fn target_triple(&self) -> LlvmResult<String> {
        let triple = unsafe { llvm_sys::target_machine::LLVMGetTargetMachineTriple(self.raw) };
        llvm_owned_string(triple)
    }

    /// Emits `module` as an in-memory native object file.
    ///
    /// The module must already be configured for this target machine. The
    /// returned bytes are copied out of LLVM-owned storage before it is freed.
    /// Consume the machine even on failure. LLVM object lowering retains
    /// module-specific state, including pointers from `llvm.used` on ELF.
    /// A later module can allocate an unrelated function at the same address.
    pub fn emit_object<'ctx>(self, module: &Module<'ctx>) -> LlvmResult<Vec<u8>> {
        let mut message = ptr::null_mut();
        let mut buffer = ptr::null_mut();
        let failed = unsafe {
            LLVMTargetMachineEmitToMemoryBuffer(
                self.raw,
                module.as_mut_ptr(),
                LLVMCodeGenFileType::LLVMObjectFile,
                &mut message,
                &mut buffer,
            )
        } != 0;
        if failed {
            if !buffer.is_null() {
                unsafe { LLVMDisposeMemoryBuffer(buffer) };
            }
            return Err(LlvmError::error(take_llvm_message(
                message,
                "LLVM failed to emit object file",
            )));
        }
        // As above, do not assume successful calls always leave the optional
        // owned message pointer null.
        dispose_llvm_message(message);
        if buffer.is_null() {
            return Err(LlvmError::error("LLVM returned a null object buffer"));
        }

        let bytes = unsafe {
            let start = LLVMGetBufferStart(buffer);
            let len = LLVMGetBufferSize(buffer);
            // `from_raw_parts` still requires a non-null, aligned pointer for
            // a zero-length slice. LLVM normally emits a non-empty object, but
            // keep the wrapper correct for empty/mocked buffers as well.
            if len == 0 {
                Vec::new()
            } else if start.is_null() {
                LLVMDisposeMemoryBuffer(buffer);
                return Err(LlvmError::error(
                    "LLVM returned an object buffer with a null start",
                ));
            } else {
                slice::from_raw_parts(start as *const u8, len).to_vec()
            }
        };
        unsafe { LLVMDisposeMemoryBuffer(buffer) };
        // Code generation reports some errors, such as invalid inline
        // assembly, as context diagnostics while still emitting an object.
        let context = unsafe { llvm_sys::core::LLVMGetModuleContext(module.as_mut_ptr()) };
        if let Some(sink) = super::context::DiagnosticSink::of(context) {
            let errors = sink.take_errors();
            if !errors.is_empty() {
                return Err(LlvmError::error(errors.join("\n")));
            }
        }
        Ok(bytes)
    }
}

impl Drop for TargetMachine {
    fn drop(&mut self) {
        unsafe { LLVMDisposeTargetMachine(self.raw) };
    }
}

/// The data layout a target machine gives the modules it configures.
///
/// It answers how LLVM itself places a type, so callers that own a layout
/// contract can check that the LLVM types they build agree with it.
pub struct TargetData {
    raw: LLVMTargetDataRef,
}

impl TargetMachine {
    /// Returns the data layout of this target machine.
    pub fn target_data(&self) -> LlvmResult<TargetData> {
        let raw = unsafe { LLVMCreateTargetDataLayout(self.raw) };
        if raw.is_null() {
            return Err(LlvmError::error("LLVM returned a null target data layout"));
        }
        Ok(TargetData { raw })
    }
}

impl TargetData {
    /// The allocation size of `ty` in bytes, including tail padding.
    pub fn abi_size<'ctx>(&self, ty: impl BasicType<'ctx>) -> u64 {
        unsafe { LLVMABISizeOfType(self.raw, ty.as_type_ref()) }
    }

    /// The ABI alignment of `ty` in bytes.
    pub fn abi_align<'ctx>(&self, ty: impl BasicType<'ctx>) -> u64 {
        u64::from(unsafe { LLVMABIAlignmentOfType(self.raw, ty.as_type_ref()) })
    }

    /// The byte offset of element `index` of the sized struct `ty`.
    pub fn element_offset<'ctx>(&self, ty: StructType<'ctx>, index: u32) -> u64 {
        unsafe { LLVMOffsetOfElement(self.raw, ty.as_type_ref(), index) }
    }
}

impl Drop for TargetData {
    fn drop(&mut self) {
        unsafe { LLVMDisposeTargetData(self.raw) };
    }
}

/// Registers every target the linked LLVM was built with. The static LLVM
/// build selects that set; triple lookup reports a target outside it.
fn initialize_targets() {
    static ONCE: OnceLock<()> = OnceLock::new();
    ONCE.get_or_init(|| unsafe {
        LLVM_InitializeAllTargetInfos();
        LLVM_InitializeAllTargets();
        LLVM_InitializeAllTargetMCs();
        LLVM_InitializeAllAsmPrinters();
        LLVM_InitializeAllAsmParsers();
    });
}

fn codegen_opt_level(level: OptimizationLevel) -> LLVMCodeGenOptLevel {
    match level {
        OptimizationLevel::None => LLVMCodeGenOptLevel::LLVMCodeGenLevelNone,
        OptimizationLevel::Less => LLVMCodeGenOptLevel::LLVMCodeGenLevelLess,
        OptimizationLevel::Default => LLVMCodeGenOptLevel::LLVMCodeGenLevelDefault,
        OptimizationLevel::Aggressive => LLVMCodeGenOptLevel::LLVMCodeGenLevelAggressive,
    }
}

fn llvm_owned_string(ptr: *mut std::os::raw::c_char) -> LlvmResult<String> {
    if ptr.is_null() {
        return Err(LlvmError::error("LLVM returned a null string"));
    }
    let text = unsafe { CStr::from_ptr(ptr).to_string_lossy().into_owned() };
    unsafe { LLVMDisposeMessage(ptr) };
    Ok(text)
}

fn take_llvm_message(ptr: *mut std::os::raw::c_char, fallback: &str) -> String {
    if ptr.is_null() {
        return fallback.to_string();
    }
    let text = unsafe { CStr::from_ptr(ptr).to_string_lossy().into_owned() };
    unsafe { LLVMDisposeMessage(ptr) };
    text
}

fn dispose_llvm_message(ptr: *mut std::os::raw::c_char) {
    if !ptr.is_null() {
        unsafe { LLVMDisposeMessage(ptr) };
    }
}

#[cfg(test)]
/// The machine running the tests, at a portable baseline. Production callers
/// always name the artifact target's triple instead.
pub(crate) fn test_host_identity() -> TargetMachineIdentity {
    let triple =
        llvm_owned_string(unsafe { llvm_sys::target_machine::LLVMGetDefaultTargetTriple() })
            .expect("default triple");
    TargetMachine::cpu_identity(&triple, "generic")
}

#[cfg(test)]
/// Parses textual IR into a module of `context` named `name`, configured for
/// `target`. Production code builds modules through the builder.
pub(crate) fn parse_test_ir<'ctx>(
    context: &'ctx super::Context,
    name: &str,
    ir: &str,
    target: &TargetMachine,
) -> super::Module<'ctx> {
    let name = std::ffi::CString::new(name).expect("module name");
    let buffer = unsafe {
        llvm_sys::core::LLVMCreateMemoryBufferWithMemoryRangeCopy(
            ir.as_ptr().cast(),
            ir.len(),
            name.as_ptr(),
        )
    };
    let mut raw = std::ptr::null_mut();
    let mut message = std::ptr::null_mut();
    let failed = unsafe {
        llvm_sys::ir_reader::LLVMParseIRInContext2(context.raw, buffer, &mut raw, &mut message)
    } != 0;
    unsafe { llvm_sys::core::LLVMDisposeMemoryBuffer(buffer) };
    let reason = if message.is_null() {
        String::new()
    } else {
        let text = unsafe { std::ffi::CStr::from_ptr(message) }
            .to_string_lossy()
            .into_owned();
        unsafe { llvm_sys::core::LLVMDisposeMessage(message) };
        text
    };
    assert!(!failed, "test IR does not parse: {reason}");
    let module = super::Module::new(raw);
    target.configure_module(&module).expect("configure module");
    module
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_unknown_target_triple_before_machine_construction() {
        let error = TargetMachine::for_triple(
            "nia-unknown-does-not-exist",
            "generic",
            "",
            OptimizationLevel::None,
        )
        .expect_err("unknown target triple must be rejected");

        assert!(matches!(error, LlvmError::Error(message) if
            message.contains("target") || message.contains("triple")));
    }

    #[test]
    fn baseline_identity_declares_the_object_pic_contract() {
        let identity = TargetMachine::cpu_identity("x86_64-unknown-linux-gnu", "generic");
        assert_eq!(identity.relocation_model, TargetRelocationModel::Pic);
        assert_eq!(identity.code_model, TargetCodeModel::Default);
    }

    #[test]
    fn target_machine_recreates_explicit_relocation_and_code_models() {
        let mut identity = test_host_identity();
        identity.relocation_model = TargetRelocationModel::Static;
        identity.code_model = TargetCodeModel::Small;
        TargetMachine::for_identity(&identity, OptimizationLevel::None)
            .expect("explicit target-machine models should be accepted");
    }

    #[test]
    fn rejects_interior_nul_in_every_target_machine_string() {
        for (triple, cpu, features) in [
            ("x86_64-unknown-linux-gnu\0invalid", "generic", ""),
            ("x86_64-unknown-linux-gnu", "generic\0invalid", ""),
            ("x86_64-unknown-linux-gnu", "generic", "+sse2\0invalid"),
        ] {
            let error = TargetMachine::for_triple(triple, cpu, features, OptimizationLevel::None)
                .expect_err("interior NUL must be rejected before calling LLVM");
            assert!(
                matches!(error, LlvmError::Ice(ref ice) if ice.message.contains("interior NUL")),
                "unexpected target-machine error: {error:?}"
            );
        }
    }

    #[test]
    fn elf_retention_belongs_to_one_object_emission() {
        let context = super::super::Context::create().unwrap();
        let machine = || {
            TargetMachine::for_identity(
                &TargetMachine::cpu_identity("x86_64-unknown-linux-gnu", "x86-64"),
                OptimizationLevel::None,
            )
            .unwrap()
        };
        let target = machine();
        let module = parse_test_ir(
            &context,
            "retention",
            r#"
                @llvm.used = appending global [1 x ptr] [ptr @entry], section "llvm.metadata"
                define void @entry() { ret void }
            "#,
            &target,
        );
        let retained = target.emit_object(&module).unwrap();
        // Preserve the function's pointer across emissions. Dropping a
        // module and relying on allocator address reuse makes this flaky.
        // SAFETY: llvm.used is an unreferenced global owned by this live
        // test module. No handle to it survives the deletion.
        unsafe {
            let used =
                llvm_sys::core::LLVMGetNamedGlobal(module.as_mut_ptr(), c"llvm.used".as_ptr());
            assert!(!used.is_null());
            llvm_sys::core::LLVMDeleteGlobal(used);
        }
        module.verify().unwrap();
        let ordinary = machine().emit_object(&module).unwrap();
        let clean = machine();
        let reference = parse_test_ir(
            &context,
            "retention",
            "define void @entry() { ret void }",
            &clean,
        );
        let fresh = clean.emit_object(&reference).unwrap();
        // The GNU retain section flag changes EI_OSABI from SYSV to GNU.
        assert_eq!(retained[7], 3);
        assert_eq!(fresh[7], 0);
        assert_eq!(ordinary[7], fresh[7]);
        assert_eq!(ordinary, fresh);
    }

    #[test]
    fn configures_module_and_emits_native_object() {
        let context = super::super::Context::create().expect("create LLVM context");
        let module = context
            .create_module("native-object-boundary")
            .expect("create LLVM module");
        let target = TargetMachine::for_identity(&test_host_identity(), OptimizationLevel::None)
            .expect("create native target machine");

        target
            .configure_module(&module)
            .expect("configure module target data and triple");
        module.verify().expect("empty module should verify");
        super::super::optimize_module(&module, &target, super::super::PipelineLevel::O2)
            .expect("run module optimization");
        let object = target.emit_object(&module).expect("emit native object");
        assert!(
            !object.is_empty(),
            "native object buffer must contain bytes"
        );
    }

    // LLVM reports invalid assembly as a context diagnostic and still returns
    // an object; emission must fail instead of publishing it.
    #[test]
    fn assembler_errors_fail_object_emission() {
        let context = super::super::Context::create().expect("create LLVM context");
        let module = context
            .create_module("invalid-assembly")
            .expect("create LLVM module");
        let target = TargetMachine::for_identity(&test_host_identity(), OptimizationLevel::None)
            .expect("create native target machine");
        target
            .configure_module(&module)
            .expect("configure module target data and triple");
        let assembly = "nia_not_an_instruction";
        unsafe {
            llvm_sys::core::LLVMSetModuleInlineAsm2(
                module.as_mut_ptr(),
                assembly.as_ptr().cast(),
                assembly.len(),
            );
        }
        let error = target
            .emit_object(&module)
            .expect_err("invalid assembly must fail emission");
        assert!(
            matches!(&error, LlvmError::Error(message) if message.contains("nia_not_an_instruction")),
            "{error:?}"
        );
        // The error is reported once; a later emission starts clean.
        unsafe {
            llvm_sys::core::LLVMSetModuleInlineAsm2(module.as_mut_ptr(), "".as_ptr().cast(), 0);
        }
        TargetMachine::for_identity(&test_host_identity(), OptimizationLevel::None)
            .expect("create target machine after a failed emission")
            .emit_object(&module)
            .expect("valid module after an earlier error");
    }
}
