// SPDX-License-Identifier: GPL-3.0-or-later
use super::{TestWorkload, fs, publish};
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
    let image = fs::read_dir(&dist)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .find(|path| {
            path.extension()
                .is_some_and(|ext| ext == std::env::consts::DLL_EXTENSION)
        })
        .unwrap();
    let symbol = image.file_stem().unwrap().to_str().unwrap();
    let symbol = CString::new(symbol.strip_prefix("lib").unwrap_or(symbol)).unwrap();
    let image = NativeImage::open(&image);
    let query = image.query(&symbol);
    let index = fs::read(dist.join("interface.nialib")).unwrap();
    #[derive(serde::Deserialize)]
    struct Index {
        target: String,
        compiler: String,
        interface: nia_package_metadata::library::Interface,
    }
    let index: Index = toml::from_str(str::from_utf8(&index[40..]).unwrap()).unwrap();
    let identity = format!("example.frames.stable.{}", nia_compat::PROTOCOL_EPOCH);
    let domain = record(1, &[&identity, &index.target, &index.compiler]);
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
