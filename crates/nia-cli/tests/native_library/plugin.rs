// SPDX-License-Identifier: GPL-3.0-or-later
use super::{publish, publish_series, publish_with_linkage, shared_image, support};
use nia_test_support::{CommandExt, TestWorkload};
use std::{fs, path::Path, process::Command};

#[cfg(any(all(windows, target_arch = "x86_64"), all(unix, target_os = "linux")))]
use std::{io::Write, time::Duration};

#[cfg(any(all(windows, target_arch = "x86_64"), target_os = "linux"))]
fn run_lifecycle_client(executable: &Path, image: &Path, check: impl FnOnce()) {
    let mut child = nia_test_support::InteractiveChild::spawn_for_runtime(
        Command::new(executable).arg(image),
        "plugin lifecycle client",
    );
    let timeout = Duration::from_secs(10);
    assert_eq!(child.read_byte_and_close_stdout(timeout), b'R');
    check();
    child.take_stdin().unwrap().write_all(&[1]).unwrap();
    assert_eq!(
        child.wait_timeout(timeout).code(),
        Some(0),
        "{}",
        child.stderr_tail()
    );
}

fn publish_escape_effect_library(root: &Path, directory: &str, retain_context: bool) {
    let source = root.join(format!("{directory}.nia"));
    let selection = root.join(format!("{directory}.toml"));
    let body = if retain_context {
        "static mut remembered: usize = 0;\n\
         pub fun forward(callback: &extern fun(i32, &mut opaque) i32, context: &mut opaque) i32 {\n\
             _ = callback;\n\
             remembered = context as usize;\n\
             39i32\n\
         }"
    } else {
        "pub fun forward(callback: &extern fun(i32, &mut opaque) i32, context: &mut opaque) i32 {\n\
             _ = callback;\n\
             _ = context;\n\
             39i32\n\
         }"
    };
    fs::write(&source, body).unwrap();
    fs::write(
        &selection,
        "publisher='example'\nname='callback_plugin'\nseries='stable'\nlinkage='shared'\nexports=['forward']\ntemplates=[]\n",
    )
    .unwrap();
    let output = support::nia_command()
        .args(["emit", "--obj"])
        .arg(&source)
        .args(["--publish-library"])
        .arg(&selection)
        .arg("--out-dir")
        .arg(root.join(directory))
        .arg("--release")
        .output_timeout_in_session("publish plugin escape-effect fixture");
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    fs::remove_file(source).unwrap();
    fs::remove_file(selection).unwrap();
}

pub(super) fn build_plugin_client(source: &Path, index: &Path, executable: &Path) {
    let map = format!("frames={}", index.display());
    let output = support::nia_command()
        .args(["emit", "--exe"])
        .arg(source)
        .args(["--plugin", &map, "-o"])
        .arg(executable)
        .output_timeout_in_session("build plugin client");
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[cfg(any(all(windows, target_arch = "x86_64"), all(unix, target_os = "linux")))]
fn publish_single_answer_interface(root: &Path, name: &str) -> std::path::PathBuf {
    let provider = root.join("provider.nia");
    let selection = root.join("exports.toml");
    let package = root.join("provider");
    fs::write(&provider, "pub fun answer() i32 { 42 }\n").unwrap();
    fs::write(
        &selection,
        format!(
            "publisher='example'\nname='{name}'\nseries='stable'\nlinkage='shared'\nexports=['answer']\n"
        ),
    )
    .unwrap();
    let published = support::nia_command()
        .args(["emit", "--obj"])
        .arg(&provider)
        .args(["--publish-library"])
        .arg(&selection)
        .arg("--out-dir")
        .arg(&package)
        .arg("--release")
        .output_timeout_in_session("publish plugin lifecycle interface");
    assert!(
        published.status.success(),
        "{}",
        String::from_utf8_lossy(&published.stderr)
    );
    package.join("interface.nialib")
}

#[cfg(all(windows, target_arch = "x86_64"))]
fn build_forwarded_query_image(root: &Path, symbol: &str) -> std::path::PathBuf {
    let dependency_source = root.join("query-dependency.c");
    let dependency_object = root.join("query-dependency.obj");
    let dependency_image = root.join("query_dependency.dll");
    let dependency_import = root.join("query_dependency.lib");
    let forwarder_source = root.join("forwarder.c");
    let forwarder_object = root.join("forwarder.obj");
    let forwarder_definition = root.join("forwarder.def");
    let forwarder_image = root.join("forwarder.dll");
    fs::write(
        &dependency_source,
        format!(
            "__declspec(dllexport) unsigned int {symbol}(const unsigned char *request, unsigned long long request_len, unsigned char *response, unsigned long long capacity, unsigned long long *written) {{ (void)request; (void)request_len; (void)response; (void)capacity; (void)written; return 4; }}\n"
        ),
    )
    .unwrap();
    fs::write(
        &forwarder_source,
        format!(
            "__declspec(dllimport) unsigned int {symbol}(const unsigned char *request, unsigned long long request_len, unsigned char *response, unsigned long long capacity, unsigned long long *written);\n__declspec(dllexport) unsigned int force_dependency_load(void) {{ return {symbol}(0, 0, 0, 0, 0); }}\n"
        ),
    )
    .unwrap();
    fs::write(
        &forwarder_definition,
        format!("LIBRARY forwarder\nEXPORTS\n    {symbol}=query_dependency.{symbol}\n"),
    )
    .unwrap();

    let compiled_dependency = Command::new("clang-cl")
        .args(["/nologo", "/c", "/GS-", "/Zl"])
        .arg(format!("/Fo{}", dependency_object.display()))
        .arg(&dependency_source)
        .output_timeout_in_session("compile forwarded query dependency");
    assert!(
        compiled_dependency.status.success(),
        "{}",
        String::from_utf8_lossy(&compiled_dependency.stderr)
    );
    let linked_dependency = Command::new("lld-link")
        .args([
            "/nologo",
            "/dll",
            "/noentry",
            "/machine:x64",
            "/nodefaultlib",
        ])
        .arg(format!("/out:{}", dependency_image.display()))
        .arg(format!("/implib:{}", dependency_import.display()))
        .arg(&dependency_object)
        .output_timeout_in_session("link forwarded query dependency");
    assert!(
        linked_dependency.status.success(),
        "{}",
        String::from_utf8_lossy(&linked_dependency.stderr)
    );

    let compiled_forwarder = Command::new("clang-cl")
        .args(["/nologo", "/c", "/GS-", "/Zl"])
        .arg(format!("/Fo{}", forwarder_object.display()))
        .arg(&forwarder_source)
        .output_timeout_in_session("compile forwarded query image");
    assert!(
        compiled_forwarder.status.success(),
        "{}",
        String::from_utf8_lossy(&compiled_forwarder.stderr)
    );
    let linked_forwarder = Command::new("lld-link")
        .args([
            "/nologo",
            "/dll",
            "/noentry",
            "/machine:x64",
            "/nodefaultlib",
        ])
        .arg(format!("/out:{}", forwarder_image.display()))
        .arg(format!("/implib:{}", root.join("forwarder.lib").display()))
        .arg(format!("/def:{}", forwarder_definition.display()))
        .arg(&forwarder_object)
        .arg(&dependency_import)
        .output_timeout_in_session("link forwarded query image");
    assert!(
        linked_forwarder.status.success(),
        "{}",
        String::from_utf8_lossy(&linked_forwarder.stderr)
    );
    forwarder_image
}

#[cfg(all(windows, target_arch = "x86_64"))]
fn assert_forwarded_query_has_dependency_owner(image_path: &Path, symbol: &str) {
    use std::{
        ffi::{CString, c_char, c_void},
        os::windows::ffi::OsStrExt,
    };

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn LoadLibraryExW(path: *const u16, file: *mut c_void, flags: u32) -> *mut c_void;
        fn GetProcAddress(image: *mut c_void, name: *const c_char) -> *mut c_void;
        fn GetModuleHandleExW(flags: u32, address: usize, owner: *mut *mut c_void) -> i32;
        fn FreeLibrary(image: *mut c_void) -> i32;
    }

    let wide_path = image_path
        .as_os_str()
        .encode_wide()
        .chain([0])
        .collect::<Vec<_>>();
    let symbol = CString::new(symbol).unwrap();
    // SAFETY: the fixture image exists, and both buffers are NUL terminated.
    let image = unsafe { LoadLibraryExW(wide_path.as_ptr(), std::ptr::null_mut(), 0x900) };
    assert!(!image.is_null(), "cannot load {}", image_path.display());
    // SAFETY: image is live and symbol is NUL terminated.
    let address = unsafe { GetProcAddress(image, symbol.as_ptr()) };
    assert!(!address.is_null(), "forwarded query export is unresolved");
    let mut owner = std::ptr::null_mut();
    // SAFETY: FROM_ADDRESS identifies the live function pointer, and owner is writable.
    let found = unsafe { GetModuleHandleExW(6, address as usize, &mut owner) };
    assert_ne!(found, 0, "cannot identify forwarded query owner");
    assert_ne!(
        owner, image,
        "fixture query unexpectedly belongs to its wrapper"
    );
    // SAFETY: this test owns the reference returned by LoadLibraryExW.
    assert_ne!(unsafe { FreeLibrary(image) }, 0);
}

#[cfg(any(all(windows, target_arch = "x86_64"), unix))]
pub(super) fn query_reply(slots: &str) -> String {
    r#"
    if (request == NULL || response == NULL || written == NULL || request_len < 40) return 4;
    uintptr_t entries[] = { ENTRIES };
    size_t count = sizeof(entries) / sizeof(entries[0]);
    if (read_little(request + 24, 4) != count + 1) return 3;
    size_t word = sizeof(uintptr_t);
    size_t prefix = (request_len + word - 1) / word * word;
    size_t response_size = prefix + count * word;
    if (capacity < response_size) { *written = response_size; return 1; }
    for (size_t index = 0; index < request_len; ++index) response[index] = request[index];
    for (size_t index = request_len; index < prefix; ++index) response[index] = 0;
    write_little(response + 12, 4, 1);
    write_little(response + 16, 8, response_size);
    write_little(response + 28, 4, count);
    write_little(response + 32, 8, prefix);
    for (size_t index = 0; index < count; ++index) write_little(response + prefix + index * word, word, entries[index]);
    *written = response_size;
    return 0;"#.replace("ENTRIES", slots)
}

#[cfg(any(all(windows, target_arch = "x86_64"), unix))]
pub(super) fn build_query_probe_image(
    root: &Path,
    symbol: &str,
    declarations: &str,
    query_body: &str,
) -> std::path::PathBuf {
    let source = root.join("query-lifecycle-probe.c");
    let image = root.join(format!(
        "query_lifecycle_probe.{}",
        std::env::consts::DLL_EXTENSION
    ));
    fs::write(
        &source,
        format!(
            r#"#include <stddef.h>
#include <stdint.h>

static int32_t answer(void) {{ return 73; }}
{declarations}

static uint64_t read_little(const unsigned char *bytes, size_t width) {{
    uint64_t value = 0;
    for (size_t index = 0; index < width; ++index) value |= (uint64_t)bytes[index] << (index * 8);
    return value;
}}

static void write_little(unsigned char *bytes, size_t width, uint64_t value) {{
    for (size_t index = 0; index < width; ++index) bytes[index] = (unsigned char)(value >> (index * 8));
}}

#ifdef _WIN32
__declspec(dllexport)
#else
__attribute__((visibility("default")))
#endif
unsigned int {symbol}(
    const unsigned char *request, size_t request_len, unsigned char *response,
    size_t capacity, size_t *written) {{
{query_body}
}}
"#
        ),
    )
    .unwrap();
    #[cfg(windows)]
    {
        let object = root.join("query-lifecycle-probe.obj");
        let import_library = root.join("query_lifecycle_probe.lib");
        let compiled = Command::new("clang-cl")
            .args(["/nologo", "/c", "/GS-", "/Zl"])
            .arg(format!("/Fo{}", object.display()))
            .arg(&source)
            .output_timeout_in_session("compile Windows plugin query probe");
        assert!(
            compiled.status.success(),
            "{}",
            String::from_utf8_lossy(&compiled.stderr)
        );
        let linked = Command::new("lld-link")
            .args([
                "/nologo",
                "/dll",
                "/noentry",
                "/machine:x64",
                "/nodefaultlib",
            ])
            .arg(format!("/out:{}", image.display()))
            .arg(format!("/implib:{}", import_library.display()))
            .arg(&object)
            .output_timeout_in_session("link Windows plugin query probe");
        assert!(
            linked.status.success(),
            "{}",
            String::from_utf8_lossy(&linked.stderr)
        );
    }
    #[cfg(unix)]
    {
        let flags = if cfg!(target_os = "macos") {
            &["-dynamiclib"][..]
        } else {
            &["-shared", "-Wl,--no-undefined"][..]
        };
        let built = Command::new("cc")
            .arg("-fPIC")
            .args(flags)
            .arg("-o")
            .arg(&image)
            .arg(&source)
            .output_timeout_in_session("build query probe image");
        assert!(built.status.success(), "{built:?}");
    }
    image
}

#[cfg(all(windows, target_arch = "x86_64"))]
fn build_windows_pin_probe_image(root: &Path, symbol: &str) -> std::path::PathBuf {
    build_query_probe_image(root, symbol, "", &query_reply("(uintptr_t)&answer"))
}

#[cfg(all(windows, target_arch = "x86_64"))]
fn build_windows_release_probe_image(root: &Path, symbol: &str) -> std::path::PathBuf {
    let query_body = format!(
        "    if (query_calls++ == 0) return 4;\n{}",
        query_reply("(uintptr_t)&answer")
    );
    build_query_probe_image(
        root,
        symbol,
        "static uint32_t query_calls = 0;",
        &query_body,
    )
}

#[cfg(all(windows, target_arch = "x86_64"))]
#[test]
fn plugin_rejects_a_query_forwarded_from_a_dependency_image() {
    let _resources = nia_test_support::acquire_test_resources(TestWorkload::Build);
    let root = nia_test_support::test_dir("plugin-forwarded-query-owner");
    publish(&root, "provider", "i32", 2);
    let index = root.join("provider/interface.nialib");
    let symbol = super::PublishedIndex::read(&index).symbol();
    let forwarded_image = build_forwarded_query_image(&root, &symbol);
    assert_forwarded_query_has_dependency_owner(&forwarded_image, &symbol);

    let source = root.join("client.nia");
    fs::write(
        &source,
        r#"using frames;
using std::plugin::LoadError;
using std::process;
pub fun main(init: process::Init) process::ExitCode!() {
    let path = match init.args().get(1) {
        ?value => value,
        null => return process::ExitCode(10)!,
    };
    match frames::load(path.bytes()) {
        LoadError::MissingQuery! => process::ExitCode(0)!,
        LoadError::Incompatible! => process::ExitCode(11)!,
        LoadError::OpenFailed! => process::ExitCode(12)!,
        _ => process::ExitCode(13)!,
    }
}
"#,
    )
    .unwrap();
    let executable = root.join(format!("client{}", std::env::consts::EXE_SUFFIX));
    let mapping = format!("frames={}", index.display());
    let built = support::nia_command()
        .args(["emit", "--exe"])
        .arg(&source)
        .args(["--plugin", &mapping, "-o"])
        .arg(&executable)
        .output_timeout_in_session("build client for forwarded query owner test");
    assert!(
        built.status.success(),
        "{}",
        String::from_utf8_lossy(&built.stderr)
    );
    let run = Command::new(&executable)
        .arg(&forwarded_image)
        .output_timeout_for_runtime("reject query address forwarded from another image");
    assert_eq!(run.status.code(), Some(0), "{run:?}");
}

#[cfg(all(windows, target_arch = "x86_64"))]
#[test]
fn plugin_loads_dependencies_from_the_selected_image_directory() {
    let _resources = nia_test_support::acquire_test_resources(TestWorkload::Build);
    let root = nia_test_support::test_dir("plugin-image-directory-dependency");
    publish(&root, "provider", "i32", 2);
    let index = root.join("provider/interface.nialib");
    let symbol = super::PublishedIndex::read(&index).symbol();
    let image_dir = root.join("image");
    fs::create_dir(&image_dir).unwrap();
    let image = build_forwarded_query_image(&image_dir, &symbol);

    let source = root.join("client.nia");
    fs::write(
        &source,
        r#"using frames;
using std::plugin::LoadError;
using std::process;
pub fun main(init: process::Init) process::ExitCode!() {
    let path = match init.args().get(1) {
        ?value => value,
        null => return process::ExitCode(10)!,
    };
    match frames::load(path.bytes()) {
        LoadError::MissingQuery! => process::ExitCode(0)!,
        LoadError::OpenFailed! => process::ExitCode(11)!,
        _ => process::ExitCode(12)!,
    }
}
"#,
    )
    .unwrap();
    let executable = root.join(format!("client{}", std::env::consts::EXE_SUFFIX));
    let mapping = format!("frames={}", index.display());
    let built = support::nia_command()
        .args(["emit", "--exe"])
        .arg(&source)
        .args(["--plugin", &mapping, "-o"])
        .arg(&executable)
        .output_timeout_in_session("build image-directory dependency client");
    assert!(
        built.status.success(),
        "{}",
        String::from_utf8_lossy(&built.stderr)
    );
    let elsewhere = root.join("elsewhere");
    fs::create_dir(&elsewhere).unwrap();
    let run = Command::new(&executable)
        .current_dir(&elsewhere)
        .arg(&image)
        .output_timeout_for_runtime("load dependency beside selected image");
    assert_eq!(run.status.code(), Some(0), "{run:?}");
}

#[cfg(all(unix, target_os = "linux"))]
fn build_linux_dependency_query_image(root: &Path, symbol: &str) -> std::path::PathBuf {
    let dependency_source = root.join("query-dependency.c");
    let dependency_image = root.join("libquery_dependency.so");
    let wrapper_source = root.join("query-wrapper.c");
    let wrapper_image = root.join("query-wrapper.so");
    let signature = format!(
        "unsigned int {symbol}(const unsigned char*, unsigned long, unsigned char*, unsigned long, unsigned long*)"
    );
    fs::write(
        &dependency_source,
        format!(
            "#include <stddef.h>\n__attribute__((visibility(\"default\"))) unsigned int {symbol}(const unsigned char *request, size_t request_len, unsigned char *response, size_t capacity, size_t *written) {{ (void)request; (void)request_len; (void)response; (void)capacity; (void)written; return 4; }}\n"
        ),
    )
    .unwrap();
    fs::write(
        &wrapper_source,
        format!(
            "#include <stddef.h>\nextern {signature};\n__attribute__((visibility(\"default\"))) unsigned int force_dependency_load(void) {{ return {symbol}(0, 0, 0, 0, 0); }}\n"
        ),
    )
    .unwrap();

    let dependency = Command::new("cc")
        .args(["-fPIC", "-shared", "-Wl,--no-undefined", "-o"])
        .arg(&dependency_image)
        .arg(&dependency_source)
        .output_timeout_in_session("build Linux query dependency");
    assert!(
        dependency.status.success(),
        "{}",
        String::from_utf8_lossy(&dependency.stderr)
    );
    let wrapper = Command::new("cc")
        .args([
            "-fPIC",
            "-shared",
            "-Wl,--no-as-needed",
            "-Wl,-rpath,$ORIGIN",
            "-o",
        ])
        .arg(&wrapper_image)
        .arg(&wrapper_source)
        .arg(&dependency_image)
        .output_timeout_in_session("build Linux query wrapper");
    assert!(
        wrapper.status.success(),
        "{}",
        String::from_utf8_lossy(&wrapper.stderr)
    );
    wrapper_image
}

#[cfg(all(unix, target_os = "linux"))]
#[test]
fn plugin_rejects_a_query_resolved_from_a_linux_dependency_image() {
    let _resources = nia_test_support::acquire_test_resources(TestWorkload::Build);
    let root = nia_test_support::test_dir("plugin-linux-query-owner");
    publish(&root, "provider", "i32", 2);
    let index = root.join("provider/interface.nialib");
    let symbol = super::PublishedIndex::read(&index).symbol();
    let wrapper = build_linux_dependency_query_image(&root, &symbol);

    let source = root.join("client.nia");
    fs::write(
        &source,
        r#"using frames;
using std::plugin::LoadError;
using std::process;
pub fun main(init: process::Init) process::ExitCode!() {
    _ = init;
    let path = match init.args().get(1) {
        ?value => value,
        null => return process::ExitCode(10)!,
    };
    match frames::load(path.bytes()) {
        LoadError::MissingQuery! => process::ExitCode(0)!,
        LoadError::OpenFailed! => process::ExitCode(11)!,
        _ => process::ExitCode(12)!,
    }
}
"#,
    )
    .unwrap();
    let executable = root.join("client");
    let mapping = format!("frames={}", index.display());
    let built = support::nia_command()
        .args(["emit", "--exe"])
        .arg(&source)
        .args(["--plugin", &mapping, "-o"])
        .arg(&executable)
        .output_timeout_in_session("build Linux query owner client");
    assert!(
        built.status.success(),
        "{}",
        String::from_utf8_lossy(&built.stderr)
    );
    let elsewhere = root.join("elsewhere");
    fs::create_dir(&elsewhere).unwrap();
    let run = Command::new(&executable)
        .current_dir(&elsewhere)
        .arg(&wrapper)
        .output_timeout_for_runtime("reject Linux dependency query owner");
    assert_eq!(run.status.code(), Some(0), "{run:?}");
}

#[cfg(all(unix, target_os = "linux"))]
fn build_linux_lifecycle_probe_image(
    root: &Path,
    symbol: &str,
    marker: &Path,
    query_body: &str,
) -> std::path::PathBuf {
    let marker = marker
        .display()
        .to_string()
        .replace('\\', "\\\\")
        .replace('"', "\\\"");
    let lifecycle = format!(
        r#"
#include <stdio.h>

static const char *marker = "{marker}";

static void append_marker(const char *value) {{
    FILE *file = fopen(marker, "a");
    if (file == NULL) return;
    fputs(value, file);
    fclose(file);
}}

__attribute__((constructor)) static void loaded(void) {{ append_marker("loaded\n"); }}
__attribute__((destructor)) static void unloaded(void) {{ append_marker("unloaded\n"); }}
"#
    );
    build_query_probe_image(root, symbol, &lifecycle, query_body)
}

#[cfg(all(unix, target_os = "linux"))]
#[test]
fn plugin_releases_a_failed_linux_image_before_publishing_or_retrying() {
    let _resources = nia_test_support::acquire_test_resources(TestWorkload::Build);
    let root = nia_test_support::test_dir("plugin-linux-failed-image-unload");
    publish(&root, "provider", "i32", 2);
    let index = root.join("provider/interface.nialib");
    let symbol = super::PublishedIndex::read(&index).symbol();
    let marker = root.join("lifecycle.log");
    let image = build_linux_lifecycle_probe_image(
        &root,
        &symbol,
        &marker,
        "    (void)request; (void)request_len; (void)response; (void)capacity; (void)written;\n    return 4;",
    );

    let source = root.join("client.nia");
    fs::write(
        &source,
        r#"using frames;
using std::io;
using std::io::Reader;
using std::io::Writer;
using std::plugin::LoadError;
using std::process;

pub fun main(init: process::Init) process::ExitCode!() {
    let path = match init.args().get(1) {
        ?value => value,
        null => return process::ExitCode(10)!,
    };
    match frames::load(path.bytes()) {
        LoadError::Incompatible! => {},
        _ => return process::ExitCode(11)!,
    }
    match frames::load(path.bytes()) {
        LoadError::Incompatible! => {},
        _ => return process::ExitCode(12)!,
    }
    let mut buffer: [u8; 8] = [0; 8];
    let mut stdout = io::FileWriter::stdout(&mut buffer[..]);
    stdout.writeByte(b'R').?;
    stdout.flush().?;
    let mut byte: [u8; 1] = [0];
    let mut input = io::FileReader::stdin(&mut byte[..]);
    _ = input.read(&mut byte[..]);
    process::ExitCode(0)!
}
"#,
    )
    .unwrap();
    let executable = root.join("client");
    let mapping = format!("frames={}", index.display());
    let built = support::nia_command()
        .args(["emit", "--exe"])
        .arg(&source)
        .args(["--plugin", &mapping, "-o"])
        .arg(&executable)
        .output_timeout_in_session("build Linux failed-image lifecycle client");
    assert!(
        built.status.success(),
        "{}",
        String::from_utf8_lossy(&built.stderr)
    );

    run_lifecycle_client(&executable, &image, || {
        assert_eq!(
            fs::read_to_string(&marker).unwrap(),
            "loaded\nunloaded\nloaded\nunloaded\n",
            "each failed binding must unload its image before returning"
        );
    });
}

#[cfg(all(unix, target_os = "linux"))]
#[test]
fn plugin_keeps_a_successful_linux_image_pinned_until_process_exit() {
    let _resources = nia_test_support::acquire_test_resources(TestWorkload::Build);
    let root = nia_test_support::test_dir("plugin-linux-successful-image-pin");
    let index = publish_single_answer_interface(&root, "linux_pin_probe");
    let symbol = super::PublishedIndex::read(&index).symbol();
    let marker = root.join("lifecycle.log");
    let image = build_linux_lifecycle_probe_image(
        &root,
        &symbol,
        &marker,
        &query_reply("(uintptr_t)&answer"),
    );

    let source = root.join("client.nia");
    fs::write(
        &source,
        r#"using frames;
using std::io;
using std::io::Reader;
using std::io::Writer;
using std::plugin::LoadError;
using std::process;

pub fun main(init: process::Init) process::ExitCode!() {
    let path = match init.args().get(1) {
        ?value => value,
        null => return process::ExitCode(10)!,
    };
    match frames::load(path.bytes()) {
        ! _ => {},
        _ => return process::ExitCode(11)!,
    }
    if frames::answer() != 73 { return process::ExitCode(12)!; }
    let mut buffer: [u8; 8] = [0; 8];
    let mut stdout = io::FileWriter::stdout(&mut buffer[..]);
    stdout.writeByte(b'R').?;
    stdout.flush().?;
    let mut inputByte: [u8; 1] = [0];
    let mut stdin = io::FileReader::stdin(&mut inputByte[..]);
    _ = stdin.read(&mut inputByte[..]);
    let mut call: usize = 0;
    while call < 64 {
        if frames::answer() != 73 { return process::ExitCode(13)!; }
        call += 1;
    }
    process::ExitCode(0)!
}
"#,
    )
    .unwrap();
    let executable = root.join("client");
    let mapping = format!("frames={}", index.display());
    let built = support::nia_command()
        .args(["emit", "--exe"])
        .arg(&source)
        .args(["--plugin", &mapping, "-o"])
        .arg(&executable)
        .output_timeout_in_session("build Linux successful pin lifecycle client");
    assert!(
        built.status.success(),
        "{}",
        String::from_utf8_lossy(&built.stderr)
    );

    run_lifecycle_client(&executable, &image, || {
        assert_eq!(
            fs::read_to_string(&marker).unwrap(),
            "loaded\n",
            "successful binding must keep the image mapped while its slots are live"
        );
    });
}

#[cfg(all(windows, target_arch = "x86_64"))]
#[test]
fn plugin_keeps_a_successful_windows_image_pinned_until_process_exit() {
    let _resources = nia_test_support::acquire_test_resources(TestWorkload::Build);
    let root = nia_test_support::test_dir("plugin-windows-successful-image-pin");
    let index = publish_single_answer_interface(&root, "windows_pin_probe");
    let symbol = super::PublishedIndex::read(&index).symbol();
    let image = build_windows_pin_probe_image(&root, &symbol);

    let source = root.join("client.nia");
    fs::write(
        &source,
        r#"using frames;
using std::io;
using std::io::Reader;
using std::io::Writer;
using std::process;

pub fun main(init: process::Init) process::ExitCode!() {
    let path = match init.args().get(1) {
        ?value => value,
        null => return process::ExitCode(10)!,
    };
    match frames::load(path.bytes()) {
        ! _ => {},
        _ => return process::ExitCode(11)!,
    }
    if frames::answer() != 73 { return process::ExitCode(12)!; }
    let mut buffer: [u8; 8] = [0; 8];
    let mut stdout = io::FileWriter::stdout(&mut buffer[..]);
    stdout.writeByte(b'R').?;
    stdout.flush().?;
    let mut inputByte: [u8; 1] = [0];
    let mut stdin = io::FileReader::stdin(&mut inputByte[..]);
    _ = stdin.read(&mut inputByte[..]);
    let mut call: usize = 0;
    while call < 64 {
        if frames::answer() != 73 { return process::ExitCode(13)!; }
        call += 1;
    }
    process::ExitCode(0)!
}
"#,
    )
    .unwrap();
    let executable = root.join(format!("client{}", std::env::consts::EXE_SUFFIX));
    let mapping = format!("frames={}", index.display());
    let built = support::nia_command()
        .args(["emit", "--exe"])
        .arg(&source)
        .args(["--plugin", &mapping, "-o"])
        .arg(&executable)
        .output_timeout_in_session("build Windows successful pin lifecycle client");
    assert!(
        built.status.success(),
        "{}",
        String::from_utf8_lossy(&built.stderr)
    );

    run_lifecycle_client(&executable, &image, || {});
}

#[cfg(all(windows, target_arch = "x86_64"))]
#[test]
fn plugin_releases_a_failed_windows_image_before_retrying() {
    let _resources = nia_test_support::acquire_test_resources(TestWorkload::Build);
    let root = nia_test_support::test_dir("plugin-windows-failed-image-release");
    let index = publish_single_answer_interface(&root, "windows_release_probe");
    let symbol = super::PublishedIndex::read(&index).symbol();
    let image = build_windows_release_probe_image(&root, &symbol);

    let source = root.join("client.nia");
    fs::write(
        &source,
        r#"using frames;
using std::plugin::LoadError;
using std::process;

pub fun main(init: process::Init) process::ExitCode!() {
    let path = match init.args().get(1) {
        ?value => value,
        null => return process::ExitCode(10)!,
    };
    match frames::load(path.bytes()) {
        LoadError::Incompatible! => {},
        _ => return process::ExitCode(11)!,
    }
    if frames::isCompatible() { return process::ExitCode(12)!; }
    match frames::load(path.bytes()) {
        LoadError::Incompatible! => {},
        _ => return process::ExitCode(13)!,
    }
    if frames::isCompatible() { return process::ExitCode(14)!; }
    process::ExitCode(0)!
}
"#,
    )
    .unwrap();
    let executable = root.join(format!("client{}", std::env::consts::EXE_SUFFIX));
    let mapping = format!("frames={}", index.display());
    let built = support::nia_command()
        .args(["emit", "--exe"])
        .arg(&source)
        .args(["--plugin", &mapping, "-o"])
        .arg(&executable)
        .output_timeout_in_session("build Windows failed-release lifecycle client");
    assert!(
        built.status.success(),
        "{}",
        String::from_utf8_lossy(&built.stderr)
    );
    let run = Command::new(&executable)
        .arg(&image)
        .output_timeout_for_runtime("verify failed Windows image is released before retry");
    assert_eq!(run.status.code(), Some(0), "{run:?}");
}

fn build_concurrent_plugin_client(root: &Path, target: Option<&str>) -> std::path::PathBuf {
    let package = super::shared::publish_for(
        root,
        "concurrent",
        "pub fun answer() i32 { 42 }",
        None,
        "shared",
        target,
    );
    let index = package.join("interface.nialib");
    let symbol = super::PublishedIndex::read(&index).symbol();
    let source = root.join("client.nia");
    fs::write(
        &source,
        include_str!("plugin_concurrency.nia").replace("QUERY_SYMBOL", &symbol),
    )
    .unwrap();
    let executable = root.join(format!("client{}", std::env::consts::EXE_SUFFIX));
    let mut command = support::nia_command();
    if let Some(target) = target {
        command.args(["--target", target]);
    }
    let built = command
        .args(["emit", "--exe"])
        .arg(&source)
        .arg("--plugin")
        .arg(format!("frames={}", index.display()))
        .args(["--release", "-o"])
        .arg(&executable)
        .output_timeout_in_session("build a plugin binding contention client");
    assert!(
        built.status.success(),
        "{}",
        String::from_utf8_lossy(&built.stderr)
    );
    executable
}

#[cfg(all(target_arch = "x86_64", any(windows, target_os = "linux")))]
#[test]
fn concurrent_plugin_client_cross_links_for_darwin() {
    let _resources = nia_test_support::acquire_test_resources(TestWorkload::Build);
    let root = nia_test_support::test_dir("plugin-darwin-threads");
    for target in ["x86_64-apple-macos", "aarch64-apple-macos"] {
        let dir = root.join(target);
        fs::create_dir(&dir).unwrap();
        assert!(build_concurrent_plugin_client(&dir, Some(target)).is_file());
    }
}

#[test]
fn plugin_binding_rejects_reentrant_and_concurrent_installers() {
    let _resources = nia_test_support::acquire_test_resources(TestWorkload::Build);
    let root = nia_test_support::test_dir("plugin-concurrent");
    let executable = build_concurrent_plugin_client(&root, None);
    let run = Command::new(executable)
        .arg(shared_image(&root.join("concurrent")))
        .output_timeout_for_runtime("contend with an active plugin installer");
    assert_eq!(run.status.code(), Some(42), "{run:?}");
}

#[test]
fn plugin_binds_only_a_complete_compatible_image_at_runtime() {
    let _resources = nia_test_support::acquire_test_resources(TestWorkload::Build);
    let root = nia_test_support::test_dir("plugin-runtime");
    publish(&root, "original", "i32", 2);
    let index = root.join("client.nialib");
    fs::rename(root.join("original/interface.nialib"), &index).unwrap();
    let app = root.join("app.nia");
    fs::write(
        &app,
        r#"
using frames;
using std::plugin::LoadError;
using std::process;
using std::slice;
using std::plugin::ExportDifference;
@[if os == "windows"]
const invalid = b"C:/\x00x";
@[if os != "windows"]
const invalid = b"/ab\x00x";
pub fun main(init: process::Init) process::ExitCode!() {
    if frames::isCompatible() { return process::ExitCode(1)!; }
    match frames::load(b"relative") {
        LoadError::InvalidPath! => {},
        _ => return process::ExitCode(2)!,
    }
    match frames::load(invalid) {
        LoadError::InvalidPath! => {},
        _ => return process::ExitCode(11)!,
    }
    let missing = match init.args().get(1) {
        ?value => value,
        null => return process::ExitCode(10)!,
    };
    match frames::load(missing.bytes()) {
        LoadError::OpenFailed! => {},
        _ => return process::ExitCode(3)!,
    }
    let other = match init.args().get(2) {
        ?value => value,
        null => return process::ExitCode(10)!,
    };
    match frames::load(other.bytes()) {
        LoadError::MissingQuery! => {},
        _ => return process::ExitCode(4)!,
    }
    let broken = match init.args().get(3) {
        ?value => value,
        null => return process::ExitCode(10)!,
    };
    let changed = match frames::load(broken.bytes()) {
        LoadError::ExportMismatch(detail)! => detail,
        _ => return process::ExitCode(5)!,
    };
    if not changed.name().equals(b"swap") { return process::ExitCode(14)!; }
    match changed.difference {
        ExportDifference::Contract => {},
        _ => return process::ExitCode(15)!,
    }
    let removed = match init.args().get(5) {
        ?value => value,
        null => return process::ExitCode(16)!,
    };
    match frames::load(removed.bytes()) {
        LoadError::ExportMismatch(detail)! => {
            if not detail.name().equals(b"swap") { return process::ExitCode(17)!; }
            match detail.difference {
                ExportDifference::Missing => {},
                _ => return process::ExitCode(18)!,
            }
        },
        _ => return process::ExitCode(19)!,
    }
    if frames::isCompatible() { return process::ExitCode(6)!; }
    let valid = match init.args().get(4) {
        ?value => value,
        null => return process::ExitCode(10)!,
    };
    match frames::load(valid.bytes()) {
        ! _ => {},
        _ => return process::ExitCode(7)!,
    }
    if not frames::isCompatible() { return process::ExitCode(8)!; }
    let expected = match init.args().get(6) {
        ?value => value,
        null => return process::ExitCode(20)!,
    };
    if not changed.library.bytes().equals(expected.bytes()) or not changed.name().equals(b"swap") {
        return process::ExitCode(21)!;
    }
    match frames::load(broken.bytes()) {
        LoadError::AlreadyLoaded! => {},
        _ => return process::ExitCode(9)!,
    }
    process::ExitCode(frames::swap((1, frames::answer())).0)!
}
"#,
    )
    .unwrap();
    let map = format!("frames={}", index.display());
    let alias = format!("alias={}", index.display());
    let duplicate = support::nia_command()
        .arg("check")
        .arg(&app)
        .args(["--plugin", &map, "-M", &alias])
        .output_timeout_in_session("reject two bindings to the same library");
    let log = String::from_utf8_lossy(&duplicate.stderr);
    assert!(
        !duplicate.status.success() && log.contains("duplicate native library"),
        "{log}"
    );
    let exe = root.join(format!("client{}", std::env::consts::EXE_SUFFIX));
    let build = support::nia_command()
        .args(["emit", "--exe"])
        .arg(&app)
        .args(["--plugin", &map, "-o"])
        .arg(&exe)
        .output_timeout_in_session("build plugin client with only a relocated index");
    assert!(
        build.status.success(),
        "{}",
        String::from_utf8_lossy(&build.stderr)
    );
    publish_series(&root, "other", "i32", 2, "shared", "other");
    publish(&root, "broken", "u32", 2);
    publish(&root, "fixed", "i32", 4);
    let replacement = root.join("replacement");
    fs::create_dir(&replacement).unwrap();
    let stripped = super::shared::publish_for(
        &replacement,
        "frames",
        "pub fun answer() i32 { 39 }",
        None,
        "shared",
        None,
    );
    let identity = super::PublishedIndex::read(&index).identity();
    for (dir, expected) in [("original", 41), ("fixed", 43)] {
        let out = Command::new(&exe)
            .arg(root.join("absent"))
            .arg(shared_image(&root.join("other")))
            .arg(shared_image(&root.join("broken")))
            .arg(shared_image(&root.join(dir)))
            .arg(shared_image(&stripped))
            .arg(&identity)
            .output_timeout_for_runtime("load selected plugin");
        assert_eq!(out.status.code(), Some(expected), "{out:?}");
    }
}

#[test]
fn plugin_runtime_rejects_added_escape_effects_before_publishing_slots() {
    let _resources = nia_test_support::acquire_test_resources(TestWorkload::Build);
    let root = nia_test_support::test_dir("plugin-runtime-escape-effects");
    publish_escape_effect_library(&root, "old", false);
    publish_escape_effect_library(&root, "retaining", true);

    let source = root.join("client.nia");
    fs::write(
        &source,
        r#"using frames;
using std::plugin::LoadError;
using std::process;
using std::slice;
extern fun ignore(value: i32, context: &mut opaque) i32 {
    _ = context;
    value
}
pub fun main(init: process::Init) process::ExitCode!() {
    let added = match init.args().get(1) {
        ?value => value,
        null => return process::ExitCode(10)!,
    };
    match frames::load(added.bytes()) {
        LoadError::ExportMismatch(detail)! => {
            if not detail.name().equals(b"forward") { return process::ExitCode(7)!; }
            match detail.difference {
                std::plugin::ExportDifference::Effects => {},
                _ => return process::ExitCode(8)!,
            }
        },
        ! _ => return process::ExitCode(1)!,
        _ => return process::ExitCode(2)!,
    }
    if frames::isCompatible() { return process::ExitCode(3)!; }

    let old = match init.args().get(2) {
        ?value => value,
        null => return process::ExitCode(10)!,
    };
    match frames::load(old.bytes()) {
        ! _ => {},
        _ => return process::ExitCode(4)!,
    }
    if not frames::isCompatible() { return process::ExitCode(5)!; }

    let mut context: i32 = 0;
    let result = frames::forward(ignore, &mut context as &mut opaque);
    process::ExitCode(if result == 39 { 0 } else { 6 })!
}
"#,
    )
    .unwrap();
    let executable = root.join(format!("client{}", std::env::consts::EXE_SUFFIX));
    build_plugin_client(&source, &root.join("old/interface.nialib"), &executable);

    let output = Command::new(&executable)
        .arg(shared_image(&root.join("retaining")))
        .arg(shared_image(&root.join("old")))
        .output_timeout_for_runtime("reject a runtime plugin adding pointer retention");
    assert_eq!(output.status.code(), Some(0), "{output:?}");
}

#[test]
fn plugin_runtime_accepts_narrowed_escape_effects() {
    let _resources = nia_test_support::acquire_test_resources(TestWorkload::Build);
    let root = nia_test_support::test_dir("plugin-runtime-narrowed-escape-effects");
    publish_escape_effect_library(&root, "old-retaining", true);
    publish_escape_effect_library(&root, "refined", false);

    let source = root.join("client.nia");
    fs::write(
        &source,
        r#"using frames;
using std::plugin::LoadError;
using std::process;
extern fun ignore(value: i32, context: &mut opaque) i32 {
    _ = context;
    value
}
pub fun main(init: process::Init) process::ExitCode!() {
    let replacement = match init.args().get(1) {
        ?value => value,
        null => return process::ExitCode(10)!,
    };
    match frames::load(replacement.bytes()) {
        ! _ => {},
        LoadError::Incompatible! => return process::ExitCode(1)!,
        _ => return process::ExitCode(2)!,
    }
    if not frames::isCompatible() { return process::ExitCode(3)!; }

    let mut context: i32 = 0;
    let result = frames::forward(ignore, &mut context as &mut opaque);
    process::ExitCode(if result == 39 { 0 } else { 4 })!
}
"#,
    )
    .unwrap();
    let executable = root.join(format!("client{}", std::env::consts::EXE_SUFFIX));
    build_plugin_client(
        &source,
        &root.join("old-retaining/interface.nialib"),
        &executable,
    );

    let output = Command::new(&executable)
        .arg(shared_image(&root.join("refined")))
        .output_timeout_for_runtime("accept a runtime plugin removing pointer retention");
    assert_eq!(output.status.code(), Some(0), "{output:?}");
}

#[test]
fn plugin_requires_a_unique_shared_library() {
    let _resources = nia_test_support::acquire_test_resources(TestWorkload::Build);
    let root = nia_test_support::test_dir("plugin-invalid");
    publish_with_linkage(&root, "static", "i32", 1, "static");
    let app = root.join("app.nia");
    fs::write(&app, "fun main() i32 { 0 }").unwrap();
    let index = root.join("static/interface.nialib");
    let map = format!("frames={}", index.display());
    for (args, reason) in [
        (vec!["--plugin", &map], "requires a shared library"),
        (
            vec!["-M", &map, "--plugin", &map],
            "duplicate plugin module",
        ),
        (
            vec!["--plugin", "frames=app.nia"],
            "requires a .nialib index",
        ),
    ] {
        let out = support::nia_command()
            .arg("check")
            .arg(&app)
            .args(args)
            .output_timeout_in_session("reject invalid plugin mapping");
        let log = String::from_utf8_lossy(&out.stderr);
        assert!(!out.status.success() && log.contains(reason), "{log}");
    }
}

#[test]
fn load_is_reserved_only_for_runtime_bindings() {
    let _resources = nia_test_support::acquire_test_resources(TestWorkload::Build);
    let root = nia_test_support::test_dir("plugin-reserved");
    let provider = root.join("provider.nia");
    let spec = root.join("exports.toml");
    fs::write(&provider, "pub fun load() i32 { 7 }").unwrap();
    fs::write(
        &spec,
        "publisher='example'\nname='frames'\nseries='stable'\nlinkage='shared'\nexports=['load']\n",
    )
    .unwrap();
    let dist = root.join("dist");
    let out = support::nia_command()
        .args(["emit", "--obj"])
        .arg(&provider)
        .arg("--publish-library")
        .arg(&spec)
        .arg("--out-dir")
        .arg(&dist)
        .output_timeout_in_session("publish a function named load");
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let app = root.join("app.nia");
    fs::write(&app, "using frames; pub fun read() i32 { frames::load() }").unwrap();
    let map = format!("frames={}", dist.join("interface.nialib").display());
    for option in ["-M", "--plugin"] {
        let result = support::nia_command()
            .arg("check")
            .arg(&app)
            .args([option, &map])
            .output_timeout_in_session("check binding-specific name reservation");
        let log = String::from_utf8_lossy(&result.stderr);
        assert_eq!(result.status.success(), option == "-M", "{log}");
        if option == "--plugin" {
            assert!(log.contains("reserves the name `load`"), "{log}");
        }
    }
}

#[cfg(any(all(windows, target_arch = "x86_64"), unix))]
#[test]
fn plugin_rejects_foreign_slots_and_malformed_rejections_before_publication() {
    let _resources = nia_test_support::acquire_test_resources(TestWorkload::Build);
    let root = nia_test_support::test_dir("plugin-slot-owner");
    publish(&root, "provider", "i32", 2);
    let package = root.join("provider");
    let index = package.join("interface.nialib");
    let symbol = super::PublishedIndex::read(&index).symbol();
    // The query itself is local. Only the last slot points back into the
    // client. Never invoke the probe, even if a broken binder accepts it.
    let foreign = build_query_probe_image(
        &root,
        &symbol,
        "",
        &query_reply("(uintptr_t)&answer, (uintptr_t)request"),
    );
    let source = root.join("client.nia");
    fs::write(
        &source,
        r#"using frames;
using std::plugin::LoadError;
using std::process;

pub fun main(init: process::Init) process::ExitCode!() {
    let invalid = match init.args().get(1) {
        ?value => value,
        null => return process::ExitCode(10)!,
    };
    let valid = match init.args().get(2) {
        ?value => value,
        null => return process::ExitCode(10)!,
    };
    match frames::load(invalid.bytes()) {
        LoadError::Incompatible! => {},
        !_ => return process::ExitCode(11)!,
        _ => return process::ExitCode(12)!,
    }
    if frames::isCompatible() { return process::ExitCode(13)!; }
    match frames::load(valid.bytes()) {
        !_ => {},
        _ => return process::ExitCode(14)!,
    }
    process::ExitCode(frames::swap((1, frames::answer())).0)!
}"#,
    )
    .unwrap();
    let exe = root.join(format!("client{}", std::env::consts::EXE_SUFFIX));
    build_plugin_client(&source, &index, &exe);
    let reject = |image: &Path| {
        let run = Command::new(&exe)
            .arg(image)
            .arg(shared_image(&package))
            .output_timeout_for_runtime(
                "reject an invalid plugin reply then bind the real provider",
            );
        assert_eq!(run.status.code(), Some(41), "{image:?}: {run:?}");
    };
    reject(&foreign);
    // A mismatched service invalidates even local non-null slots. Each
    // rejection must leave the binding available for a valid retry.
    for (name, offset) in [("startup", 8), ("trap", 7), ("allocator", 6), ("probe", 5)] {
        let service = root.join(name);
        fs::create_dir(&service).unwrap();
        let wrong_service = query_reply("(uintptr_t)&answer, (uintptr_t)&answer").replace(
            "*written = response_size;",
            &format!("response[56 + read_little(request + 48, 8) - {offset}] ^= 1; *written = response_size;"),
        );
        reject(&build_query_probe_image(
            &service,
            &symbol,
            "",
            &wrong_service,
        ));
    }
    for (case, body) in [
        ("unwritten", "return 261;"),
        ("dirty", "*written = 1; return 261;"),
        ("zero", "*written = 0; return 5;"),
        ("past", "*written = 0; return (3u << 8) | 6;"),
        ("unknown", "*written = 0; return (1u << 8) | 255;"),
    ] {
        let dir = root.join(case);
        fs::create_dir(&dir).unwrap();
        reject(&build_query_probe_image(&dir, &symbol, "", body));
    }

    let identity = super::PublishedIndex::read(&index).identity();
    for (case, corrupt) in [
        ("reason", "response[0] = 8;"),
        ("ordinal", "response[1] = 1;"),
        ("visits", "write_little(response + 4, 4, 65536);"),
        ("short", "--*written;"),
        ("long", "++*written;"),
        ("outside", "*written = SIZE_MAX;"),
        ("identity", "response[8] = 255;"),
        ("name", "response[9] = 0;"),
        ("separator", "response[10] = '.';"),
        ("epoch", "response[*written - 2] = 'x';"),
        ("embedded-nul", "response[*written - 1] = 0;"),
        ("failed", "return 261;"),
    ] {
        let dir = root.join(case);
        fs::create_dir(&dir).unwrap();
        let body = format!(
            r#"
    *written = 0;
    if (read_little(request + 12, 4) != 4 || capacity != 280) return 3;
    const unsigned char text[] = "{identity}x";
    write_little(response, 4, 6);
    write_little(response + 4, 4, 65535);
    response[8] = sizeof(text) - 2;
    response[9] = 1;
    for (size_t i = 0; i < sizeof(text) - 1; i++) response[10+i] = text[i];
    *written = 10 + sizeof(text) - 1;
    {corrupt}
    return 0;"#
        );
        reject(&build_query_probe_image(&dir, &symbol, "", &body));
    }
}
