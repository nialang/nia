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

fn text_payload(parts: &[&str]) -> Vec<u8> {
    let mut payload = Vec::new();
    for text in parts {
        payload.extend((text.len() as u32).to_le_bytes());
        payload.extend(text.as_bytes());
    }
    payload
}

fn domain_record(index: &PublishedIndex, execution: &super::PublishedExecution) -> Vec<u8> {
    let mut payload = text_payload(&[
        &index.identity(),
        &index.target,
        &index.compiler,
        &execution.cpu,
        execution.minimum_os.as_deref().unwrap_or_default(),
    ]);
    payload.push(u8::from(execution.activation));
    let services = &execution.services;
    payload.push(u8::from(services.startup == "bare"));
    payload.push(u8::from(services.trap == "direct"));
    payload.push(u8::from(services.allocator == "explicit"));
    payload.push(match services.stack_probe.as_str() {
        "none" => 0,
        "final_link_chkstk" => 1,
        "image_chkstk" => 2,
        _ => 255,
    });
    payload.extend(execution.features.to_le_bytes());
    record_payload(1, &payload)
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
fn dependency_validation_has_bounded_work_and_never_returns_slots() {
    let _resources = nia_test_support::acquire_test_resources(TestWorkload::Build);
    let root = nia_test_support::test_dir("native-dependency-wire");
    let child = super::shared::publish_for(
        &root,
        "child",
        "pub fun answer() i32 { 42 }",
        None,
        "static",
        None,
    );
    let dist = super::shared::publish_for(
        &root,
        "dist",
        "using child; pub fun answer() i32 { child::answer() }",
        Some(&child),
        "shared",
        None,
    );
    let index = PublishedIndex::read(&dist.join("interface.nialib"));
    let image = NativeImage::open(&shared_image(&dist));
    let query = image.query(&CString::new(index.symbol()).unwrap());
    let domain = domain_record(&index, &index.execution);
    let callable =
        nia_package_metadata::library::query::callable(&index.interface.exports[0]).unwrap();
    let mut check = request(&[&domain, &record_payload(2, &callable)]);
    check[12..16].copy_from_slice(&2u32.to_le_bytes());
    let run = |request: &[u8], depth: u32, budget: u32, capacity: usize, status: u32| {
        let mut scratch = [u64::MAX; 36];
        assert!(capacity <= size_of_val(&scratch));
        let initial = u64::from(depth) | (u64::from(budget) << 32);
        scratch[0] = initial.to_le();
        let mut written = usize::MAX;
        // SAFETY: the image lives through each call. The three buffers are
        // disjoint, initialized and large enough for the supplied lengths.
        let actual = unsafe {
            query(
                request.as_ptr(),
                request.len(),
                scratch.as_mut_ptr().cast(),
                capacity,
                &mut written,
            )
        };
        assert_eq!(
            actual, status,
            "depth {depth}, budget {budget}, capacity {capacity}"
        );
        assert!(scratch[1..].iter().all(|&word| word == u64::MAX));
        if status == 0 {
            assert_eq!(written, 8);
            assert_eq!(
                u64::from_le(scratch[0]),
                u64::from(budget - 1 - u32::from(depth != 0)) << 32
            );
        } else {
            assert_eq!(written, 0);
            assert_eq!(u64::from_le(scratch[0]), initial);
        }
    };
    let mut collector = request(&[&domain]);
    collector[12..16].copy_from_slice(&3u32.to_le_bytes());
    let word = size_of::<usize>();
    run(&collector, 1, 2, word, 3);
    run(&collector, 1, 2, word - 1, 4);
    run(&collector, 1, 2, word * 2, 4);
    let mut extra = check.clone();
    extra[12..16].copy_from_slice(&3u32.to_le_bytes());
    run(&extra, 1, 2, word, 4);
    run(&check, 1, 2, 8, 0);
    run(&check, 31, 65536, 8, 0);
    run(&check, 32, 2, 8, 3);
    run(&check, 1, 1, 8, 3);
    for (depth, budget, capacity) in [
        (0, 1, 8),
        (33, 1, 8),
        (1, 0, 8),
        (1, 65537, 8),
        (1, 1, 7),
        (1, 1, 16),
    ] {
        run(&check, depth, budget, capacity, 4);
    }
    let mut diagnostic = request(&[&domain]);
    diagnostic[12..16].copy_from_slice(&4u32.to_le_bytes());
    let mut edge = check.clone();
    edge[12..16].copy_from_slice(&4u32.to_le_bytes());
    run(&diagnostic, 0, 1, 280, 0);
    run(&diagnostic, 1, 2, 280, 4);
    run(&diagnostic, 0, 0, 280, 4);
    run(&diagnostic, 0, 65537, 280, 4);
    run(&diagnostic, 0, 1, 279, 4);
    run(&diagnostic, 0, 1, 281, 4);
    run(&edge, 0, 2, 280, 4);
    run(&edge, 1, 2, 280, 0);
    run(&edge, 31, 65536, 280, 0);
    run(&edge, 32, 2, 280, 3);
    run(&edge, 1, 1, 280, 3);
    run(&edge, 33, 2, 280, 4);
    // No budget update on service mismatch, even in a diagnostic request.
    for (bytes, depth, capacity) in [(&mut check, 1, 8), (&mut diagnostic, 0, 280)] {
        for offset in 5..=8 {
            let service = 40 + domain.len() - offset;
            bytes[service] ^= 1;
            run(bytes, depth, 2, capacity, 2);
            bytes[service] ^= 1;
        }
    }
    // The last byte of the domain is part of the CPU feature mask.
    check[40 + domain.len() - 1] ^= 0x80;
    run(&check, 1, 2, 8, 2);
    check[40 + domain.len() - 1] ^= 0x80;
    check[60] ^= 1;
    run(&check, 1, 1, 8, 2);
}

#[test]
fn identical_bodies_keep_distinct_query_slots() {
    let _resources = nia_test_support::acquire_test_resources(TestWorkload::Build);
    let root = nia_test_support::test_dir("native-library-identical-entries");
    let provider = root.join("provider.nia");
    let spec = root.join("exports.toml");
    let dist = root.join("dist");
    fs::write(
        &provider,
        "pub fun first() i32 { 42 } pub fun second() i32 { 42 }",
    )
    .unwrap();
    fs::write(&spec, "publisher='example'\nname='identical'\nseries='stable'\nlinkage='shared'\nexports=['first','second']\n").unwrap();
    let result = support::nia_command()
        .args(["emit", "--obj"])
        .arg(&provider)
        .args(["--release", "--publish-library"])
        .arg(&spec)
        .arg("--out-dir")
        .arg(&dist)
        .output_timeout_in_session("publish identical native functions");
    assert!(result.status.success(), "{result:?}");
    fs::remove_file(provider).unwrap();
    let index = PublishedIndex::read(&dist.join("interface.nialib"));
    let image = NativeImage::open(&shared_image(&dist));
    let query = image.query(&CString::new(index.symbol()).unwrap());
    let domain = domain_record(&index, &index.execution);
    let entries = index
        .interface
        .exports
        .iter()
        .map(|export| {
            record_payload(
                2,
                &nia_package_metadata::library::query::callable(export).unwrap(),
            )
        })
        .collect::<Vec<_>>();
    let bytes = request(&[&domain, &entries[0], &entries[1]]);
    let slots = bytes.len().div_ceil(size_of::<usize>());
    let mut reply = vec![0usize; slots + 2];
    let capacity = reply.len() * size_of::<usize>();
    let mut written = 0;
    // SAFETY: The image stays loaded and all three buffers are live and disjoint.
    let status = unsafe {
        query(
            bytes.as_ptr(),
            bytes.len(),
            reply.as_mut_ptr().cast(),
            capacity,
            &mut written,
        )
    };
    assert_eq!((status, written), (0, capacity));
    assert!(reply[slots..].iter().all(|address| *address != 0));
    assert_ne!(reply[slots], reply[slots + 1]);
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
    let domain = domain_record(&index, &index.execution);
    let changed_domain = |change: fn(&mut super::PublishedExecution)| {
        let mut execution = index.execution.clone();
        change(&mut execution);
        domain_record(&index, &execution)
    };
    let incompatible_domains = [
        changed_domain(|e| e.cpu = "native".into()),
        changed_domain(|e| e.minimum_os = Some("99.0".into())),
        changed_domain(|e| e.services.startup = "freestanding".into()),
        changed_domain(|e| e.services.trap = "report".into()),
        changed_domain(|e| e.services.allocator = "host".into()),
        changed_domain(|e| e.features ^= 1),
        changed_domain(|e| e.activation = !e.activation),
        changed_domain(|e| e.services.stack_probe = "final_link_chkstk".into()),
        changed_domain(|e| e.services.stack_probe = "unknown".into()),
    ];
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
        let mut bad_entry = text_payload(&[&changed_parts[0], &changed_parts[1]]);
        bad_entry.extend([0; nia_package_metadata::library::query::EFFECT_MASK_BYTES]);
        let bad_entry = record_payload(2, &bad_entry);
        let incompatible = request(&[&domain, &answer, &bad_entry]);
        let mut missing_entry = answer.clone();
        missing_entry[20] = b'n';
        let missing = request(&[&domain, &missing_entry, &swap]);
        let invalid_field = |offset: usize| {
            let mut entry = answer.clone();
            entry[offset..offset + 4].copy_from_slice(&u32::MAX.to_le_bytes());
            request(&[&domain, &entry, &swap])
        };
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
        let invalid_domains = incompatible_domains
            .iter()
            .map(|bytes| (request(&[bytes, &answer, &swap]), 2));
        for (invalid, status) in [
            (duplicate, 4),
            (invalid_field(16), 4),
            (invalid_field(20 + "answer".len()), 4),
            (missing, (1 << 8) | 5),
            (incompatible, (2 << 8) | 6),
            // The same provider slot occupies ordinal one in this subset.
            (request(&[&domain, &bad_entry]), (1 << 8) | 6),
            (invalid_effect, 4),
            (missing_effects, 4),
            (trailing_effect_byte, 4),
            (bad_domain, 2),
            (truncated, 4),
        ]
        .into_iter()
        .chain(invalid_domains)
        {
            written = usize::MAX;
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
    if test >= 10 and test < 14 {{
        let domain_end = 56 + (read_little(request + 48, 8) as usize);
        let service = (response + domain_end - 5 - (test - 10)) as &mut u8;
        service.* = service.* ^ 1;
    }}
    if test == 9 {{
        let domain_end = 56 + (read_little(request + 48, 8) as usize);
        let feature = (response + domain_end - 1) as &mut u8;
        feature.* = feature.* ^ 128;
    }}
    let output_length = written as &mut usize;
    output_length.* = if test == 8 {{ capacity - 1 }} else {{ capacity }};
    0
}}

pub fun main(init: process::Init) process::ExitCode!() {{
    _ = init;
    let mut test: usize = 0;
    while test < 14 {{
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
        .output_timeout_for_runtime("run malformed query response client");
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
    super::archive::check(&package, &published, &["host_service"]);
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
        .output_timeout_for_runtime("run source-free static extern closure");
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
        .output_timeout_for_runtime("run second source-free static consumer");
    assert_eq!(second_output.status.code(), Some(42), "{second_output:?}");
}

#[test]
fn source_free_templates_call_bundled_native_dependencies() {
    template_dependency_client(false);
}

#[test]
fn static_library_retains_native_calls_instantiated_from_an_interface() {
    template_dependency_client(true);
}

fn template_dependency_client(republish: bool) {
    let _resources = nia_test_support::acquire_test_resources(TestWorkload::Build);
    let root = nia_test_support::test_dir("template-library-native-dependency");
    let dependency_dir = root.join("dependency");
    let wrapper_dir = root.join("wrapper");
    fs::create_dir_all(&dependency_dir).unwrap();
    fs::create_dir_all(&wrapper_dir).unwrap();
    let dependency_source = dependency_dir.join("provider.nia");
    let dependency_selection = dependency_dir.join("exports.toml");
    let dependency_package = dependency_dir.join("dist");
    fs::write(&dependency_source, "pub fun value() i32 { 42 }\n").unwrap();
    fs::write(
        &dependency_selection,
        "publisher='example'\nname='template_dep'\nseries='stable'\nlinkage='static'\nexports=['value']\n",
    )
    .unwrap();
    let dependency_publish = support::nia_command()
        .args(["emit", "--obj"])
        .arg(&dependency_source)
        .arg("--publish-library")
        .arg(&dependency_selection)
        .arg("--out-dir")
        .arg(&dependency_package)
        .arg("--release")
        .output_timeout_in_session("publish a native dependency used by a template");
    assert!(
        dependency_publish.status.success(),
        "{}",
        String::from_utf8_lossy(&dependency_publish.stderr)
    );

    let wrapper_source = wrapper_dir.join("provider.nia");
    let wrapper_selection = wrapper_dir.join("exports.toml");
    let wrapper_package = wrapper_dir.join("dist");
    fs::write(
        &wrapper_source,
        "using dep;\npub fun read[T](ignored:T) i32 { dep::value() }\n",
    )
    .unwrap();
    fs::write(
        &wrapper_selection,
        "publisher='example'\nname='template_wrapper'\nseries='stable'\nlinkage='interface'\ntemplates=['read']\n",
    )
    .unwrap();
    let dependency_mapping = format!(
        "dep={}",
        dependency_package.join("interface.nialib").display()
    );
    let wrapper_publish = support::nia_command()
        .args(["emit", "--obj"])
        .arg(&wrapper_source)
        .arg("-M")
        .arg(&dependency_mapping)
        .arg("--publish-library")
        .arg(&wrapper_selection)
        .arg("--out-dir")
        .arg(&wrapper_package)
        .arg("--release")
        .output_timeout_in_session("publish an interface template with a native dependency");
    assert!(
        wrapper_publish.status.success(),
        "{}",
        String::from_utf8_lossy(&wrapper_publish.stderr)
    );

    let wrapper_index = wrapper_package.join("interface.nialib");
    let bytes = fs::read(&wrapper_index).unwrap();
    let manifest: toml::Value = toml::from_str(std::str::from_utf8(&bytes[40..]).unwrap()).unwrap();
    let dependency = manifest["record"]["dependencies"]
        .as_array()
        .unwrap()
        .iter()
        .find(|dependency| dependency["alias"].as_str() == Some("dep"))
        .expect("the template dependency is recorded");
    assert_eq!(
        dependency["requirements"]["exports"][0]["name"].as_str(),
        Some("value"),
        "the template's external native call is a client requirement"
    );

    fs::remove_file(&dependency_source).unwrap();
    fs::remove_file(&dependency_selection).unwrap();
    fs::remove_file(&wrapper_source).unwrap();
    fs::remove_file(&wrapper_selection).unwrap();
    fs::remove_dir_all(&dependency_package).unwrap();
    let wrapper_mapping = format!("wrapper={}", wrapper_index.display());
    let (mapping, call) = if republish {
        let source = root.join("outer.nia");
        let selection = root.join("outer.toml");
        let package = root.join("outer");
        fs::write(
            &source,
            "using wrapper; pub fun answer() i32 { wrapper::read[i32](0) }",
        )
        .unwrap();
        fs::write(&selection, "publisher='example'\nname='outer'\nseries='stable'\nlinkage='static'\nexports=['answer']\n").unwrap();
        let output = support::nia_command()
            .args(["emit", "--obj"])
            .arg(&source)
            .args(["-M", &wrapper_mapping, "--publish-library"])
            .arg(&selection)
            .arg("--out-dir")
            .arg(&package)
            .arg("--release")
            .output_timeout_in_session("publish archive using an imported interface template");
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        fs::remove_file(source).unwrap();
        fs::remove_dir_all(wrapper_package).unwrap();
        let index = package.join("interface.nialib");
        let bytes = fs::read(&index).unwrap();
        let manifest: toml::Value = toml::from_str(str::from_utf8(&bytes[40..]).unwrap()).unwrap();
        let edge = manifest["record"]["dependencies"]
            .as_array()
            .unwrap()
            .iter()
            .find(|edge| edge["alias"].as_str() == Some("dep"))
            .expect("instantiating the interface creates a native dependency of the archive");
        assert_eq!(
            edge["requirements"]["exports"][0]["name"].as_str(),
            Some("value")
        );
        (format!("outer={}", index.display()), "outer::answer()")
    } else {
        (wrapper_mapping, "wrapper::read[i32](0)")
    };
    let client = root.join("client.nia");
    let executable = root.join(format!("client{}", std::env::consts::EXE_SUFFIX));
    fs::write(
        &client,
        format!(
            r#"using {};
using std::process;
pub fun main(init: process::Init) process::ExitCode!() {{
    _ = init;
    process::ExitCode({call})!
}}
"#,
            if republish { "outer" } else { "wrapper" }
        ),
    )
    .unwrap();
    let build = support::nia_command()
        .args(["emit", "--exe"])
        .arg(&client)
        .arg("-M")
        .arg(&mapping)
        .arg("-o")
        .arg(&executable)
        .output_timeout_in_session("link a source-free template's native dependency");
    assert!(
        build.status.success(),
        "{}",
        String::from_utf8_lossy(&build.stderr)
    );
    let output = std::process::Command::new(&executable)
        .output_timeout_for_runtime("run the source-free template dependency client");
    assert_eq!(output.status.code(), Some(42), "{output:?}");
}

#[test]
fn static_library_publication_carries_source_free_library_dependencies() {
    let _resources = nia_test_support::acquire_test_resources(TestWorkload::Build);
    let root = nia_test_support::test_dir("static-library-source-free-dependency");
    let dependency_dir = root.join("dependency");
    let left_dir = root.join("left");
    let right_dir = root.join("right");
    let provider_dir = root.join("provider");
    fs::create_dir_all(&dependency_dir).unwrap();
    fs::create_dir_all(&left_dir).unwrap();
    fs::create_dir_all(&right_dir).unwrap();
    fs::create_dir_all(&provider_dir).unwrap();

    let dependency_source = dependency_dir.join("provider.nia");
    let dependency_selection = dependency_dir.join("exports.toml");
    let dependency_package = dependency_dir.join("dist");
    fs::write(&dependency_source, "pub fun value() i32 { 42 }\n").unwrap();
    fs::write(
        &dependency_selection,
        "publisher='example'\nname='dependency'\nseries='stable'\nlinkage='static'\nexports=['value']\n",
    )
    .unwrap();
    let dependency_publish = support::nia_command()
        .args(["emit", "--obj"])
        .arg(&dependency_source)
        .arg("--publish-library")
        .arg(&dependency_selection)
        .arg("--out-dir")
        .arg(&dependency_package)
        .arg("--release")
        .output_timeout_in_session("publish static dependency library");
    assert!(
        dependency_publish.status.success(),
        "{}",
        String::from_utf8_lossy(&dependency_publish.stderr)
    );

    let dependency_mapping = format!(
        "dep={}",
        dependency_package.join("interface.nialib").display()
    );
    for (directory, library_name, increment) in [(&left_dir, "left", 1), (&right_dir, "right", 2)] {
        let source = directory.join("provider.nia");
        let selection = directory.join("exports.toml");
        let package = directory.join("dist");
        fs::write(
            &source,
            format!("using dep;\npub fun answer() i32 {{ dep::value() + {increment} }}\n"),
        )
        .unwrap();
        fs::write(
            &selection,
            format!(
                "publisher='example'\nname='{library_name}'\nseries='stable'\nlinkage='static'\nexports=['answer']\n"
            ),
        )
        .unwrap();
        let publication = support::nia_command()
            .args(["emit", "--obj"])
            .arg(&source)
            .arg("-M")
            .arg(&dependency_mapping)
            .arg("--publish-library")
            .arg(&selection)
            .arg("--out-dir")
            .arg(&package)
            .arg("--release")
            .output_timeout_in_session("publish static leaf with a library dependency");
        assert!(
            publication.status.success(),
            "{}",
            String::from_utf8_lossy(&publication.stderr)
        );
    }

    let provider_source = provider_dir.join("provider.nia");
    let provider_selection = provider_dir.join("exports.toml");
    let provider_package = provider_dir.join("dist");
    fs::write(
        &provider_source,
        "using left;\nusing right;\npub fun answer() i32 { left::answer() + right::answer() }\n",
    )
    .unwrap();
    fs::write(
        &provider_selection,
        "publisher='example'\nname='provider'\nseries='stable'\nlinkage='static'\nexports=['answer']\n",
    )
    .unwrap();
    let left_mapping = format!("left={}", left_dir.join("dist/interface.nialib").display());
    let right_mapping = format!(
        "right={}",
        right_dir.join("dist/interface.nialib").display()
    );
    let provider_publish = support::nia_command()
        .args(["emit", "--obj"])
        .arg(&provider_source)
        .arg("-M")
        .arg(&left_mapping)
        .arg("-M")
        .arg(&right_mapping)
        .arg("--publish-library")
        .arg(&provider_selection)
        .arg("--out-dir")
        .arg(&provider_package)
        .arg("--release")
        .output_timeout_in_session("publish static diamond root with two library dependencies");
    assert!(
        provider_publish.status.success(),
        "{}",
        String::from_utf8_lossy(&provider_publish.stderr)
    );
    fs::remove_file(&dependency_source).unwrap();
    fs::remove_file(&dependency_selection).unwrap();
    for directory in [&left_dir, &right_dir] {
        fs::remove_file(directory.join("provider.nia")).unwrap();
        fs::remove_file(directory.join("exports.toml")).unwrap();
    }
    fs::remove_file(&provider_source).unwrap();
    fs::remove_file(&provider_selection).unwrap();

    let client = root.join("client.nia");
    let executable = root.join(format!("client{}", std::env::consts::EXE_SUFFIX));
    fs::write(
        &client,
        r#"using provider;
using std::process;
pub fun main(init: process::Init) process::ExitCode!() {
    _ = init;
    process::ExitCode(provider::answer())!
}
"#,
    )
    .unwrap();
    let provider_mapping = format!(
        "provider={}",
        provider_package.join("interface.nialib").display()
    );
    let build = support::nia_command()
        .args(["emit", "--exe"])
        .arg(&client)
        .arg("-M")
        .arg(&provider_mapping)
        .arg("-o")
        .arg(&executable)
        .output_timeout_in_session("link source-free consumer through a static dependency");
    assert!(
        build.status.success(),
        "a published provider must carry its native library dependency closure: {}",
        String::from_utf8_lossy(&build.stderr)
    );
    let output = std::process::Command::new(&executable)
        .output_timeout_for_runtime("run source-free static dependency consumer");
    assert_eq!(output.status.code(), Some(87), "{output:?}");

    let child_identity = format!("example.dependency.stable.{}", nia_compat::PROTOCOL_EPOCH);
    let child_bucket = blake3::hash(child_identity.as_bytes()).to_hex().to_string();
    let left_identity = format!("example.left.stable.{}", nia_compat::PROTOCOL_EPOCH);
    let right_identity = format!("example.right.stable.{}", nia_compat::PROTOCOL_EPOCH);
    let left_dependency = provider_package
        .join("dependencies")
        .join(blake3::hash(left_identity.as_bytes()).to_hex().to_string())
        .join("dependencies")
        .join(&child_bucket);
    let right_dependency = provider_package
        .join("dependencies")
        .join(blake3::hash(right_identity.as_bytes()).to_hex().to_string())
        .join("dependencies")
        .join(&child_bucket);

    let missing_dependency = left_dependency.with_file_name("missing-dependency");
    fs::rename(&left_dependency, &missing_dependency).unwrap();
    let missing = support::nia_command()
        .arg("check")
        .arg(&client)
        .arg("-M")
        .arg(&provider_mapping)
        .output_timeout_in_session("reject a missing bundled library dependency");
    let diagnostic = String::from_utf8_lossy(&missing.stderr);
    assert!(
        !missing.status.success() && diagnostic.contains("cannot read bundled library dependency"),
        "missing dependency references must fail while resolving the closure: {diagnostic}"
    );
    fs::rename(&missing_dependency, &left_dependency).unwrap();

    let incompatible_dir = root.join("incompatible-dependency");
    fs::create_dir_all(&incompatible_dir).unwrap();
    let incompatible_source = incompatible_dir.join("provider.nia");
    let incompatible_selection = incompatible_dir.join("exports.toml");
    let incompatible_package = incompatible_dir.join("dist");
    fs::write(&incompatible_source, "pub fun value() bool { true }\n").unwrap();
    fs::write(
        &incompatible_selection,
        "publisher='example'\nname='dependency'\nseries='stable'\nlinkage='static'\nexports=['value']\n",
    )
    .unwrap();
    let incompatible_publish = support::nia_command()
        .args(["emit", "--obj"])
        .arg(&incompatible_source)
        .arg("--publish-library")
        .arg(&incompatible_selection)
        .arg("--out-dir")
        .arg(&incompatible_package)
        .arg("--release")
        .output_timeout_in_session("publish an ABI-incompatible dependency replacement");
    assert!(
        incompatible_publish.status.success(),
        "{}",
        String::from_utf8_lossy(&incompatible_publish.stderr)
    );
    let copy_package_files = |source: &Path, destination: &Path| {
        for entry in fs::read_dir(source).unwrap() {
            let entry = entry.unwrap();
            if entry.file_type().unwrap().is_file() {
                fs::copy(entry.path(), destination.join(entry.file_name())).unwrap();
            }
        }
    };
    copy_package_files(&incompatible_package, &left_dependency);
    let rejected = support::nia_command()
        .arg("check")
        .arg(&client)
        .arg("-M")
        .arg(&provider_mapping)
        .output_timeout_in_session("reject a changed transitive static ABI requirement");
    let diagnostic = String::from_utf8_lossy(&rejected.stderr);
    assert!(
        !rejected.status.success()
            && diagnostic.contains("does not satisfy its recorded requirements")
            && diagnostic.contains("result"),
        "the dependency closure must validate the roots compiled by its provider: {diagnostic}"
    );

    copy_package_files(&dependency_package, &left_dependency);
    let compatible_dir = root.join("compatible-dependency");
    fs::create_dir_all(&compatible_dir).unwrap();
    let compatible_source = compatible_dir.join("provider.nia");
    let compatible_selection = compatible_dir.join("exports.toml");
    let compatible_package = compatible_dir.join("dist");
    fs::write(&compatible_source, "pub fun value() i32 { 99 }\n").unwrap();
    fs::write(
        &compatible_selection,
        "publisher='example'\nname='dependency'\nseries='stable'\nlinkage='static'\nexports=['value']\n",
    )
    .unwrap();
    let compatible_publish = support::nia_command()
        .args(["emit", "--obj"])
        .arg(&compatible_source)
        .arg("--publish-library")
        .arg(&compatible_selection)
        .arg("--out-dir")
        .arg(&compatible_package)
        .arg("--release")
        .output_timeout_in_session("publish a same-ABI library with a different implementation");
    assert!(
        compatible_publish.status.success(),
        "{}",
        String::from_utf8_lossy(&compatible_publish.stderr)
    );
    copy_package_files(&compatible_package, &right_dependency);
    let conflicting = support::nia_command()
        .arg("check")
        .arg(&client)
        .arg("-M")
        .arg(&provider_mapping)
        .output_timeout_in_session("reject conflicting same-identity transitive archives");
    let diagnostic = String::from_utf8_lossy(&conflicting.stderr);
    assert!(
        !conflicting.status.success()
            && diagnostic.contains("conflicting native library")
            && diagnostic.contains("provider -> left -> dep")
            && diagnostic.contains("provider -> right -> dep"),
        "the diamond must reject two different owners for one library identity: {diagnostic}"
    );
}
