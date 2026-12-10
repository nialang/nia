# Release Build

`build.sh` builds the release compiler and language server on Linux and macOS
with the `llvm-static` feature. It requires the pinned LLVM 23.1.2 static
prefix produced by [`tools/llvm/build-static.sh`](../llvm/README.md): it
checks that the prefix reports version 23.1.2, links statically, and contains
`ld.lld`, and it rejects either binary if `readelf` (Linux) or `otool` (macOS)
shows a shared LLVM or LLD dependency. Standard-library sources remain part of
the toolchain resources and are compiled through the normal source pipeline.

Run it from any directory:

```sh
tools/release/build.sh
```

Set `LLVM_SYS_231_PREFIX` when the static prefix is not at its default
location, `target/llvm-static/install`. The release compiler still has normal
host dependencies such as libc and the C++ runtime. Target programs may
additionally require a target sysroot, CRT, and linker runtime; those are
separate from the compiler's LLVM linkage.

## Platform Packages

`package.sh` assembles relocatable `.tar.gz` archives for `linux-x86_64`,
`linux-aarch64`, `darwin-x86_64`, and `darwin-aarch64`. It must run on a host
of the named platform, and it runs `build.sh` first:

```sh
NIA_RELEASE_PLATFORM=darwin-aarch64 tools/release/package.sh
```

`package.ps1` assembles `windows-x86_64` and `windows-aarch64` ZIP archives
on a Windows MSVC host. It does not build: first build the compiler and language
server against a static LLVM prefix of the same architecture, from a native
Developer PowerShell (see [Development Setup](../../docs/dev/setup.md#windows-msvc)).
It takes `ld.lld.exe` from `LLVM_SYS_231_PREFIX`, or from
`target/llvm-static/install` when that is unset. Before writing or removing any
output, it checks the PE machine type of `nia.exe`, `nia-lsp.exe`, and
`ld.lld.exe`: x64 (`0x8664`) for `windows-x86_64`, ARM64 (`0xAA64`) for
`windows-aarch64`. Mixed-architecture inputs fail rather than producing a
mislabeled archive. Output paths are normalized to an absolute directory;
filesystem roots, escaping child paths, and symlink/junction ancestors are rejected.

```powershell
cargo build --locked --release -p nia-cli -p nia-lsp --no-default-features --features nia-cli/llvm-static,nia-lsp/llvm-static --target x86_64-pc-windows-msvc
tools\release\package.ps1 -Platform windows-x86_64
```

For native Windows ARM64 (including the `windows-11-arm` GitHub runner), build
LLVM with native ARM64 MSVC first, then use an ARM64 Developer PowerShell:

```powershell
rustup target add aarch64-pc-windows-msvc
cargo build --locked --release -p nia-cli -p nia-lsp --no-default-features --features nia-cli/llvm-static,nia-lsp/llvm-static --target aarch64-pc-windows-msvc
tools\release\package.ps1 -Platform windows-aarch64
```

The explicit Rust target chooses `target/<triple>/release` inputs and the
repository's static CRT / `rust-lld` configuration. Do not reuse the x64 LLVM
install or CMake build directory for ARM64; use separate prefixes/build trees.

Both scripts read these variables:

| Variable | Default | Meaning |
| --- | --- | --- |
| `NIA_RELEASE_PLATFORM` | `linux-x86_64`; `package.ps1` detects Windows x64/ARM64 | the platform name in the archive name; PowerShell also accepts `-Platform` |
| `NIA_RELEASE_OUTPUT` | `target/release-package` | the output directory |
| `NIA_REPO_ROOT` | the repository containing the script | the checkout to package |

Each archive is meant to be unpacked as a complete, portable prefix, and is
written next to a `SHA256SUMS-<platform>` file:

```text
nia-<version>-<platform>/
├── README.md
├── LICENSE.md
├── LICENSES/              full texts of the licenses LICENSE.md names
├── release-manifest.txt   version, Git revision, platform, LLVM version
├── bin/nia                (bin/nia.exe on Windows)
├── bin/nia-lsp            (bin/nia-lsp.exe on Windows)
├── lib/                   toolchain.meta, std/, runtime/, imports/, LICENSE (MIT)
├── editors/               Neovim and Vim integration with setup instructions
└── libexec/ld.lld         (libexec/ld.lld.exe on Windows)
```

Keep that layout intact so compiler relocation remains supported. The bundled
LLD links every target: the compiler selects the ELF, COFF, or Mach-O flavor
for the artifact target.

`.github/workflows/release.yml` runs these scripts for every platform from a
release tag, smoke-tests each archive and its language server, builds the VS
Code extension (`nia-<version>.vsix`), and publishes them together. Windows
uses `windows-2022` / `x86_64-pc-windows-msvc` and `windows-11-arm` /
`aarch64-pc-windows-msvc`, with architecture-separated LLVM caches. The shared
Windows editor action currently downloads x64 desktops: editor smoke checks and
the single universal VSIX upload therefore remain on the x64 leg. ARM64 still
checks archive layout, compiler startup, and the relocated language-server
protocol; it does not claim native ARM64 editor coverage. The tag rules are in
[Contributing](../../docs/dev/contributing.md#releases).

## VS Code Marketplaces

The release workflow publishes the verified VSIX to Visual Studio Marketplace
and Open VSX when the repository variable `NIA_PUBLISH_MARKETPLACES` is set to
`true`. Configure the publisher namespaces and add repository secrets
`VSCE_PAT` and `OVSX_PAT` before enabling the variable. The extension manifest
uses the `nialang` publisher, so both stores must have that publisher namespace
owned and ready to publish. The workflow publishes the VSIX already exercised
by the Windows editor smoke test, after the GitHub release assets are available.

With the variable unset, releases publish only to GitHub and retain the VSIX as
a release asset. This lets repository maintainers validate both marketplace
publisher accounts and tokens before enabling store publication.
