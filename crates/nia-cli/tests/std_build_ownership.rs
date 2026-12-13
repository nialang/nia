// SPDX-License-Identifier: GPL-3.0-or-later
use std::process::Command;

use crate::support;

use nia_test_support::{CommandExt, CommandStatusExt, test_dir as temp_dir};

#[test]
fn build_owned_inputs_roll_back_partial_allocations() {
    let root = temp_dir("build_owned_inputs_roll_back_partial_allocations");
    let main = root.join("main.nia");
    let exe = root.join(format!("main{}", std::env::consts::EXE_SUFFIX));
    std::fs::write(
        &main,
        r#"
using std::build;
using std::fs;
using std::io;
using std::mem;
using std::process;
using std::string;

struct FaultAllocator {
    backing: mem::PageAllocator,
    allocationAttempts: usize,
    activeAllocations: usize,
    failAt: usize,
    retainedFreeFailures: usize,
}

extend FaultAllocator {
    fun init() FaultAllocator {
        Self {
            backing: mem::PageAllocator::init(),
            allocationAttempts: 0usize,
            activeAllocations: 0usize,
            failAt: 0usize,
            retainedFreeFailures: 0usize,
        }
    }

    fun failAfter(&mut self, successfulAllocations: usize) () {
        self.failAt = self.allocationAttempts + successfulAllocations + 1usize;
    }

    fun disableFailure(&mut self) () {
        self.failAt = 0usize;
    }

    fun failNextRetainedFree(&mut self) () {
        self.failNextRetainedFrees(1usize);
    }

    fun failNextRetainedFrees(&mut self, count: usize) () {
        self.retainedFreeFailures = count;
    }

}

extend FaultAllocator : mem::Allocator {
    fun alloc(&mut self, layout: mem::Layout) mem::Error!mem::Block {
        if not layout.isEmpty() {
            self.allocationAttempts += 1usize;
            if self.failAt == self.allocationAttempts {
                return mem::Error::OutOfMemory!;
            }
        }
        let block = self.backing.alloc(layout).?;
        if not block.isEmpty() {
            self.activeAllocations += 1usize;
        }
        !block
    }

    fun free(&mut self, block: mem::Block) mem::Error!() {
        if not block.isEmpty() and self.retainedFreeFailures != 0usize {
            self.retainedFreeFailures -= 1usize;
            return mem::Error::Invalid!;
        }
        self.backing.free(block).?;
        if not block.isEmpty() {
            if self.activeAllocations == 0usize {
                return mem::Error::Invalid!;
            }
            self.activeAllocations -= 1usize;
        }
        !()
    }
}

fun testTarget(text: &[char]) build::TargetView {
    build::TargetView::init(text, text, 64u32)
}

fun isBuildDirRetainOom(error: build::Error) bool {
    match error {
        build::Error::Failure {
            operation: build::ErrorOperation::Retain,
            subject: build::ErrorSubject::BuildDir,
            cause: build::ErrorCause::Memory(mem::Error::OutOfMemory),
        } => true,
        _ => false,
    }
}

fun isTargetRetainOom(error: build::Error) bool {
    match error {
        build::Error::Failure {
            operation: build::ErrorOperation::Retain,
            subject: build::ErrorSubject::Targets,
            cause: build::ErrorCause::Memory(mem::Error::OutOfMemory),
        } => true,
        _ => false,
    }
}

fun isPackageRootReleaseInvalid(error: build::Error) bool {
    match error {
        build::Error::Failure {
            operation: build::ErrorOperation::Release,
            subject: build::ErrorSubject::PackageRoot,
            cause: build::ErrorCause::Memory(mem::Error::Invalid),
        } => true,
        _ => false,
    }
}

fun isImportRetainOom(error: build::Error) bool {
    match error {
        build::Error::Failure {
            operation: build::ErrorOperation::Retain,
            subject: build::ErrorSubject::ModuleImport(1usize),
            cause: build::ErrorCause::Memory(mem::Error::OutOfMemory),
        } => true,
        _ => false,
    }
}

fun isPackageRetainOom(error: build::Error) bool {
    match error {
        build::Error::Failure {
            operation: build::ErrorOperation::Retain,
            subject: build::ErrorSubject::Package(1usize),
            cause: build::ErrorCause::Memory(mem::Error::OutOfMemory),
        } => true,
        _ => false,
    }
}

fun isExecutableRetainOom(error: build::Error) bool {
    match error {
        build::Error::Failure {
            operation: build::ErrorOperation::Retain,
            subject: build::ErrorSubject::Executable(_),
            cause: build::ErrorCause::Memory(mem::Error::OutOfMemory),
        } => true,
        _ => false,
    }
}

fun isObjectRetainOom(error: build::Error) bool {
    match error {
        build::Error::Failure {
            operation: build::ErrorOperation::Retain,
            subject: build::ErrorSubject::Object(0usize),
            cause: build::ErrorCause::Memory(mem::Error::OutOfMemory),
        } => true,
        _ => false,
    }
}

fun isStaticArchiveRetainOom(error: build::Error) bool {
    match error {
        build::Error::Failure {
            operation: build::ErrorOperation::Retain,
            subject: build::ErrorSubject::StaticArchive(0usize),
            cause: build::ErrorCause::Memory(mem::Error::OutOfMemory),
        } => true,
        _ => false,
    }
}

fun isGeneratedFileRetainOom(error: build::Error) bool {
    match error {
        build::Error::Failure {
            operation: build::ErrorOperation::Retain,
            subject: build::ErrorSubject::Step(_),
            cause: build::ErrorCause::Memory(mem::Error::OutOfMemory),
        } => true,
        _ => false,
    }
}

fun isRunRetainOom(error: build::Error) bool {
    match error {
        build::Error::Failure {
            operation: build::ErrorOperation::Retain,
            subject: build::ErrorSubject::Step(_),
            cause: build::ErrorCause::Memory(mem::Error::OutOfMemory),
        } => true,
        _ => false,
    }
}

fun isExternalCommandRetainOom(error: build::Error) bool {
    match error {
        build::Error::Failure {
            operation: build::ErrorOperation::Retain,
            subject: build::ErrorSubject::Step(_),
            cause: build::ErrorCause::Memory(mem::Error::OutOfMemory),
        } => true,
        _ => false,
    }
}

fun isDependencyRetainOom(error: build::Error) bool {
    match error {
        build::Error::Failure {
            operation: build::ErrorOperation::Retain,
            subject: build::ErrorSubject::Dependencies,
            cause: build::ErrorCause::Memory(mem::Error::OutOfMemory),
        } => true,
        _ => false,
    }
}

fun isPlanValidationOom(error: build::Error) bool {
    match error {
        build::Error::Failure {
            operation: build::ErrorOperation::Retain,
            subject: build::ErrorSubject::Dependencies,
            cause: build::ErrorCause::Memory(mem::Error::OutOfMemory),
        } => true,
        _ => false,
    }
}

fun isStepCycle(error: build::Error, step: usize, dependency: usize) bool {
    match error {
        build::Error::StepCycle {
            step: actualStep,
            dependency: actualDependency,
        } => (actualStep == step and actualDependency == dependency)
            or (actualStep == dependency and actualDependency == step),
        _ => false,
    }
}

fun isPlanEncodingOom(error: build::Error) bool {
    match error {
        build::Error::Failure {
            operation: build::ErrorOperation::Encode,
            subject: build::ErrorSubject::BuildPlan,
            cause: build::ErrorCause::Memory(mem::Error::OutOfMemory),
        } => true,
        _ => false,
    }
}

fun isStepReleaseInvalid(error: build::Error) bool {
    match error {
        build::Error::Failure {
            operation: build::ErrorOperation::Release,
            subject: build::ErrorSubject::Step(_),
            cause: build::ErrorCause::Memory(mem::Error::Invalid),
        } => true,
        _ => false,
    }
}

fun isModuleImportReleaseInvalid(error: build::Error) bool {
    match error {
        build::Error::Failure {
            operation: build::ErrorOperation::Release,
            subject: build::ErrorSubject::ModuleImport(_),
            cause: build::ErrorCause::Memory(mem::Error::Invalid),
        } => true,
        _ => false,
    }
}

fun reportUnexpected(init: process::Init, error: build::Error) process::ExitCode!() {
    let mut buffer: [u8; 512] = [0; 512];
    let mut stderr = io::FileWriter::stderr(&mut buffer[..]);
    stderr.print(&"unexpected build error: {}\n", &[&error]).?;
    stderr.flush().?;
    !()
}

fun checkInitRollback(init: process::Init) process::ExitCode!() {
    let mut allocator = FaultAllocator::init();
    allocator.failAfter(1usize);
    let pathText: [char; 64] = ['p'; 64];
    let path = fs::PathView::init(&pathText);
    let target = testTarget(&pathText);
    let mut initialization = build::Build::init(
        &mut allocator,
        path,
        path,
        path,
        path,
        path,
        &[target],
        0usize,
        0usize,
        build::OptimizationMode::O0,
        1u32,
        null,
        false,
    );
    match initialization.finish() {
        !value => {
            let mut unexpected = value;
            unexpected.deinit().?;
            return process::ExitCode(1)!;
        },
        err! => {
            if not isBuildDirRetainOom(err) {
                return process::ExitCode(2)!;
            }
        },
    }
    if allocator.activeAllocations != 0usize {
        return process::ExitCode(3)!;
    }
    !()
}

// Allocations 0-4 retain the five paths, 5 reserves the target table, and each
// target then retains its name and byte order. Every failure point must report
// the target collection and release everything retained before it.
fun checkTargetInitRollback(init: process::Init, successfulAllocations: usize) process::ExitCode!() {
    let mut allocator = FaultAllocator::init();
    allocator.failAfter(successfulAllocations);
    let pathText: [char; 64] = ['p'; 64];
    let path = fs::PathView::init(&pathText);
    let hostText: [char; 64] = ['h'; 64];
    let artifactText: [char; 64] = ['a'; 64];
    let targets = [testTarget(&hostText), testTarget(&artifactText)];
    let mut initialization = build::Build::init(
        &mut allocator,
        path,
        path,
        path,
        path,
        path,
        &targets,
        0usize,
        1usize,
        build::OptimizationMode::O0,
        1u32,
        null,
        false,
    );
    match initialization.finish() {
        !value => {
            let mut unexpected = value;
            unexpected.deinit().?;
            return process::ExitCode(14)!;
        },
        err! => {
            if not isTargetRetainOom(err) {
                return process::ExitCode(15)!;
            }
        },
    }
    if allocator.activeAllocations != 0usize {
        return process::ExitCode(16)!;
    }
    !()
}

fun checkInitCleanupRetry(init: process::Init) process::ExitCode!() {
    let mut allocator = FaultAllocator::init();
    allocator.failAfter(1usize);
    allocator.failNextRetainedFree();
    let pathText: [char; 64] = ['p'; 64];
    let path = fs::PathView::init(&pathText);
    let target = testTarget(&pathText);
    let mut initialization = build::Build::init(
        &mut allocator,
        path,
        path,
        path,
        path,
        path,
        &[target],
        0usize,
        0usize,
        build::OptimizationMode::O0,
        1u32,
        null,
        false,
    );
    match initialization.finish() {
        !value => {
            let mut unexpected = value;
            unexpected.deinit().?;
            return process::ExitCode(11)!;
        },
        err! => {
            if not isPackageRootReleaseInvalid(err) {
                reportUnexpected(init, err).?;
                return process::ExitCode(12)!;
            }
        },
    }
    if allocator.activeAllocations != 1usize {
        return process::ExitCode(13)!;
    }
    match initialization.finish() {
        !value => {
            let mut unexpected = value;
            unexpected.deinit().?;
            return process::ExitCode(55)!;
        },
        err! => if not isBuildDirRetainOom(err) {
            return process::ExitCode(56)!;
        },
    }
    if allocator.activeAllocations != 0usize {
        return process::ExitCode(57)!;
    }
    !()
}

fun checkRecordRollback(init: process::Init) process::ExitCode!() {
    let mut allocator = FaultAllocator::init();
    let empty = "";
    let emptyPath = fs::PathView::init(&empty);
    let target = testTarget(&empty);
    let mut initialization = build::Build::init(
        &mut allocator,
        emptyPath,
        emptyPath,
        emptyPath,
        emptyPath,
        emptyPath,
        &[target],
        0usize,
        0usize,
        build::OptimizationMode::O0,
        1u32,
        null,
        false,
    );
    let mut api = initialization.finish().?;
    let mut cleaned = false;
    defer if not cleaned {
        api.deinit().?;
    };
    let packageOptions = build::PackageOptions::init(
        &"dependency",
        fs::PathView::init(&"dependency"),
    );
    let beforePackage = allocator.activeAllocations;
    allocator.failAfter(2usize);
    allocator.failNextRetainedFree();
    match api.addPackage(packageOptions) {
        !handle => {
            _ = handle;
            return process::ExitCode(58)!;
        },
        err! => if not isPackageRetainOom(err) {
            return process::ExitCode(59)!;
        },
    }
    if allocator.activeAllocations != beforePackage + 2usize {
        return process::ExitCode(60)!;
    }
    allocator.disableFailure();
    _ = api.addPackage(packageOptions).?;

    let shortName = "a";
    let secondName = "c";
    let shortPath = "b";
    let rootSource = "m";
    let imports = [
        build::ModuleImport::init(&secondName, fs::PathView::init(&shortPath)),
        build::ModuleImport::init(&shortName, fs::PathView::init(&shortPath)),
    ];
    let beforeModule = allocator.activeAllocations;
    allocator.failAfter(6usize);
    allocator.failNextRetainedFrees(2usize);
    match api.addModule(
        build::ModuleOptions::init(&"root", fs::PathView::init(&rootSource)).withImports(&imports[..]),
    ) {
        !handle => {
            _ = handle;
            return process::ExitCode(4)!;
        },
        err! => {
            if not isImportRetainOom(err) {
                return process::ExitCode(5)!;
            }
        },
    }
    // The outer module list, nested imports list, and both rejected import
    // fields remain attached to Build until the next insertion retries cleanup.
    if allocator.activeAllocations != beforeModule + 4usize {
        return process::ExitCode(6)!;
    }

    allocator.disableFailure();
    let moduleHandle = api.addModule(build::ModuleOptions::init(&"root", emptyPath)).?;
    let objectOptions = build::ObjectOptions::init(&"object", moduleHandle)
        .withOutputName(&"object-output");
    let beforeObject = allocator.activeAllocations;
    allocator.failAfter(2usize);
    allocator.failNextRetainedFree();
    match api.addObject(objectOptions) {
        !handle => {
            _ = handle;
            return process::ExitCode(61)!;
        },
        err! => if not isObjectRetainOom(err) {
            return process::ExitCode(62)!;
        },
    }
    if allocator.activeAllocations != beforeObject + 2usize {
        return process::ExitCode(63)!;
    }
    allocator.disableFailure();
    _ = api.addObject(objectOptions).?;
    let archiveOptions = build::StaticArchiveOptions::init(&"archive", moduleHandle)
        .withOutputName(&"archive-output");
    let beforeArchive = allocator.activeAllocations;
    allocator.failAfter(2usize);
    allocator.failNextRetainedFree();
    match api.addStaticArchive(archiveOptions) {
        !handle => {
            _ = handle;
            return process::ExitCode(64)!;
        },
        err! => if not isStaticArchiveRetainOom(err) {
            return process::ExitCode(65)!;
        },
    }
    if allocator.activeAllocations != beforeArchive + 2usize {
        return process::ExitCode(66)!;
    }
    allocator.disableFailure();
    let archive = api.addStaticArchive(archiveOptions).?;
    let linkedArchives = [archive];
    let linkedOptions = build::ExecutableOptions::init(&"linked", moduleHandle)
        .withOutputName(&"linked-output")
        .withStaticArchives(&linkedArchives[..]);
    let beforeLinked = allocator.activeAllocations;
    allocator.failAfter(3usize);
    allocator.failNextRetainedFrees(2usize);
    match api.addExecutable(linkedOptions) {
        !handle => {
            _ = handle;
            return process::ExitCode(67)!;
        },
        err! => if not isExecutableRetainOom(err) {
            return process::ExitCode(68)!;
        },
    }
    if allocator.activeAllocations != beforeLinked + 3usize {
        return process::ExitCode(69)!;
    }
    allocator.disableFailure();
    _ = api.addExecutable(linkedOptions).?;
    let beforeTarget = allocator.activeAllocations;
    let targetName = "app";
    let outputName = "output";
    allocator.failAfter(1usize);
    match api.addExecutable(
        build::ExecutableOptions::init(&targetName, moduleHandle).withOutputName(&outputName),
    ) {
        !handle => {
            _ = handle;
            return process::ExitCode(7)!;
        },
        err! => {
            if not isExecutableRetainOom(err) {
                return process::ExitCode(8)!;
            }
        },
    }
    if allocator.activeAllocations != beforeTarget {
        return process::ExitCode(9)!;
    }
    allocator.disableFailure();
    let executable = api.addExecutable(
        build::ExecutableOptions::init(&targetName, moduleHandle).withOutputName(&outputName),
    ).?;
    _ = api.addEmitExecutableStep(&"emit", executable).?;
    let runArguments: [&[char]; 2] = [&"first", &"second"];
    let beforeRun = allocator.activeAllocations;
    allocator.failAfter(1usize);
    match api.addRunExecutableStep(
        &"run",
        build::RunOptions::init(executable).withArguments(&runArguments[..]),
    ) {
        !handle => {
            _ = handle;
            return process::ExitCode(30)!;
        },
        err! => {
            if not isRunRetainOom(err) {
                return process::ExitCode(31)!;
            }
        },
    }
    if allocator.activeAllocations != beforeRun {
        return process::ExitCode(32)!;
    }
    allocator.disableFailure();
    let beforeDependency = allocator.activeAllocations;
    allocator.failAfter(4usize);
    allocator.failNextRetainedFrees(3usize);
    match api.addRunExecutableStep(
        &"run",
        build::RunOptions::init(executable).withArguments(&runArguments[..]),
    ) {
        !handle => {
            _ = handle;
            return process::ExitCode(33)!;
        },
        err! => {
            if not isDependencyRetainOom(err) {
                return process::ExitCode(34)!;
            }
        },
    }
    if allocator.activeAllocations != beforeDependency + 4usize {
        return process::ExitCode(35)!;
    }
    allocator.disableFailure();
    _ = api.addAggregateStep(&"rollback-cleanup").?;
    _ = api.addAggregateStep(&"capacity").?;
    let beforeGenerated = allocator.activeAllocations;
    allocator.failAfter(2usize);
    allocator.failNextRetainedFrees(2usize);
    match api.addGeneratedFileStep(
        &"generate",
        build::BuildPathView::init(&"generated/source.nia"),
        &b"contents"[..],
    ) {
        !handle => {
            _ = handle;
            return process::ExitCode(27)!;
        },
        err! => {
            if not isGeneratedFileRetainOom(err) {
                return process::ExitCode(28)!;
            }
        },
    }
    if allocator.activeAllocations != beforeGenerated + 2usize {
        return process::ExitCode(29)!;
    }
    allocator.disableFailure();
    _ = api.addGeneratedFileStep(
        &"generate",
        build::BuildPathView::init(&"generated/source.nia"),
        &b"contents"[..],
    ).?;
    let commandArguments = [
        build::CommandArgument::literal(&"first"),
        build::CommandArgument::packageInput(api.rootPackage(), fs::PathView::init(&"input.txt")),
        build::CommandArgument::buildOutput(build::BuildPathView::init(&"output.txt")),
    ];
    let beforeCommand = allocator.activeAllocations;
    allocator.failAfter(5usize);
    allocator.failNextRetainedFrees(3usize);
    match api.addExternalCommandStep(
        &"tool",
        build::ExternalCommandOptions::search(&"tool").withArguments(&commandArguments),
    ) {
        !handle => {
            _ = handle;
            return process::ExitCode(36)!;
        },
        err! => {
            if not isExternalCommandRetainOom(err) {
                return process::ExitCode(37)!;
            }
        },
    }
    if allocator.activeAllocations != beforeCommand + 4usize {
        return process::ExitCode(38)!;
    }
    allocator.disableFailure();
    cleaned = true;
    api.deinit().?;
    if allocator.activeAllocations != 0usize {
        return process::ExitCode(10)!;
    }
    !()
}

fun checkPendingUncacheableStep(init: process::Init) process::ExitCode!() {
    _ = init;
    let mut allocator = FaultAllocator::init();
    let emptyPath = fs::PathView::init(&"");
    let target = testTarget(&"");
    let mut initialization = build::Build::init(
        &mut allocator,
        emptyPath,
        emptyPath,
        emptyPath,
        emptyPath,
        emptyPath,
        &[target],
        0usize,
        0usize,
        build::OptimizationMode::O0,
        1u32,
        null,
        false,
    );
    let mut api = initialization.finish().?;
    let baseline = allocator.activeAllocations;
    allocator.failAfter(2usize);
    allocator.failNextRetainedFree();
    match api.addUncacheableStep(&"uncacheable", &"description") {
        !handle => {
            _ = handle;
            return process::ExitCode(72)!;
        },
        err! => if not isGeneratedFileRetainOom(err) {
            return process::ExitCode(73)!;
        },
    }
    if allocator.activeAllocations != baseline + 2usize {
        return process::ExitCode(74)!;
    }
    allocator.disableFailure();
    _ = api.addUncacheableStep(&"uncacheable", &"description").?;
    api.deinit().?;
    if allocator.activeAllocations != 0usize {
        return process::ExitCode(78)!;
    }
    !()
}

fun checkPendingInstallStep(init: process::Init) process::ExitCode!() {
    _ = init;
    let mut allocator = FaultAllocator::init();
    let emptyPath = fs::PathView::init(&"");
    let target = testTarget(&"");
    let mut initialization = build::Build::init(
        &mut allocator,
        emptyPath,
        emptyPath,
        emptyPath,
        emptyPath,
        emptyPath,
        &[target],
        0usize,
        0usize,
        build::OptimizationMode::O0,
        1u32,
        null,
        false,
    );
    let mut api = initialization.finish().?;
    let moduleHandle = api.addModule(build::ModuleOptions::init(&"root", emptyPath)).?;
    let executable = api.addExecutable(build::ExecutableOptions::init(&"app", moduleHandle)).?;
    _ = api.addEmitExecutableStep(&"emit", executable).?;
    let beforeInstall = allocator.activeAllocations;
    allocator.failAfter(2usize);
    allocator.failNextRetainedFrees(2usize);
    match api.addInstallExecutableStep(
        &"install",
        executable,
        build::BuildPathView::init(&"install/app"),
    ) {
        !handle => {
            _ = handle;
            return process::ExitCode(75)!;
        },
        err! => if not isDependencyRetainOom(err) {
            return process::ExitCode(76)!;
        },
    }
    if allocator.activeAllocations != beforeInstall + 2usize {
        return process::ExitCode(77)!;
    }
    allocator.disableFailure();
    _ = api.addInstallExecutableStep(
        &"install",
        executable,
        build::BuildPathView::init(&"install/app"),
    ).?;
    api.deinit().?;
    if allocator.activeAllocations != 0usize {
        return process::ExitCode(79)!;
    }
    !()
}

fun checkPendingExternalEnvironment(init: process::Init) process::ExitCode!() {
    _ = init;
    let mut allocator = FaultAllocator::init();
    let emptyPath = fs::PathView::init(&"");
    let target = testTarget(&"");
    let mut initialization = build::Build::init(
        &mut allocator,
        emptyPath,
        emptyPath,
        emptyPath,
        emptyPath,
        emptyPath,
        &[target],
        0usize,
        0usize,
        build::OptimizationMode::O0,
        1u32,
        null,
        false,
    );
    let mut api = initialization.finish().?;
    let baseline = allocator.activeAllocations;
    let environment = [build::CommandEnvironmentInput::init(&"NAME", &"value")];
    let options = build::ExternalCommandOptions::search(&"tool")
        .withEnvironment(&environment[..]);
    allocator.failAfter(5usize);
    allocator.failNextRetainedFrees(3usize);
    match api.addExternalCommandStep(&"environment", options) {
        !handle => {
            _ = handle;
            return process::ExitCode(80)!;
        },
        err! => if not isExternalCommandRetainOom(err) {
            return process::ExitCode(81)!;
        },
    }
    if allocator.activeAllocations != baseline + 5usize {
        return process::ExitCode(82)!;
    }
    allocator.disableFailure();
    _ = api.addExternalCommandStep(&"environment", options).?;
    api.deinit().?;
    if allocator.activeAllocations != 0usize {
        return process::ExitCode(83)!;
    }
    !()
}

fun checkArgAssemblyRollback(init: process::Init) process::ExitCode!() {
    let mut allocator = FaultAllocator::init();
    let empty = "";
    let emptyPath = fs::PathView::init(&empty);
    let target = testTarget(&empty);
    let mut initialization = build::Build::init(
        &mut allocator,
        emptyPath,
        emptyPath,
        emptyPath,
        emptyPath,
        emptyPath,
        &[target],
        0usize,
        0usize,
        build::OptimizationMode::O0,
        1u32,
        null,
        false,
    );
    let mut api = initialization.finish().?;
    let mut cleaned = false;
    defer if not cleaned {
        api.deinit().?;
    };
    let importName = "dependency";
    let importPath = "dependency.nia";
    let imports = [
        build::ModuleImport::init(&importName, fs::PathView::init(&importPath)),
    ];
    let moduleHandle = api.addModule(
        build::ModuleOptions::init(&"root", fs::PathView::init(&"main.nia"))
            .withImports(&imports[..]),
    ).?;
    let executable = api.addExecutable(
        build::ExecutableOptions::init(&"app", moduleHandle),
    ).?;
    let emit = api.addEmitExecutableStep(&"emit", executable).?;
    api.setDefaultStep(emit).?;
    let beforeValidate = allocator.activeAllocations;
    allocator.failAfter(1usize);
    match api.validatePlan() {
        !ok => {
            _ = ok;
            return process::ExitCode(21)!;
        },
        err! => if not isPlanValidationOom(err) {
            return process::ExitCode(22)!;
        },
    }
    if allocator.activeAllocations != beforeValidate {
        return process::ExitCode(23)!;
    }
    allocator.disableFailure();
    api.validatePlan().?;
    let beforeEncode = allocator.activeAllocations;
    allocator.failAfter(0usize);
    match api.writePlanDraft(fs::PathView::init(&"plan.draft")) {
        !ok => {
            _ = ok;
            return process::ExitCode(24)!;
        },
        err! => if not isPlanEncodingOom(err) {
            return process::ExitCode(25)!;
        },
    }
    if allocator.activeAllocations != beforeEncode {
        return process::ExitCode(26)!;
    }
    allocator.disableFailure();
    cleaned = true;
    api.deinit().?;
    if allocator.activeAllocations != 0usize {
        return process::ExitCode(20)!;
    }
    !()
}

fun checkCleanupRetryRetainsNestedOwners(init: process::Init) process::ExitCode!() {
    _ = init;
    let mut allocator = FaultAllocator::init();
    let emptyPath = fs::PathView::init(&"");
    let target = testTarget(&"");
    let mut initialization = build::Build::init(
        &mut allocator,
        emptyPath,
        emptyPath,
        emptyPath,
        emptyPath,
        emptyPath,
        &[target],
        0usize,
        0usize,
        build::OptimizationMode::O0,
        1u32,
        null,
        false,
    );
    let mut api = initialization.finish().?;
    let moduleHandle = api.addModule(
        build::ModuleOptions::init(&"root", fs::PathView::init(&"main.nia")),
    ).?;
    let executable = api.addExecutable(
        build::ExecutableOptions::init(&"app", moduleHandle),
    ).?;
    _ = api.addEmitExecutableStep(&"emit", executable).?;
    let runArguments: [&[char]; 2] = [&"first", &"second"];
    _ = api.addRunExecutableStep(
        &"run",
        build::RunOptions::init(executable).withArguments(&runArguments[..]),
    ).?;

    allocator.failNextRetainedFree();
    match api.deinit() {
        !ok => {
            _ = ok;
            return process::ExitCode(40)!;
        },
        err! => if not isStepReleaseInvalid(err) {
            return process::ExitCode(41)!;
        },
    }
    // The failed string owner plus both containing list allocations must stay
    // attached until a later cleanup attempt can reach them.
    if allocator.activeAllocations != 3usize {
        return process::ExitCode(42)!;
    }
    api.deinit().?;
    if allocator.activeAllocations != 0usize {
        return process::ExitCode(43)!;
    }

    let mut importAllocator = FaultAllocator::init();
    let mut importInitialization = build::Build::init(
        &mut importAllocator,
        emptyPath,
        emptyPath,
        emptyPath,
        emptyPath,
        emptyPath,
        &[target],
        0usize,
        0usize,
        build::OptimizationMode::O0,
        1u32,
        null,
        false,
    );
    let mut importApi = importInitialization.finish().?;
    let imports = [
        build::ModuleImport::init(&"dependency", fs::PathView::init(&"dependency.nia")),
    ];
    _ = importApi.addModule(
        build::ModuleOptions::init(&"root", fs::PathView::init(&"main.nia"))
            .withImports(&imports[..]),
    ).?;
    importAllocator.failNextRetainedFree();
    match importApi.deinit() {
        !ok => {
            _ = ok;
            return process::ExitCode(44)!;
        },
        err! => if not isModuleImportReleaseInvalid(err) {
            return process::ExitCode(45)!;
        },
    }
    if importAllocator.activeAllocations != 3usize {
        return process::ExitCode(46)!;
    }
    importApi.deinit().?;
    if importAllocator.activeAllocations != 0usize {
        return process::ExitCode(47)!;
    }
    !()
}

fun checkArtifactOptionCleanupRetry(kind: usize, failCount: usize) process::ExitCode!() {
    let mut allocator = FaultAllocator::init();
    let emptyPath = fs::PathView::init(&"");
    let target = testTarget(&"");
    let mut initialization = build::Build::init(
        &mut allocator, emptyPath, emptyPath, emptyPath, emptyPath, emptyPath,
        &[target], 0usize, 0usize, build::OptimizationMode::O0, 1u32, null, false,
    );
    let mut api = initialization.finish().?;
    let moduleHandle = api.addModule(
        build::ModuleOptions::init(&"root", fs::PathView::init(&"main.nia")),
    ).?;
    let defines = [build::ArtifactDefine::init(&"FIRST"), build::ArtifactDefine::init(&"SECOND")];
    let libraries = [
        build::SystemLibrary::init(&"first", build::SystemLibraryMode::Default),
        build::SystemLibrary::init(&"second", build::SystemLibraryMode::Default),
    ];
    if kind == 0 {
        _ = api.addExecutable(build::ExecutableOptions::init(&"app", moduleHandle)
            .withLinkage(build::Linkage::Static).withDebugInfo(build::DebugInfo::None)
            .withPanicStrategy(build::PanicStrategy::Abort).withLto(build::LtoMode::Off)
            .withDefines(&defines[..]).withSystemLibraries(&libraries[..])).?;
    } else if kind == 1 {
        _ = api.addObject(build::ObjectOptions::init(&"app", moduleHandle)
            .withDefines(&defines[..]).withSystemLibraries(&libraries[..])).?;
    } else {
        _ = api.addStaticArchive(build::StaticArchiveOptions::init(&"app", moduleHandle)
            .withDefines(&defines[..]).withSystemLibraries(&libraries[..])).?;
    }
    allocator.failNextRetainedFrees(failCount);
    if api.deinit() is !success {
        _ = success;
        return process::ExitCode(60)!;
    }
    // Retry must still reach every failed string through both containing lists.
    api.deinit().?;
    if allocator.activeAllocations != 0 {
        return process::ExitCode(61)!;
    }
    !()
}

fun checkValidationScratchCleanupRetry(init: process::Init) process::ExitCode!() {
    let mut allocator = FaultAllocator::init();
    let emptyPath = fs::PathView::init(&"");
    let target = testTarget(&"");
    let mut initialization = build::Build::init(
        &mut allocator,
        emptyPath,
        emptyPath,
        emptyPath,
        emptyPath,
        emptyPath,
        &[target],
        0usize,
        0usize,
        build::OptimizationMode::O0,
        1u32,
        null,
        false,
    );
    let mut api = initialization.finish().?;
    let first = api.addAggregateStep(&"first").?;
    let second = api.addAggregateStep(&"second").?;
    api.setDefaultStep(first).?;
    api.dependOn(first, second).?;
    api.dependOn(second, first).?;
    let beforeValidate = allocator.activeAllocations;

    allocator.failNextRetainedFrees(2usize);
    match api.validatePlan() {
        !ok => {
            _ = ok;
            return process::ExitCode(48)!;
        },
        err! => if not isStepCycle(err, 0usize, 1usize) {
            reportUnexpected(init, err).?;
            return process::ExitCode(49)!;
        },
    }
    if allocator.activeAllocations != beforeValidate + 2usize {
        return process::ExitCode(50)!;
    }

    match api.validatePlan() {
        !ok => {
            _ = ok;
            return process::ExitCode(51)!;
        },
        err! => if not isStepCycle(err, 0usize, 1usize) {
            return process::ExitCode(52)!;
        },
    }
    if allocator.activeAllocations != beforeValidate {
        return process::ExitCode(53)!;
    }
    api.deinit().?;
    if allocator.activeAllocations != 0usize {
        return process::ExitCode(54)!;
    }
    !()
}

pub fun main(init: process::Init) process::ExitCode!() {
    checkInitRollback(init).?;
    // Allocation 5 reserves the target table; 6-7 retain the host target and
    // 8-9 the artifact target.
    checkTargetInitRollback(init, 5usize).?;
    checkTargetInitRollback(init, 6usize).?;
    checkTargetInitRollback(init, 7usize).?;
    checkTargetInitRollback(init, 8usize).?;
    checkTargetInitRollback(init, 9usize).?;
    checkInitCleanupRetry(init).?;
    checkRecordRollback(init).?;
    checkPendingUncacheableStep(init).?;
    checkPendingInstallStep(init).?;
    checkPendingExternalEnvironment(init).?;
    checkArgAssemblyRollback(init).?;
    checkCleanupRetryRetainsNestedOwners(init).?;
    for kind in 0usize..3usize {
        for count in 1usize..5usize {
            checkArtifactOptionCleanupRetry(kind, count).?;
        }
    }
    checkValidationScratchCleanupRetry(init).?;
    !()
}
"#,
    )
    .expect("write test source");

    let output = support::nia_command()
        .arg("emit")
        .arg("--exe")
        .arg(&main)
        .arg("-o")
        .arg(&exe)
        .output_timeout_for_build("compile build ownership rollback fixture");

    assert!(
        output.status.success(),
        "stderr:\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        Command::new(&exe)
            .current_dir(&root)
            .status_timeout("run build ownership rollback fixture")
            .code(),
        Some(0)
    );
    assert!(!root.join("plan.draft").exists());
}
