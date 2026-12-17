# Development Setup

The compiler is a Rust workspace that links LLVM 23.1 through `llvm-sys`.
This page covers building it from a checkout on Linux, Windows, and WSL. Gate
commands and test rules are in [Testing](testing.md).

## Requirements

| Tool | Requirement |
| --- | --- |
| Rust | Newest stable toolchain with `clippy` and `rustfmt`. The project does not pin a release or promise an MSRV; update stable before interpreting gate results. |
| LLVM | 23.1 with `llvm-config` on `PATH`, or its prefix in `LLVM_SYS_231_PREFIX`. |
| LLD | Used to link executables for every target: `ld.lld` (ELF), `lld-link` (COFF), `ld64.lld` (Mach-O), found on `PATH` or through `NIA_LLD`. |
| clang 23 | Needed by the C ABI and C interoperability tests, which compare `extern` declarations with clang's and compile their C halves with it. |

```sh
rustup toolchain install stable --component clippy --component rustfmt
```

## Linux

Install LLVM 23.1 development files, LLD, and clang. Distribution packages often
install LLD only in the versioned LLVM `bin` directory, such as
`/usr/lib/llvm-23/bin` on Ubuntu (apt.llvm.org packages `llvm-23-dev`,
`lld-23`, `clang-23`):

```sh
export PATH=/usr/lib/llvm-23/bin:$PATH
cargo build --workspace
```

For an LLVM installation outside the standard layout, set its prefix:

```sh
LLVM_SYS_231_PREFIX=/path/to/llvm-23.1 cargo build --workspace
```

On Linux x86_64 the workspace tests also build and run executables for the
other Linux targets: i686 natively, which needs a 32-bit C toolchain
(`gcc-multilib`) for the C interoperability tests, and aarch64 under user-mode
QEMU (`qemu-user-static`).

## Windows (MSVC)

Use an LLVM prefix built with the static MSVC CRT (`/MT`, or
`CMAKE_MSVC_RUNTIME_LIBRARY=MultiThreaded`). The repository's
[`.cargo/config.toml`](../../.cargo/config.toml) enables Rust's `crt-static`
for `x86_64-pc-windows-msvc`, and the C++ LLVM bridge follows it. LLVM archive
linkage and CRT linkage are separate choices: `llvm-config --shared-mode` does
not tell you which CRT a prefix uses. [`tools/llvm/build-static.ps1`](../../tools/llvm/README.md#windows)
builds a suitable pinned prefix.

The same file links Rust binaries with `rust-lld`, which rustup installs with
every MSVC toolchain, instead of `link.exe`. Cargo links test binaries in
parallel, and `link.exe` needs about 1.7 GiB for each one that links LLVM;
`rust-lld` needs about 650 MiB. The Windows SDK and CRT libraries still come
from the Visual Studio environment through `LIB`.

Set the LLVM prefix and its `bin` directory once at user scope so new
PowerShell, Cargo, and IDE processes inherit them:

```powershell
$llvm = 'D:\Tools\llvm'
[Environment]::SetEnvironmentVariable('LLVM_SYS_231_PREFIX', $llvm, 'User')
$userPath = [Environment]::GetEnvironmentVariable('Path', 'User')
$llvmBin = Join-Path $llvm 'bin'
if (($userPath -split ';') -notcontains $llvmBin) {
  [Environment]::SetEnvironmentVariable('Path', "$userPath;$llvmBin", 'User')
}
```

Restart existing terminals and editors after changing user environment
variables. If an official LLVM Windows archive reports library paths from its
build machine, point the prefix at a corrected installation (or one built with
`build-static.ps1`) rather than relying on a temporary process wrapper.

Build from an x64 Developer PowerShell for Visual Studio, or a shell initialized
by `VsDevCmd.bat -arch=x64 -host_arch=x64`, so `cl`, `link`, `LIB`, and
`INCLUDE` come from the installed MSVC and Windows SDK:

```powershell
cargo build -p nia-cli --no-default-features --features llvm-static --target x86_64-pc-windows-msvc
```

The executable is `target/x86_64-pc-windows-msvc/debug/nia.exe`. Keep the
explicit `--target`: it applies the CRT flags to target code only. Without it,
`llvm-sys`'s build script also receives those flags, requests bundled static
Windows system libraries, and can fail because `psapi.lib` is installed but not
in rustc's archive search path. The explicit target avoids global SDK
`-Lnative` flags or 8.3 short paths.

### Windows Troubleshooting

Distinguish missing installations from shell setup:

- A missing LLVM prefix or MSVC C++/Windows SDK component needs installation or
  selection of the correct prefix. Check the actual installation, not only
  whether `cl.exe` is on `PATH`; Rust's native build tooling can discover
  installed MSVC tools itself.
- The developer shell supplies version-matched tool paths, `LIB`, and `INCLUDE`
  for external compiler, linker, and archive commands. A normal shell lacking
  these variables does not prove the tools are absent.
- Running processes keep their inherited environment. A user-level setting
  changed after a terminal or editor started does not reach its child commands.
  Inspect both scopes when they disagree.
- `RUSTFLAGS` and `CARGO_ENCODED_RUSTFLAGS` override the repository's target
  flags. Do not persist CRT flags or versioned VS/SDK paths there, and check for
  stale overrides before attributing a failure to missing tools.

## WSL

WSL builds follow the Linux instructions. Tests size their parallelism from
the Linux VM's visible CPU and memory, and the static LLVM build uses its CPU
count; on a VM with limited memory, lower `LLVM_BUILD_JOBS` for
`tools/llvm/build-static.sh` or raise the WSL memory and swap allocation.

## Running the Compiler From a Checkout

Run the compiler with the checkout's standard-library resources:

```sh
cargo run -p nia-cli -- --resource-root lib check examples/hello.nia --runtime freestanding
```

For repeated use, build the release binary and use the development launcher,
which always pairs `target/release/nia` with this checkout's `lib`:

```sh
cargo build --release -p nia-cli
tools/nia-dev check examples/hello.nia --runtime freestanding
```

`tools/nia-dev` and `tools/nia-lsp-dev` are Bash scripts; link them into a
directory on `PATH`, such as `~/.local/bin/nia` and `~/.local/bin/nia-lsp`, to
run the compiler and language server by the names editors start.

On Windows, `tools/nia-dev.ps1` sets up the same pairing without a wrapper. It
lays out an installed toolchain made of links under
`%LOCALAPPDATA%\Programs\nia-dev`, `bin\nia.exe` and `bin\nia-lsp.exe`
symbolic links to the release build for the Rust toolchain's host, such as
`target\x86_64-pc-windows-msvc\release\`, and a `lib` junction to this
checkout's `lib`, and adds its `bin`
to the user `PATH`. Every shell, editor, and build script then starts the
latest build as `nia` and `nia-lsp`, which is the name an editor integration
starts. Symbolic links need Developer Mode or an elevated
shell; pass `-CargoProfile debug` to link the debug build, or `-Prefix` to
choose another directory:

```powershell
.\tools\release\build.ps1
powershell -ExecutionPolicy Bypass -File tools\nia-dev.ps1
```

[`tools\release\build.ps1`](../../tools/release/README.md) sets up MSVC itself
and builds for the Rust toolchain's host, the build the link points to. The
links name fixed paths, so updating `nia` afterwards is only that build; rerun
`nia-dev.ps1` only to switch the profile or the prefix. Windows locks a
running `nia.exe`, so the build stops early while a `nia` process, such as
the language server, still runs.

## Release Builds

A release compiler uses the pinned static LLVM prefix, not the default
development feature:

```sh
tools/llvm/build-static.sh
tools/release/build.sh
```

On Windows, from a plain PowerShell:

```powershell
.\tools\llvm\build-static.ps1
.\tools\release\build.ps1
```

With the LLVM trees configured once as the LLVM README describes, both steps
are incremental and take no arguments. See
[`tools/llvm/README.md`](../../tools/llvm/README.md) and
[`tools/release/README.md`](../../tools/release/README.md) for overrides, the
Windows build, and platform packages.

## Environment Variables

Normal compiler behavior is configured with CLI flags or typed API options.
This table registers the Nia-specific variables that the toolchain and test
harness read; do not add a new `NIA_*` variable without adding it here and
deciding whether it should be a CLI/API option instead. Standard variables keep
their usual meaning: `PATH` and `PATHEXT` for program search, `TERM` and `CI`
for [progress output](../reference/cli.md#progress-output), the proxy
variables and `SSH_AUTH_SOCK` for
[dependency sources](../guides/packages.md#git-dependencies), and `HOME`
or `USERPROFILE` for SSH configuration. The release scripts' own variables are
described in [`tools/release/README.md`](../../tools/release/README.md).

| Variable | Scope | Effect |
| --- | --- | --- |
| `NIA_LINKER` | User | Overrides the executable linker. The program follows the artifact target's system argument contract: GNU for ELF, `lld-link` for COFF, `ld64.lld` for Mach-O. |
| `NIA_LLD` | User | Overrides the discovered LLD executable. A generic multi-flavor LLD binary receives the target's `-flavor`; dedicated drivers such as `lld-link` use their own command line. |
| `NIA_AR` | User | Overrides the static archive tool; otherwise `llvm-ar`, then `ar`, is discovered. |
| `NO_COLOR` | User | Standard terminal convention respected by CLI help and diagnostics rendering. |
| `NIA_LSP_TIMINGS` | Development | `summary` makes `nia-lsp` print a JSON timing report on stderr at shutdown; `detail` adds individual compiler query timings. See [Testing](testing.md#language-server). |
| `LLVM_SYS_231_PREFIX` | Build | `llvm-sys` override for a non-standard LLVM installation. |
| `NIA_TEST_SHARED_ARTIFACT_CACHE` | Tests | Set by `nia-test-support` for child `nia build` processes: an absolute directory that holds the runner and compiler-product caches shared by every test package in one run. Not a user option. |
| `NIA_TEST_RESOURCE_TRACE=1` | Tests | Prints permit waits for managed test commands. Linux and Windows also report peak process count and RSS. macOS marks those process metrics unavailable. Useful when tuning a new host; it does not change scheduling or limits. |
| `NIA_UPDATE_SNAPSHOTS=1` | Tests | Makes the `nia-driver` check cases rewrite a changed `main.snap` instead of failing, for review as a diff. |

Test-only fixture variables such as `NIA_TEST_ENV` may appear inside tests that
verify process-environment behavior.
