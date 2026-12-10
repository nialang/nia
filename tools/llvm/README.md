# LLVM Toolchain

`build-static.sh` (Linux and macOS) and `build-static.ps1` (Windows) build the
static LLVM prefix that a release links. The prefix holds static LLVM
libraries and LLD; the release archive bundles its `ld.lld`. The scripts
install into `LLVM_SYS_231_PREFIX`, the variable through which `llvm-sys` and
the release build find the LLVM to link, so building LLVM and building Nia
always agree on one prefix. Source, build, and install trees default to
directories under `target/`, so LLVM is not part of the repository or the
release archives.

Both scripts check out the `llvmorg-23.1.2` tag from `llvm-project` and reject
an existing source tree at another tag; override `LLVM_RELEASE_TAG` only when
updating the pinned toolchain. They disable optional compression, XML,
terminal, and performance-monitoring libraries, so a static `llvm-sys` link
does not inherit distribution-specific `-lz`, `-lzstd`, or `-lxml2`
requirements.

Release builds consume the prefix through
[`tools/release/build.sh` and `build.ps1`](../release/README.md), which use a
static-only `llvm-sys` configuration and fail when the prefix does not provide
static archives. Development builds may keep using a distribution LLVM
installation.

## Variables

| Variable | Default | Meaning |
| --- | --- | --- |
| `LLVM_RELEASE_TAG` | `llvmorg-23.1.2` | the LLVM tag to check out |
| `LLVM_REPOSITORY` | `https://github.com/llvm/llvm-project.git` | the repository cloned when the source tree is missing |
| `LLVM_SOURCE_ROOT` | `target/llvm-source` | the LLVM source checkout |
| `LLVM_BUILD_ROOT` | `target/llvm-static/build` | the CMake build tree |
| `LLVM_SYS_231_PREFIX` | `target/llvm-static/install` | the installed prefix, which the release build links |
| `LLVM_ENABLE_PROJECTS` | `lld` | the CMake semicolon list of LLVM projects to build |
| `LLVM_TARGETS_TO_BUILD` | `X86;AArch64` | the LLVM targets (`build-static.sh` only; the PowerShell script always builds both) |
| `LLVM_BUILD_JOBS` | the host CPU count | build parallelism |
| `LLVM_CMAKE_FRESH` | unset | `1` regenerates the CMake cache (`build-static.ps1` only) |

Default paths are relative to the repository root. For example:

```sh
LLVM_TARGETS_TO_BUILD=X86 LLVM_BUILD_JOBS=8 tools/llvm/build-static.sh
```

On a development machine, keep the three trees outside `target/`: `cargo
clean` deletes `target/`, and the LLVM build tree with it. Set
`LLVM_SYS_231_PREFIX`, `LLVM_SOURCE_ROOT`, `LLVM_BUILD_ROOT`, and, when the
prefix also provides Clang, `LLVM_ENABLE_PROJECTS` once in the shell profile
or user environment. Updating LLVM is then the bare command, and it rebuilds
incrementally.

A validation workflow that needs the matching Clang driver, such as the C ABI
and interoperability tests, may set `LLVM_ENABLE_PROJECTS='clang;lld'`; the
project list is part of that workflow's toolchain identity.

Under WSL, or on any host with limited memory, lower `LLVM_BUILD_JOBS`, or
raise the WSL memory and swap allocation before using a higher value.

## Windows

On Windows, use the PowerShell entry point. It locates Visual Studio and the
Windows SDK itself through
[`tools/windows/msvc-env.ps1`](../windows/msvc-env.ps1), which the Windows
release build shares, so it runs from Windows PowerShell 5.1 or PowerShell 7.
It reads the native and process architectures from Windows environment
variables, including when PowerShell runs under emulation. It configures the
static MSVC runtime
(`CMAKE_MSVC_RUNTIME_LIBRARY=MultiThreaded`), and builds with Ninja. Both x64
and ARM64 Windows hosts are supported; run native PowerShell (not x64 PowerShell
under emulation on ARM64). On ARM64, install the Visual Studio ARM64 C++ tools:
the script selects `bin/Hostarm64/arm64`, MSVC `lib/arm64`, and Windows SDK
`um/arm64` and `ucrt/arm64`. On x64 it retains `Hostx64/x64` and x64 libraries.
The selected SDK supplies matching `rc.exe`/`mt.exe`; ARM64 tools are preferred,
with x64 SDK tool emulation allowed for older SDKs (never x64 libraries).

CMake and Ninja applications on `PATH` take precedence over their Visual Studio
C++ workload copies. Prefer native ARM64 releases on ARM64; an x64 CMake/Ninja
can run under Windows emulation while the selected MSVC compiler and produced
LLVM/LLD remain native ARM64. Ninja is passed explicitly to CMake so another
installation is not selected accidentally. Python 3 and Git must also be
available.

Set the trees once at user scope, next to the `LLVM_SYS_231_PREFIX` from
[Development Setup](../../docs/dev/setup.md#windows-msvc), and restart the
shell:

```powershell
[Environment]::SetEnvironmentVariable('LLVM_SOURCE_ROOT', 'D:\Downloads\llvm-project', 'User')
[Environment]::SetEnvironmentVariable('LLVM_BUILD_ROOT', 'D:\Tools\llvm-build', 'User')
[Environment]::SetEnvironmentVariable('LLVM_ENABLE_PROJECTS', 'clang;lld', 'User')
```

Then build or update the prefix without arguments:

```powershell
.\tools\llvm\build-static.ps1
```

Including Clang in this prefix also provides the compiler required by the C
ABI and interoperability tests. The source root must be a standalone checkout
at the pinned tag. When moving an existing build tree or changing its source
path, set `LLVM_CMAKE_FRESH=1` for the first invocation to regenerate its
CMake cache.

## Release Contents

The release archive contains the compiler, the language server, the `lib`
resources, and the prefix's `ld.lld`, not the LLVM source tree or the rest of
the prefix. LLVM build inputs and the resolved source revision are inputs of
the release build.
