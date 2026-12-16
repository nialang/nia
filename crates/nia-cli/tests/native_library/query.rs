// SPDX-License-Identifier: GPL-3.0-or-later
use super::{PublishedIndex, TestWorkload, copy_image_to_client, fs, publish, shared_image};
use crate::support;
use nia_test_support::CommandExt;
use std::{
    ffi::{CStr, CString, c_void},
    mem::size_of,
    path::Path,
    ptr,
};

type NativeQuery = unsafe extern "C" fn(*const u8, usize, *mut u8, usize, *mut usize) -> u32;

struct NativeImage(*mut c_void);

impl NativeImage {
    fn open(path: &Path) -> Self {
        #[cfg(unix)]
        let handle = {
            use std::os::unix::ffi::OsStrExt;
            let path = CString::new(path.as_os_str().as_bytes()).unwrap();
            // SAFETY: path is a NUL-terminated path to the just-built native image.
            unsafe { libc::dlopen(path.as_ptr(), libc::RTLD_NOW | libc::RTLD_LOCAL) }
        };
        #[cfg(windows)]
        let handle = {
            use std::os::windows::ffi::OsStrExt;
            let path: Vec<_> = path.as_os_str().encode_wide().chain([0]).collect();
            // SAFETY: path is a NUL-terminated path to the just-built native image.
            unsafe { windows::LoadLibraryW(path.as_ptr()) }
        };
        assert!(!handle.is_null(), "cannot load {}", path.display());
        Self(handle)
    }

    fn query(&self, name: &CStr) -> NativeQuery {
        #[cfg(unix)]
        // SAFETY: self owns a live library handle, and name is NUL-terminated.
        let address = unsafe { libc::dlsym(self.0, name.as_ptr()) };
        #[cfg(windows)]
        // SAFETY: self owns a live library handle, and name is NUL-terminated.
        let address = unsafe { windows::GetProcAddress(self.0, name.as_ptr()) };
        assert!(!address.is_null(), "cannot find {name:?}");
        // SAFETY: name is the published bootstrap symbol with the NativeQuery ABI.
        unsafe { std::mem::transmute::<*mut c_void, NativeQuery>(address) }
    }
}

impl Drop for NativeImage {
    fn drop(&mut self) {
        #[cfg(unix)]
        // SAFETY: this is the unique owner of the dlopen reference.
        unsafe {
            libc::dlclose(self.0)
        };
        #[cfg(windows)]
        // SAFETY: this is the unique owner of the LoadLibraryW reference.
        unsafe {
            windows::FreeLibrary(self.0)
        };
    }
}

#[cfg(windows)]
#[allow(non_snake_case)]
mod windows {
    use std::ffi::{c_char, c_void};

    #[link(name = "kernel32")]
    unsafe extern "system" {
        pub fn LoadLibraryW(path: *const u16) -> *mut c_void;
        pub fn GetProcAddress(image: *mut c_void, name: *const c_char) -> *mut c_void;
        pub fn FreeLibrary(image: *mut c_void) -> i32;
    }
}

fn record(kind: u32, parts: &[&str]) -> Vec<u8> {
    let mut payload = Vec::new();
    for text in parts {
        payload.extend((text.len() as u32).to_le_bytes());
        payload.extend(text.as_bytes());
    }
    if kind == 2 {
        payload.extend([0; nia_package_metadata::library::query::EFFECT_MASK_BYTES]);
    }
    record_payload(kind, &payload)
}

fn record_payload(kind: u32, payload: &[u8]) -> Vec<u8> {
    let mut bytes = kind.to_le_bytes().to_vec();
    bytes.extend([0; 4]);
    bytes.extend((payload.len() as u64).to_le_bytes());
    bytes.extend(payload);
    bytes
}

fn text_parts(bytes: &[u8]) -> Vec<String> {
    let mut offset = 0;
    let mut parts = Vec::new();
    while offset < bytes.len() {
        let length = u32::from_le_bytes(bytes[offset..offset + 4].try_into().unwrap()) as usize;
        offset += 4;
        parts.push(String::from_utf8(bytes[offset..offset + length].to_vec()).unwrap());
        offset += length;
    }
    parts
}

fn request(records: &[&[u8]]) -> Vec<u8> {
    let mut bytes = b"NIAQUERY".to_vec();
    bytes.extend(nia_compat::PROTOCOL_EPOCH.to_le_bytes());
    bytes.extend([0; 4]);
    let size = 40 + records.iter().map(|record| record.len()).sum::<usize>();
    bytes.extend((size as u64).to_le_bytes());
    bytes.extend((records.len() as u32).to_le_bytes());
    bytes.extend([0; 12]);
    for record in records {
        bytes.extend(*record);
    }
    bytes
}

#[test]
fn loaded_image_returns_a_complete_validated_table() {
    let _resources = nia_test_support::acquire_test_resources(TestWorkload::Build);
    let root = nia_test_support::test_dir("native-library-wire");
    publish(&root, "dist", "i32", 2);
    let dist = root.join("dist");
    let index = PublishedIndex::read(&dist.join("interface.nialib"));
    let image = NativeImage::open(&shared_image(&dist));
    let query = image.query(&CString::new(index.symbol()).unwrap());
    let domain = record(1, &[&index.identity(), &index.target, &index.compiler]);
    let interface = index.interface;
    let callable = |name: &str| {
        let export = interface
            .exports
            .iter()
            .find(|export| export.name == name)
            .unwrap();
        nia_package_metadata::library::query::callable(export).unwrap()
    };
    let answer_payload = callable("answer");
    let swap_payload = callable("swap");
    let answer = record_payload(2, &answer_payload);
    let swap = record_payload(2, &swap_payload);
    let valid = request(&[&domain, &answer, &swap]);
    let word = size_of::<usize>();
    let slots = valid.len().next_multiple_of(word);
    let full_size = slots + 2 * word;
    let mut response = vec![usize::MAX; full_size / word];
    let mut written = usize::MAX;

    // SAFETY: The image remains loaded, and the request, reply, and length
    // pointers describe disjoint live allocations whenever they are supplied.
    unsafe {
        assert_eq!(
            query(
                valid.as_ptr(),
                valid.len(),
                ptr::null_mut(),
                0,
                &mut written
            ),
            1
        );
        assert_eq!(written, full_size);
        assert_eq!(
            query(
                valid.as_ptr(),
                valid.len(),
                response.as_mut_ptr().cast(),
                full_size - 1,
                &mut written
            ),
            1
        );
        assert_eq!(written, full_size);
        assert!(response.iter().all(|&word| word == usize::MAX));

        let duplicate = request(&[&domain, &answer, &answer]);
        let mut changed_parts = text_parts(&nia_package_metadata::library::query::callable_prefix(
            interface
                .exports
                .iter()
                .find(|export| export.name == "swap")
                .unwrap(),
        ));
        let changed_contract = changed_parts[1].replace("i32", "u32");
        changed_parts[1] = changed_contract;
        let bad_entry = record(2, &[&changed_parts[0], &changed_parts[1]]);
        let incompatible = request(&[&domain, &answer, &bad_entry]);
        let mut invalid_effect_record = answer.clone();
        let first_effect_mask =
            invalid_effect_record.len() - nia_package_metadata::library::query::EFFECT_MASK_BYTES;
        invalid_effect_record[first_effect_mask] = 1;
        let invalid_effect = request(&[&domain, &invalid_effect_record, &swap]);
        let mut missing_effects = answer.clone();
        let prefix_size =
            missing_effects.len() - 16 - nia_package_metadata::library::query::EFFECT_MASK_BYTES;
        missing_effects[8..16].copy_from_slice(&(prefix_size as u64).to_le_bytes());
        missing_effects.truncate(16 + prefix_size);
        let missing_effects = request(&[&domain, &missing_effects, &swap]);
        let mut trailing_effect_byte = answer.clone();
        let trailing_size = trailing_effect_byte.len() - 16 + 1;
        trailing_effect_byte[8..16].copy_from_slice(&(trailing_size as u64).to_le_bytes());
        trailing_effect_byte.push(0);
        let trailing_effect_byte = request(&[&domain, &trailing_effect_byte, &swap]);
        let mut bad_domain = valid.clone();
        bad_domain[60] ^= 1;
        let mut truncated = valid.clone();
        truncated.pop();
        let truncated_len = truncated.len() as u64;
        truncated[16..24].copy_from_slice(&truncated_len.to_le_bytes());
        for (invalid, status) in [
            (duplicate, 4),
            (incompatible, 3),
            (invalid_effect, 4),
            (missing_effects, 4),
            (trailing_effect_byte, 4),
            (bad_domain, 2),
            (truncated, 4),
        ] {
            assert_eq!(
                query(
                    invalid.as_ptr(),
                    invalid.len(),
                    response.as_mut_ptr().cast(),
                    full_size,
                    &mut written
                ),
                status
            );
            assert_eq!(written, 0);
            assert!(response.iter().all(|&word| word == usize::MAX));
        }

        assert_eq!(
            query(
                valid.as_ptr(),
                valid.len(),
                response.as_mut_ptr().cast(),
                full_size,
                &mut written
            ),
            0
        );
        assert_eq!(written, full_size);
        let bytes = std::slice::from_raw_parts(response.as_ptr().cast::<u8>(), written);
        assert_eq!(&bytes[..12], &valid[..12]);
        assert_eq!(u32::from_le_bytes(bytes[12..16].try_into().unwrap()), 1);
        assert_eq!(
            u64::from_le_bytes(bytes[16..24].try_into().unwrap()) as usize,
            full_size
        );
        assert_eq!(&bytes[24..28], &valid[24..28]);
        assert_eq!(u32::from_le_bytes(bytes[28..32].try_into().unwrap()), 2);
        assert_eq!(
            u64::from_le_bytes(bytes[32..40].try_into().unwrap()) as usize,
            slots
        );
        assert_eq!(&bytes[40..valid.len()], &valid[40..]);
        assert!(bytes[valid.len()..slots].iter().all(|&byte| byte == 0));
        assert!(
            response[slots / word..]
                .iter()
                .all(|&slot| slot != 0 && slot != usize::MAX)
        );
        assert_ne!(response[slots / word], response[slots / word + 1]);
    }
}

#[test]
fn generated_client_rejects_malformed_query_responses() {
    let _resources = nia_test_support::acquire_test_resources(TestWorkload::Build);
    let root = nia_test_support::test_dir("native-library-malformed-response-client");
    publish(&root, "dist", "i32", 2);
    let index = root.join("dist/interface.nialib");
    // ELF keeps the shared input in DT_NEEDED even though the executable
    // supplies its own query. Exercise the generated client after real startup.
    copy_image_to_client(&root, &root.join("dist"));
    let symbol = PublishedIndex::read(&index).symbol();
    let source = root.join("main.nia");
    fs::write(
        &source,
        format!(
            r#"
using frames;
using std::builtin;
using std::process;

static mut response_case: usize = 0;

fun write_little(address: usize, width: usize, value: u64) () {{
    let mut index: usize = 0;
    while index < width {{
        ((address + index) as &mut u8).* = (value >> (index * 8)) as u8;
        index += 1;
    }}
}}

fun read_little(address: usize, width: usize) u64 {{
    let mut value: u64 = 0;
    let mut index: usize = 0;
    while index < width {{
        value |= (((address + index) as &u8).*) as u64 << (index * 8);
        index += 1;
    }}
    value
}}

fun mock_answer() i32 {{ 42 }}

extern fun {symbol}(request: usize, length: usize, response: usize,
    capacity: usize, written: usize) u32 {{
    let mut index: usize = 0;
    while index < length {{
        ((response + index) as &mut u8).* = ((request + index) as &u8).*;
        index += 1;
    }}
    let word = builtin::size[usize]();
    let answer: &fun() i32 = &mock_answer;
    let slot_offset = (length + word - 1) / word * word;
    let slot_count = (read_little(request + 24, 4) as usize) - 1;
    let response_size = slot_offset + slot_count * word;
    write_little(response + 12, 4, 1);
    write_little(response + 16, 8, response_size as u64);
    write_little(response + 28, 4, slot_count as u64);
    write_little(response + 32, 8, slot_offset as u64);
    let mut slot: usize = 0;
    while slot < slot_count {{
        ((response + slot_offset + slot * word) as &mut usize).* = answer as usize;
        slot += 1;
    }}

    let test = response_case;
    response_case += 1;
    if test == 0 {{ write_little(response + 12, 4, 0); }}
    if test == 1 {{ write_little(response + 16, 8, (response_size + 1) as u64); }}
    if test == 2 {{ write_little(response + 24, 4, 4); }}
    if test == 3 {{ write_little(response + 28, 4, 1); }}
    if test == 4 {{ write_little(response + 32, 8, (slot_offset + word) as u64); }}
    if test == 5 {{ ((response + slot_offset) as &mut usize).* = 0; }}
    if test == 6 {{ ((response + slot_offset + word) as &mut usize).* = 0; }}
    if test == 7 {{ ((response + 40) as &mut u8).* = 0xff; }}
    let output_length = written as &mut usize;
    output_length.* = if test == 8 {{ capacity - 1 }} else {{ capacity }};
    0
}}

pub fun main(init: process::Init) process::ExitCode!() {{
    _ = init;
    let mut test: usize = 0;
    while test < 9 {{
        if frames::isCompatible() {{ return process::ExitCode((70 + test) as i32)!; }}
        test += 1;
    }}
    if not frames::isCompatible() {{ return process::ExitCode(90)!; }}
    if frames::answer() != 42 {{ return process::ExitCode(91)!; }}
    process::ExitCode(0)!
}}
"#
        ),
    )
    .unwrap();
    let executable = root.join(format!("client{}", std::env::consts::EXE_SUFFIX));
    let build = support::nia_command()
        .args(["emit", "--exe"])
        .arg(&source)
        .arg("-M")
        .arg(format!("frames={}", index.display()))
        .arg("-o")
        .arg(&executable)
        .output_timeout_in_session("build malformed query response client");
    assert!(
        build.status.success(),
        "{}",
        String::from_utf8_lossy(&build.stderr)
    );
    let output = std::process::Command::new(&executable)
        .output_timeout_in_session("run malformed query response client");
    assert_eq!(output.status.code(), Some(0), "{output:?}");
}

#[test]
fn static_archive_preserves_exported_transitive_extern_dependencies() {
    let _resources = nia_test_support::acquire_test_resources(TestWorkload::Build);
    let root = nia_test_support::test_dir("static-library-extern-closure");
    let provider = root.join("provider.nia");
    let selection = root.join("exports.toml");
    let package = root.join("dist");
    fs::write(
        &provider,
        "extern fun host_service(value: i32) i32;\nfun adjust(value: i32) i32 { host_service(value) }\npub fun answer() i32 { adjust(41) }\npub fun apply(value: i32) i32 { adjust(value) }\npub fun unselected() i32 { 99 }\n",
    )
    .unwrap();
    fs::write(
        &selection,
        "publisher='example'\nname='extern_closure'\nseries='stable'\nlinkage='static'\nexports=['answer','apply']\n",
    )
    .unwrap();
    let publication = support::nia_command()
        .args(["emit", "--obj"])
        .arg(&provider)
        .arg("--publish-library")
        .arg(&selection)
        .arg("--out-dir")
        .arg(&package)
        .arg("--release")
        .output_timeout_in_session("publish static library with an extern dependency");
    assert!(
        publication.status.success(),
        "{}",
        String::from_utf8_lossy(&publication.stderr)
    );
    let index = package.join("interface.nialib");
    let published = PublishedIndex::read(&index);
    assert_eq!(
        published
            .interface
            .exports
            .iter()
            .map(|export| export.name.as_str())
            .collect::<std::collections::BTreeSet<_>>(),
        std::collections::BTreeSet::from(["answer", "apply"])
    );
    let symbol = published.symbol();
    let conflicting_provider = root.join("conflicting-provider.nia");
    let conflicting_selection = root.join("conflicting-exports.toml");
    let conflicting_package = root.join("conflicting-dist");
    fs::write(
        &conflicting_provider,
        "extern fun host_service(value: i32) i32;\nfun adjust(value: i32) i32 { host_service(value) }\npub fun answer() i32 { adjust(42) }\npub fun apply(value: i32) i32 { adjust(value) }\n",
    )
    .unwrap();
    fs::write(
        &conflicting_selection,
        "publisher='example'\nname='extern_closure'\nseries='stable'\nlinkage='static'\nexports=['answer','apply']\n",
    )
    .unwrap();
    let conflicting_publication = support::nia_command()
        .args(["emit", "--obj"])
        .arg(&conflicting_provider)
        .arg("--publish-library")
        .arg(&conflicting_selection)
        .arg("--out-dir")
        .arg(&conflicting_package)
        .arg("--release")
        .output_timeout_in_session("publish conflicting archive with the same library identity");
    assert!(
        conflicting_publication.status.success(),
        "{}",
        String::from_utf8_lossy(&conflicting_publication.stderr)
    );
    let conflicting_index = conflicting_package.join("interface.nialib");
    assert_eq!(
        PublishedIndex::read(&conflicting_index).identity(),
        published.identity(),
        "different release directories deliberately claim the same library identity"
    );
    let duplicate_client = root.join("duplicate-client.nia");
    fs::write(
        &duplicate_client,
        r#"using extern_closure;
using std::process;
pub fun main(init: process::Init) process::ExitCode!() {
    _ = init;
    process::ExitCode(extern_closure::answer())!
}
"#,
    )
    .unwrap();
    let first_mapping = format!("extern_closure={}", index.display());
    let second_mapping = format!("alternate={}", conflicting_index.display());
    let duplicate = support::nia_command()
        .arg("check")
        .arg(&duplicate_client)
        .args(["-M", &first_mapping, "-M", &second_mapping])
        .output_timeout_in_session("reject duplicate static library identities");
    let duplicate_diagnostic = String::from_utf8_lossy(&duplicate.stderr);
    assert!(
        !duplicate.status.success()
            && duplicate_diagnostic.contains("duplicate native library")
            && duplicate_diagnostic.contains(&published.identity())
            && duplicate_diagnostic.contains("extern_closure")
            && duplicate_diagnostic.contains("alternate"),
        "duplicate archive identity must be rejected before link planning: {duplicate_diagnostic}"
    );
    #[cfg(windows)]
    let archive = package.join(format!("lib{symbol}.lib"));
    #[cfg(not(windows))]
    let archive = package.join(format!("lib{symbol}.a"));
    #[cfg(windows)]
    let archiver = "llvm-ar";
    #[cfg(not(windows))]
    let archiver = "ar";
    let members = std::process::Command::new(archiver)
        .args(["t"])
        .arg(&archive)
        .output_timeout_in_session("inspect static library archive members");
    assert!(
        members.status.success(),
        "{}",
        String::from_utf8_lossy(&members.stderr)
    );
    let members = String::from_utf8(members.stdout).unwrap();
    let members = members.lines().collect::<Vec<_>>();
    assert_eq!(
        members.len(),
        2,
        "archive contains duplicate object members: {members:?}"
    );
    assert_eq!(
        members
            .iter()
            .copied()
            .collect::<std::collections::BTreeSet<_>>(),
        std::collections::BTreeSet::from(["0000_nia_compiler_builtins.o", "0001_query.o",]),
        "the archive must contain exactly the compiler support and query linkage units"
    );
    #[cfg(windows)]
    let symbol_tool = "llvm-nm";
    #[cfg(not(windows))]
    let symbol_tool = "nm";
    let symbols = std::process::Command::new(symbol_tool)
        .args(["-A"])
        .arg(&archive)
        .output_timeout_in_session("inspect static library archive symbols");
    assert!(
        symbols.status.success(),
        "{}",
        String::from_utf8_lossy(&symbols.stderr)
    );
    let symbols = String::from_utf8(symbols.stdout).unwrap();
    let query_definitions = symbols
        .lines()
        .filter(|line| {
            line.split_whitespace().last() == Some(symbol.as_str())
                && line.split_whitespace().any(|word| word == "T")
        })
        .collect::<Vec<_>>();
    assert_eq!(
        query_definitions.len(),
        1,
        "the query root must have exactly one archive owner: {symbols}"
    );
    let host_service_references = symbols
        .lines()
        .filter(|line| {
            line.split_whitespace().last() == Some("host_service")
                && line.split_whitespace().any(|word| word == "U")
        })
        .collect::<Vec<_>>();
    assert_eq!(
        host_service_references.len(),
        1,
        "the shared helper must retain one unresolved host_service reference: {symbols}"
    );
    fs::remove_file(provider).unwrap();
    fs::remove_file(selection).unwrap();

    let first_project = root.join("client-answer");
    fs::create_dir_all(&first_project).unwrap();
    let source = first_project.join("main.nia");
    fs::write(
        &source,
        r#"using extern_closure;
using std::process;
pub fun main(init: process::Init) process::ExitCode!() {
    _ = init;
    process::ExitCode(extern_closure::answer())!
}
"#,
    )
    .unwrap();
    let executable = first_project.join(format!("client{}", std::env::consts::EXE_SUFFIX));
    let link = |source: &Path, executable: &Path| {
        support::nia_command()
            .args(["emit", "--exe"])
            .arg(source)
            .arg("-M")
            .arg(format!("extern_closure={}", index.display()))
            .arg("-o")
            .arg(executable)
            .output_timeout_in_session("link source-free static extern closure")
    };
    let missing = link(&source, &executable);
    let diagnostic = String::from_utf8_lossy(&missing.stderr);
    assert!(
        !missing.status.success() && diagnostic.contains("host_service"),
        "a missing transitive archive dependency must reach the linker: {diagnostic}"
    );
    assert!(!executable.exists());

    fs::write(
        &source,
        r#"using extern_closure;
using std::process;
extern fun host_service(value: i32) i32 { value + 1 }
pub fun main(init: process::Init) process::ExitCode!() {
    _ = init;
    process::ExitCode(extern_closure::answer())!
}
"#,
    )
    .unwrap();
    let completed = link(&source, &executable);
    assert!(
        completed.status.success(),
        "{}",
        String::from_utf8_lossy(&completed.stderr)
    );
    let output = std::process::Command::new(&executable)
        .output_timeout_in_session("run source-free static extern closure");
    assert_eq!(output.status.code(), Some(42), "{output:?}");

    let second_project = root.join("client-apply");
    fs::create_dir_all(&second_project).unwrap();
    let second_source = second_project.join("main.nia");
    fs::write(
        &second_source,
        r#"using extern_closure;
using std::process;
extern fun host_service(value: i32) i32 { value + 2 }
pub fun main(init: process::Init) process::ExitCode!() {
    _ = init;
    process::ExitCode(extern_closure::apply(40))!
}
"#,
    )
    .unwrap();
    let second_executable = second_project.join(format!("client{}", std::env::consts::EXE_SUFFIX));
    let second_link = link(&second_source, &second_executable);
    assert!(
        second_link.status.success(),
        "{}",
        String::from_utf8_lossy(&second_link.stderr)
    );
    let second_output = std::process::Command::new(second_executable)
        .output_timeout_in_session("run second source-free static consumer");
    assert_eq!(second_output.status.code(), Some(42), "{second_output:?}");
}
