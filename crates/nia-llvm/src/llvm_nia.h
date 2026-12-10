// SPDX-License-Identifier: GPL-3.0-or-later

// What the bridges share of Nia's LLVM pipeline: Nia's own IR passes, and the
// ThinLTO backend that runs them after the thin link as well.

#pragma once

#include "llvm/LTO/LTO.h"
#include "llvm/Passes/PassBuilder.h"
#include "llvm/Support/Threading.h"
#include "llvm/Target/TargetOptions.h"

#include <string>

// Adds Nia's IR passes to the pipelines `PB` builds; see llvm_nia_passes.cpp.
void niaRegisterPasses(llvm::PassBuilder &PB);

// The ThinLTO backend that optimizes each module after the thin link with
// Nia's passes, `Parallelism` modules at once. `PipelineIdentity` names the
// pipeline in backend cache keys. See llvm_thin_backend.cpp.
llvm::lto::ThinBackend niaThinBackend(llvm::ThreadPoolStrategy Parallelism,
                                      std::string PipelineIdentity);

// Gives every function and data object of an object file a section of its
// own, so the linker keeps only the ones the program reaches and those
// `llvm.used` retains. Every native object Nia emits has this layout: the
// target machines code generation creates
// (`nia_llvm_target_machine_use_object_sections`) and both LTO drivers apply
// it. Object cache keys name it as `nia_llvm::target::OBJECT_SECTION_LAYOUT`.
void niaUseObjectSections(llvm::TargetOptions &Options);
