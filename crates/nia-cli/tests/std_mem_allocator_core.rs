// SPDX-License-Identifier: GPL-3.0-or-later
use std::process::Command;

use crate::support;

use nia_test_support::{CommandExt, CommandStatusExt, test_dir as temp_dir};

#[test]
fn emit_exe_std_mem_core_allocator_and_layout_cases() {
    let root = temp_dir("emit_exe_std_mem_core_allocator_and_layout_cases");
    let main = root.join("main.nia");
    let exe = root.join(format!("main{}", std::env::consts::EXE_SUFFIX));
    std::fs::write(
        &main,
        r#"
using std::mem;
using std::process;

fun check_page_allocator_allocates() process::ExitCode!() {
    let mut allocator = mem::PageAllocator::init();
    let mut layout: mem::Layout;
    match mem::Layout::of[u8]() {
        !value => { layout = value; },
        error! => { return process::ExitCode(5)!; },
    }
    match allocator.allocBytes(4096, layout.align()) {
        !block => { let mut ptr = block.ptr();
                ptr.* = 42;
                if ptr.* != 42 {
                    return process::ExitCode(2)!;
                }
                match allocator.free(block) {
                    !ok => { _ = ok; },
                    error! => { return process::ExitCode(3)!; },
                } },
        error! => { return process::ExitCode(1)!; },
    }
    !()
}

fun check_page_allocator_overaligned_layouts() process::ExitCode!() {
    let mut allocator = mem::PageAllocator::init();
    let mut layout: mem::Layout;
    match mem::Layout::init(64, 8192) {
        !value => { layout = value; },
        error! => { return process::ExitCode(1)!; },
    }
    let mut block: mem::Block;
    match allocator.alloc(layout) {
        !value => { block = value; },
        error! => { return process::ExitCode(2)!; },
    }
    if block.ptr() as usize % 8192 != 0 {
        return process::ExitCode(3)!;
    }
    let mut bytes = block.bytes();
    bytes[0] = 17;
    bytes[63] = 23;
    if bytes[0] != 17 or bytes[63] != 23 {
        return process::ExitCode(4)!;
    }
    match allocator.free(block) {
        !ok => { _ = ok; },
        error! => { return process::ExitCode(5)!; },
    }
    !()
}

fun check_layout_rejects_invalid_alignment() process::ExitCode!() {
    match mem::Layout::init(16, 3) {
        !ok => { _ = ok;
                return process::ExitCode(1)!; },
        err! => { if err as i32 != mem::Error::InvalidAlignment as i32 {
                    return process::ExitCode(2)!;
                } },
    }
    !()
}

fun check_layout_rejects_array_size_overflow() process::ExitCode!() {
    match mem::Layout::array[i32](usize::MAX) {
        !ok => { _ = ok;
                return process::ExitCode(1)!; },
        err! => { if err as i32 != mem::Error::OutOfMemory as i32 {
                    return process::ExitCode(2)!;
                } },
    }
    !()
}

fun check_allocator_can_allocate_typed_slices() process::ExitCode!() {
    let mut allocator = mem::PageAllocator::init();
    match allocator.allocSlice[i32](4) {
        mut !allocation => { allocation.asMutSlice()[0] = 10;
                allocation.asMutSlice()[1] = 20;
                allocation.asMutSlice()[2] = 30;
                allocation.asMutSlice()[3] = 40;
                if allocation.len() != 4 {
                    return process::ExitCode(2)!;
                }
                if allocation.asSlice()[0] + allocation.asSlice()[1]
                    + allocation.asSlice()[2] + allocation.asSlice()[3] != 100 {
                    return process::ExitCode(3)!;
                }
                allocation.deinit(&mut allocator).?; },
        error! => { return process::ExitCode(1)!; },
    }
    !()
}

struct NonEmptyZeroAllocator {
    backing: mem::PageAllocator,
    freeCount: usize,
}

struct Empty {}

extend NonEmptyZeroAllocator {
    fun init() NonEmptyZeroAllocator {
        Self { backing: mem::PageAllocator::init(), freeCount: 0 }
    }
}

extend NonEmptyZeroAllocator : mem::Allocator {
    fun alloc(&mut self, layout: mem::Layout) mem::Error!mem::Block {
        if layout.isEmpty() {
            self.backing.alloc(mem::Layout::init(1, layout.align()).?)
        } else {
            self.backing.alloc(layout)
        }
    }

    fun free(&mut self, block: mem::Block) mem::Error!() {
        if not block.isEmpty() {
            self.freeCount += 1;
        }
        self.backing.free(block)
    }
}

fun check_zero_length_slice_releases_block_owner() process::ExitCode!() {
    let mut allocator = NonEmptyZeroAllocator::init();
    let mut allocation = allocator.allocSlice[u8](0).?;
    allocation.deinit(&mut allocator).?;
    if allocator.freeCount != 1 {
        return process::ExitCode(1)!;
    }
    allocation.deinit(&mut allocator).?;
    if allocator.freeCount != 1 {
        return process::ExitCode(2)!;
    }
    !()
}

fun check_zero_sized_value_releases_block_owner() process::ExitCode!() {
    let mut allocator = NonEmptyZeroAllocator::init();
    let mut owned = mem::allocValue[Empty](&mut allocator, {}).?;
    owned.deinit(&mut allocator).?;
    if allocator.freeCount != 1 {
        return process::ExitCode(1)!;
    }
    owned.deinit(&mut allocator).?;
    if allocator.freeCount != 1 {
        return process::ExitCode(2)!;
    }

    let mut callableStorage = mem::allocValue[Empty](&mut allocator, {}).?;
    let mut callableOwner = callableStorage.intoCallable(42u8);
    callableStorage.deinit(&mut allocator).?;
    if allocator.freeCount != 1 or callableOwner.callback() != 42u8 {
        return process::ExitCode(3)!;
    }
    callableOwner.deinit(&mut allocator).?;
    if allocator.freeCount != 2 {
        return process::ExitCode(4)!;
    }
    callableOwner.deinit(&mut allocator).?;
    if allocator.freeCount != 2 {
        return process::ExitCode(5)!;
    }
    !()
}

pub fun main(init: process::Init) process::ExitCode!() {
    _ = init;
    check_page_allocator_allocates().?;
    check_page_allocator_overaligned_layouts().?;
    check_layout_rejects_invalid_alignment().?;
    check_layout_rejects_array_size_overflow().?;
    check_allocator_can_allocate_typed_slices().?;
    check_zero_length_slice_releases_block_owner().?;
    check_zero_sized_value_releases_block_owner().?;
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
        .output_timeout_for_build("run nia emit --exe");

    assert!(
        output.status.success(),
        "stderr:\n{}",
        String::from_utf8_lossy(&output.stderr)
    );

    let status = Command::new(&exe).status_timeout("run emitted executable");
    assert_eq!(status.code(), Some(0));
}

#[test]
fn emit_exe_std_mem_fixed_buffer_allocator_resize_and_reset() {
    let root = temp_dir("emit_exe_std_mem_fixed_buffer_allocator_resize_and_reset");
    let main = root.join("main.nia");
    let exe = root.join(format!("main{}", std::env::consts::EXE_SUFFIX));
    std::fs::write(
        &main,
        r#"
using std::mem;
using std::process;

pub fun main(init: process::Init) process::ExitCode!() {
    _ = init;
    let mut storage: [u8; 64] = [0; 64];
    let mut allocator = mem::FixedBufferAllocator::init(&mut storage[..]);

    let first_layout = mem::Layout::init(8, 8).?;
    let mut first = allocator.alloc(first_layout).?;
    if first.ptr() as usize % 8 != 0 {
        return process::ExitCode(1)!;
    }

    let second_layout = mem::Layout::init(8, 1).?;
    let mut second = allocator.alloc(second_layout).?;
    if allocator.resize(first, mem::Layout::init(16, 8).?) {
        return process::ExitCode(2)!;
    }
    if not allocator.resize(first, mem::Layout::init(4, 8).?) {
        return process::ExitCode(3)!;
    }

    match allocator.remap(second, mem::Layout::init(24, 1).?) {
        ?grown => { second = grown; },
        null => { return process::ExitCode(4)!; },
    }
    if second.size() != 24 {
        return process::ExitCode(5)!;
    }

    allocator.free(second).?;
    match allocator.allocBytes(48, 1) {
        !block => { allocator.free(block).?; },
        error! => { return process::ExitCode(6)!; },
    }

    allocator.reset();
    if allocator.used() != 0 or allocator.remaining() != 64 {
        return process::ExitCode(7)!;
    }

    match allocator.allocBytes(64, 1) {
        !block => { allocator.free(block).?; },
        error! => { return process::ExitCode(8)!; },
    }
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
        .output_timeout_for_build("run nia emit --exe");

    assert!(
        output.status.success(),
        "stderr:\n{}",
        String::from_utf8_lossy(&output.stderr)
    );

    let status = Command::new(&exe).status_timeout("run emitted executable");
    assert_eq!(status.code(), Some(0));
}

#[test]
fn emit_exe_std_mem_allocated_release_failure_can_retry() {
    let root = temp_dir("emit_exe_std_mem_allocated_release_failure_can_retry");
    let main = root.join("main.nia");
    let exe = root.join(format!("main{}", std::env::consts::EXE_SUFFIX));
    std::fs::write(
        &main,
        r#"
using std::mem;
using std::process;

struct FailOnceAllocator {
    backing: mem::PageAllocator,
    failNextFree: bool,
}

extend FailOnceAllocator {
    fun init() FailOnceAllocator {
        Self { backing: mem::PageAllocator::init(), failNextFree: false }
    }

    fun failNext(&mut self) () {
        self.failNextFree = true;
    }
}

extend FailOnceAllocator : mem::Allocator {
    fun alloc(&mut self, layout: mem::Layout) mem::Error!mem::Block {
        self.backing.alloc(layout)
    }

    fun free(&mut self, block: mem::Block) mem::Error!() {
        if self.failNextFree and not block.isEmpty() {
            self.failNextFree = false;
            return mem::Error::Invalid!;
        }
        self.backing.free(block)
    }
}

pub fun main(init: process::Init) process::ExitCode!() {
    _ = init;
    let mut allocator = FailOnceAllocator::init();
    let mut owned = mem::allocValue[u64](&mut allocator, 42u64).?;
    allocator.failNext();
    match owned.deinit(&mut allocator) {
        !ok => {
            _ = ok;
            return process::ExitCode(1)!;
        },
        mem::Error::Invalid! => {},
        error! => {
            _ = error;
            return process::ExitCode(2)!;
        },
    }
    owned.deinit(&mut allocator).?;
    owned.deinit(&mut allocator).?;

    let base: i32 = 1;
    let mut callableStorage = mem::allocValue(
        &mut allocator,
        \[base] value: i32 -> { base + value },
    ).?;
    let mut callableState = callableStorage.valueMut();
    let callableView: &mut Fun(i32) i32 = &mut callableState.*;
    let mut callableOwner = callableStorage.intoCallable(callableView);
    callableStorage.deinit(&mut allocator).?;
    allocator.failNext();
    match callableOwner.deinit(&mut allocator) {
        !ok => {
            _ = ok;
            return process::ExitCode(3)!;
        },
        mem::Error::Invalid! => {},
        error! => {
            _ = error;
            return process::ExitCode(4)!;
        },
    }
    callableOwner.deinit(&mut allocator).?;
    !()
}
"#,
    )
    .expect("write emitted allocator retry source");

    let output = support::nia_command()
        .arg("emit")
        .arg("--exe")
        .arg(&main)
        .arg("-o")
        .arg(&exe)
        .output_timeout_for_build("run nia emit --exe allocator retry");
    assert!(
        output.status.success(),
        "stderr:\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let status = Command::new(&exe).status_timeout("run emitted allocator retry executable");
    assert_eq!(status.code(), Some(0));
}

#[test]
fn std_mem_obsolete_allocator_spellings_are_absent() {
    let root = temp_dir("std_mem_obsolete_allocator_spellings_are_absent");
    let main = root.join("main.nia");
    let probes = [
        ("alloc_bytes", "_ = allocator.alloc_bytes(1, 1);"),
        ("alloc_slice", "_ = allocator.alloc_slice[u8](1);"),
        (
            "free_slice",
            "_ = allocator.free_slice[u8](&mut bytes[..]);",
        ),
        ("is_empty", "_ = layout.is_empty();"),
        ("as_slice", "_ = block.as_slice[u8]();"),
        ("query_capacity", "_ = arena.query_capacity();"),
        ("query_used", "_ = arena.query_used();"),
        (
            "reset_retain_capacity",
            "_ = arena.reset_retain_capacity();",
        ),
        (
            "reset_retain_with_limit",
            "_ = arena.reset_retain_with_limit(0);",
        ),
        ("owns_block", "_ = fixed.owns_block(block);"),
        ("is_last_allocation", "_ = fixed.is_last_allocation(block);"),
        ("ownsBlock", "_ = fixed.ownsBlock(block);"),
        ("isLastAllocation", "_ = fixed.isLastAllocation(block);"),
        ("asExitCode", "_ = reallocError.asExitCode();"),
        (
            "exit",
            "let code: process::ExitCode = reallocError.intoError();\n    _ = code;\n    _ = reallocResult.exit();",
        ),
    ];
    let source = r#"
using std::mem;
using std::process;

fun probe(
    allocator: &mut mem::Allocator,
    layout: mem::Layout,
    block: mem::Block,
    arena: &mut mem::ArenaAllocator,
    fixed: &mem::FixedBufferAllocator,
    reallocError: mem::ReallocError,
    reallocResult: mem::ReallocError!mem::Block,
) () {
    let mut bytes: [u8; 1] = [0];
    __PROBE__
}

fun main() () {}
"#;
    for (name, expression) in probes {
        std::fs::write(&main, source.replace("__PROBE__", expression))
            .expect("write obsolete allocator API source");
        let output = support::nia_command()
            .arg("check")
            .arg(&main)
            .output_timeout_for_compiler("check obsolete allocator API spelling");

        assert!(!output.status.success());
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            stderr.contains(name),
            "missing diagnostic for {name}:\n{stderr}"
        );
    }
}
