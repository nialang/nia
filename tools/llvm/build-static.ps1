param(
    [string] $SourceRoot = $(if ($env:LLVM_SOURCE_ROOT) { $env:LLVM_SOURCE_ROOT } else { Join-Path $PSScriptRoot '..\..\target\llvm-source' }),
    [string] $BuildRoot = $(if ($env:LLVM_BUILD_ROOT) { $env:LLVM_BUILD_ROOT } else { Join-Path $PSScriptRoot '..\..\target\llvm-static\build' }),
    [string] $InstallRoot = $(if ($env:LLVM_SYS_231_PREFIX) { $env:LLVM_SYS_231_PREFIX } else { Join-Path $PSScriptRoot '..\..\target\llvm-static\install' })
)

$ErrorActionPreference = 'Stop'
$releaseTag = if ($env:LLVM_RELEASE_TAG) { $env:LLVM_RELEASE_TAG } else { 'llvmorg-23.1.2' }
$llvmRepository = if ($env:LLVM_REPOSITORY) { $env:LLVM_REPOSITORY } else { 'https://github.com/llvm/llvm-project.git' }
$llvmProjects = if ($env:LLVM_ENABLE_PROJECTS) { $env:LLVM_ENABLE_PROJECTS } else { 'lld' }
$hostArchitecture = [Runtime.InteropServices.RuntimeInformation]::OSArchitecture.ToString().ToLowerInvariant()
$architecture = switch ($hostArchitecture) {
	'x64' { 'x64' }
	'arm64' { 'arm64' }
	default { throw "Unsupported Windows host architecture: $hostArchitecture" }
}
if ([Runtime.InteropServices.RuntimeInformation]::ProcessArchitecture.ToString().ToLowerInvariant() -ne $hostArchitecture) {
	throw 'Run this script in native PowerShell for the Windows host architecture.'
}
$vcComponent = if ($architecture -eq 'arm64') { 'Microsoft.VisualStudio.Component.VC.Tools.ARM64' } else { 'Microsoft.VisualStudio.Component.VC.Tools.x86.x64' }
$hostTriple = if ($architecture -eq 'arm64') { 'aarch64-pc-windows-msvc' } else { 'x86_64-pc-windows-msvc' }

if (-not (Test-Path (Join-Path $SourceRoot 'llvm\CMakeLists.txt'))) {
    New-Item -ItemType Directory -Force -Path (Split-Path $SourceRoot) | Out-Null
    & git clone --depth 1 --branch $releaseTag $llvmRepository $SourceRoot
    if ($LASTEXITCODE -ne 0) { throw 'Failed to clone the pinned LLVM source tree.' }
}

$savedErrorActionPreference = $ErrorActionPreference
$ErrorActionPreference = 'Continue'
$actualTag = & git -C $SourceRoot describe --tags --exact-match 2>$null
$actualTag = if ($null -eq $actualTag) { '' } else { ([string]$actualTag).Trim() }
$ErrorActionPreference = $savedErrorActionPreference
if ($actualTag -ne $releaseTag) {
    throw "LLVM source tree is not checked out at $releaseTag (found $actualTag)."
}

$programFilesX86 = [Environment]::GetEnvironmentVariable('ProgramFiles(x86)')
$vswhere = Join-Path $programFilesX86 'Microsoft Visual Studio\Installer\vswhere.exe'
if (-not (Test-Path $vswhere)) { throw 'Visual Studio Installer vswhere.exe was not found.' }
$vsRoot = (& $vswhere -latest -products * -requires $vcComponent -property installationPath).Trim()
if (-not $vsRoot) { throw "Visual Studio with the native $architecture MSVC tools was not found." }

$vcRoot = Join-Path $vsRoot 'VC\Tools\MSVC'
$vcTools = Get-ChildItem $vcRoot -Directory | Sort-Object Name -Descending | Select-Object -First 1
$sdkRoot = Join-Path $programFilesX86 'Windows Kits\10\Lib'
$sdk = Get-ChildItem $sdkRoot -Directory |
    Where-Object { $_.Name -match '^\d+\.' } |
    Sort-Object Name -Descending |
    Select-Object -First 1
if (-not $vcTools -or -not $sdk) { throw 'The MSVC or Windows SDK library directories were not found.' }
$sdkInclude = Join-Path (Join-Path $programFilesX86 'Windows Kits\10\Include') $sdk.Name

# Prefer explicitly provisioned CMake/Ninja, then the Visual Studio workload.
$cmakeCommand = Get-Command cmake.exe -CommandType Application -ErrorAction SilentlyContinue | Select-Object -First 1
$ninjaCommand = Get-Command ninja.exe -CommandType Application -ErrorAction SilentlyContinue | Select-Object -First 1
$cmake = if ($cmakeCommand) { $cmakeCommand.Source } else { Join-Path $vsRoot 'Common7\IDE\CommonExtensions\Microsoft\CMake\CMake\bin\cmake.exe' }
$ninjaExe = if ($ninjaCommand) { $ninjaCommand.Source } else { Join-Path $vsRoot 'Common7\IDE\CommonExtensions\Microsoft\CMake\Ninja\ninja.exe' }
$ninja = Split-Path $ninjaExe
$cl = Join-Path $vcTools.FullName "bin\Host$architecture\$architecture"
if (-not (Test-Path (Join-Path $cl 'cl.exe'))) { throw "Native MSVC compiler was not found: $cl" }
# ARM64 SDK tools are preferred; older SDKs can use x64 rc/mt under emulation.
$sdkBin = foreach ($toolArchitecture in @($architecture, 'x64') | Select-Object -Unique) {
	$candidate = Join-Path (Join-Path (Join-Path $programFilesX86 'Windows Kits\10\bin') $sdk.Name) $toolArchitecture
	if ((Test-Path (Join-Path $candidate 'rc.exe')) -and (Test-Path (Join-Path $candidate 'mt.exe'))) {
		$candidate
		break
	}
}
if (-not (Test-Path $cmake) -or -not (Test-Path $ninjaExe)) {
	throw 'CMake and Ninja must be on PATH or installed with the Visual Studio C++ workload.'
}
if (-not $sdkBin) { throw 'The selected Windows SDK must contain rc.exe and mt.exe.' }
$resourceCompiler = ((Resolve-Path (Join-Path $sdkBin 'rc.exe')).Path -replace '\\', '/')
$manifestTool = ((Resolve-Path (Join-Path $sdkBin 'mt.exe')).Path -replace '\\', '/')
if (-not (Get-Command python -ErrorAction SilentlyContinue)) {
    $python = Get-ChildItem (Join-Path $env:LOCALAPPDATA 'Programs\Python') -Recurse -Filter python.exe -ErrorAction SilentlyContinue | Sort-Object FullName -Descending | Select-Object -First 1
    if ($python) { $env:Path = "$($python.Directory.FullName);$env:Path" }
}
if (-not (Get-Command python -ErrorAction SilentlyContinue)) {
    throw 'Python 3 is required by the LLVM CMake configuration.'
}

$env:Path = (($cl, $sdkBin, $ninja, (Split-Path $cmake), $env:Path -split ';') |
    Where-Object { $_ -and (Test-Path $_) } | Select-Object -Unique) -join ';'
$env:LIB = (@(
	(Join-Path $vcTools.FullName "lib\$architecture"),
	(Join-Path $sdk.FullName "um\$architecture"),
	(Join-Path $sdk.FullName "ucrt\$architecture"),
    $env:LIB -split ';'
) | Where-Object { $_ -and (Test-Path $_) } | Select-Object -Unique) -join ';'
$env:INCLUDE = (@(
    (Join-Path $vcTools.FullName 'include'),
    (Join-Path $sdkInclude 'shared'),
    (Join-Path $sdkInclude 'um'),
    (Join-Path $sdkInclude 'ucrt'),
    $env:INCLUDE -split ';'
) | Where-Object { $_ -and (Test-Path $_) } | Select-Object -Unique) -join ';'

function ConvertTo-ShortPath([string] $path) {
    $comspec = if ($env:ComSpec) { $env:ComSpec } else { Join-Path $env:SystemRoot 'System32\cmd.exe' }
    if (-not (Test-Path $comspec)) { return $path }
    (& $comspec /d /s /c "for %I in (`"$path`") do @echo %~sI").Trim()
}

$vcLibraryPath = ConvertTo-ShortPath (Join-Path $vcTools.FullName "lib\$architecture")
$sdkUmPath = ConvertTo-ShortPath (Join-Path $sdk.FullName "um\$architecture")
$sdkUcrtPath = ConvertTo-ShortPath (Join-Path $sdk.FullName "ucrt\$architecture")
foreach ($libraryPath in @(
	(Join-Path $vcTools.FullName "lib\$architecture"),
	(Join-Path $sdk.FullName "um\$architecture"),
	(Join-Path $sdk.FullName "ucrt\$architecture")
)) {
    if (-not (Test-Path $libraryPath)) { throw "MSVC or Windows SDK library directory was not found: $libraryPath" }
}
$linkerFlags = "/LIBPATH:$vcLibraryPath /LIBPATH:$sdkUmPath /LIBPATH:$sdkUcrtPath"

$jobs = if ($env:LLVM_BUILD_JOBS) { $env:LLVM_BUILD_JOBS } else { [Environment]::ProcessorCount }
$cmakeArgs = @(
    '-S', (Join-Path $SourceRoot 'llvm'),
    '-B', $BuildRoot,
    '-G', 'Ninja',
	"-DCMAKE_MAKE_PROGRAM=$($ninjaExe -replace '\\', '/')",
    '-DCMAKE_BUILD_TYPE=Release',
    "-DCMAKE_INSTALL_PREFIX=$InstallRoot",
    '-DCMAKE_C_COMPILER=cl.exe',
    '-DCMAKE_CXX_COMPILER=cl.exe',
    "-DCMAKE_RC_COMPILER=$resourceCompiler",
    "-DCMAKE_MT=$manifestTool",
    "-DCMAKE_EXE_LINKER_FLAGS=$linkerFlags",
    "-DCMAKE_SHARED_LINKER_FLAGS=$linkerFlags",
    '-DCMAKE_MSVC_RUNTIME_LIBRARY=MultiThreaded',
	"-DLLVM_ENABLE_PROJECTS=$llvmProjects",
	# Keep LLVM defaults native even when CMake itself runs under x64 emulation.
	"-DLLVM_HOST_TRIPLE=$hostTriple",
	"-DLLVM_DEFAULT_TARGET_TRIPLE=$hostTriple",
    # Every architecture in the maintained target matrix (see nia-target).
    '-DLLVM_TARGETS_TO_BUILD=X86;AArch64',
    '-DLLVM_BUILD_LLVM_DYLIB=OFF',
    '-DLLVM_LINK_LLVM_DYLIB=OFF',
    '-DLLVM_ENABLE_ZLIB=OFF',
    '-DLLVM_ENABLE_ZSTD=OFF',
    '-DLLVM_ENABLE_LIBXML2=OFF',
    '-DLLVM_ENABLE_LIBEDIT=OFF',
    '-DLLVM_ENABLE_TERMINFO=OFF',
    '-DLLVM_ENABLE_LIBPFM=OFF',
    '-DLLVM_INCLUDE_BENCHMARKS=OFF',
    '-DLLVM_INCLUDE_EXAMPLES=OFF',
    '-DLLVM_INCLUDE_TESTS=OFF',
    '-DLLVM_BUILD_TESTS=OFF',
    '-DLLVM_BUILD_BENCHMARKS=OFF',
    '-DLLVM_BUILD_EXAMPLES=OFF'
)
if ($env:LLVM_CMAKE_FRESH -eq '1') {
    $cmakeArgs = @('--fresh') + $cmakeArgs
}
& $cmake @cmakeArgs
if ($LASTEXITCODE -ne 0) { throw 'LLVM CMake configuration failed.' }
& $cmake '--build' $BuildRoot '--parallel' $jobs
if ($LASTEXITCODE -ne 0) { throw 'LLVM build failed.' }
& $cmake '--install' $BuildRoot
if ($LASTEXITCODE -ne 0) { throw 'LLVM install failed.' }

$config = Join-Path $InstallRoot 'bin\llvm-config.exe'
if (-not (Test-Path $config)) { throw "LLVM installation did not produce $config." }
Write-Host "LLVM prefix: $InstallRoot"
& $config '--version'
