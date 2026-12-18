param(
	[string] $OutputRoot = $(if ($env:NIA_RELEASE_OUTPUT) { $env:NIA_RELEASE_OUTPUT } else { Join-Path $PSScriptRoot '..\..\target\release-package' }),
	[string] $Platform = $(if ($env:NIA_RELEASE_PLATFORM) { $env:NIA_RELEASE_PLATFORM } else { '' }),
	[string] $RepositoryRoot = $(if ($env:NIA_REPO_ROOT) { $env:NIA_REPO_ROOT } else { Join-Path $PSScriptRoot '..\..' })
)

$ErrorActionPreference = 'Stop'
. (Join-Path $PSScriptRoot '..\windows\architecture.ps1')
if (-not $Platform) {
	$hostArchitecture = (Get-WindowsArchitecture).Host
	$Platform = switch ($hostArchitecture) {
		'x64' { 'windows-x86_64' }
		'arm64' { 'windows-aarch64' }
		default { throw "Unsupported Windows host architecture: $hostArchitecture" }
	}
}
$target, $machine = switch ($Platform) {
	'windows-x86_64' { 'x86_64-pc-windows-msvc'; 0x8664 }
	'windows-aarch64' { 'aarch64-pc-windows-msvc'; 0xAA64 }
	default { throw "unsupported release platform: $Platform" }
}

function Assert-PeArchitecture([string] $Path, [int] $ExpectedMachine) {
	$stream = [IO.File]::OpenRead($Path)
	$reader = [IO.BinaryReader]::new($stream)
	try {
		if ($stream.Length -lt 64 -or $reader.ReadUInt16() -ne 0x5A4D) { throw "Invalid DOS header: $Path" }
		$stream.Position = 0x3C
		$peOffset = $reader.ReadInt32()
		if ($peOffset -lt 64 -or $peOffset -gt $stream.Length - 26) { throw "Invalid PE offset: $Path" }
		$stream.Position = $peOffset
		if ($reader.ReadUInt32() -ne 0x00004550) { throw "Invalid PE signature: $Path" }
		$actualMachine = $reader.ReadUInt16()
		if ($actualMachine -ne $ExpectedMachine) {
			throw ('PE architecture mismatch for {0}: expected 0x{1:X4}, found 0x{2:X4}' -f $Path, $ExpectedMachine, $actualMachine)
		}
		$stream.Position = $peOffset + 24
		if ($reader.ReadUInt16() -ne 0x20B) { throw "Expected a PE32+ executable: $Path" }
	} finally {
		$reader.Dispose()
		$stream.Dispose()
	}
}

$repoRoot = (Resolve-Path -LiteralPath $RepositoryRoot).Path
$OutputRoot = [IO.Path]::GetFullPath($OutputRoot)
$outputVolume = [IO.Path]::GetPathRoot($OutputRoot)
if ($OutputRoot.TrimEnd('\', '/') -eq $outputVolume.TrimEnd('\', '/')) { throw 'Release output must not be a filesystem root.' }

# Reject junctions/symlinks in the output path before any removal or write.
function Assert-OutputPath([string] $Path, [switch] $Child) {
	$absolute = [IO.Path]::GetFullPath($Path)
	$boundary = $OutputRoot.TrimEnd('\', '/') + [IO.Path]::DirectorySeparatorChar
	if ($Child -and -not $absolute.StartsWith($boundary, [StringComparison]::OrdinalIgnoreCase)) {
		throw "Release output escapes its absolute boundary: $absolute (root: $OutputRoot)"
	}
	$current = $absolute
	while ($current) {
		if (Test-Path -LiteralPath $current) {
			$item = Get-Item -LiteralPath $current -Force
			if ($item.Attributes -band [IO.FileAttributes]::ReparsePoint) { throw "Release output must not traverse a reparse point: $current" }
		}
		$current = Split-Path -Parent $current
	}
}
Assert-OutputPath $OutputRoot
Push-Location $repoRoot
try {
	$pkgid = & cargo pkgid -p nia-cli
	if ($LASTEXITCODE -ne 0) { throw 'failed to determine nia-cli package ID' }
	$version = (([string]($pkgid | Select-Object -Last 1)).Trim() -split '#')[-1]
} finally { Pop-Location }
if ($version -notmatch '^\d+\.\d+\.\d+(?:-[0-9A-Za-z.-]+)?(?:\+[0-9A-Za-z.-]+)?$') { throw "invalid nia-cli version: $version" }

& (Join-Path $repoRoot 'tools\release\build.ps1') -Target $target

$llvmPrefix = if ($env:LLVM_SYS_231_PREFIX) { $env:LLVM_SYS_231_PREFIX } else { Join-Path $repoRoot 'target\llvm-static\install' }
$binary = Join-Path $repoRoot "target\$target\release\nia.exe"
$server = Join-Path $repoRoot "target\$target\release\nia-lsp.exe"
$lld = Join-Path $llvmPrefix 'bin\ld.lld.exe'
$llvmConfig = Join-Path $llvmPrefix 'bin\llvm-config.exe'
$resourceRoot = Join-Path $repoRoot 'lib'
if (-not (Test-Path -LiteralPath $llvmPrefix -PathType Container)) { throw "release input is missing: $llvmPrefix" }
foreach ($required in @($binary, $server, $lld, $llvmConfig, (Join-Path $resourceRoot 'toolchain.meta'), (Join-Path $resourceRoot 'std\nia.toml'), (Join-Path $resourceRoot 'runtime\nia.toml'))) {
	if (-not (Test-Path -LiteralPath $required -PathType Leaf)) { throw "release input is missing: $required" }
}
# Validate all shipped executable inputs before touching existing output.
foreach ($executable in @($binary, $server, $lld)) { Assert-PeArchitecture $executable $machine }
$gitRevision = (& git -C $repoRoot rev-parse HEAD).Trim()
if ($LASTEXITCODE -ne 0) { throw 'failed to determine release Git revision' }
$llvmVersion = (& $llvmConfig --version).Trim()
if ($LASTEXITCODE -ne 0) { throw 'failed to determine LLVM version' }

$stageRoot = $null
$archive = $null
$checksums = $null
$releaseCompleted = $false
try {
$stageRoot = Join-Path $OutputRoot "nia-$version-$Platform"
$archive = Join-Path $OutputRoot "nia-$version-$Platform.zip"
$checksums = Join-Path $OutputRoot "SHA256SUMS-$Platform"
foreach ($output in @($stageRoot, $archive, $checksums)) { Assert-OutputPath $output -Child }
New-Item -ItemType Directory -Force -Path $OutputRoot | Out-Null
foreach ($output in @($stageRoot, $archive, $checksums)) {
	Assert-OutputPath $output -Child
	if (Test-Path -LiteralPath $output) { Remove-Item -LiteralPath $output -Recurse -Force }
}
New-Item -ItemType Directory -Force -Path (Join-Path $stageRoot 'bin'), (Join-Path $stageRoot 'lib'), (Join-Path $stageRoot 'libexec') | Out-Null

Copy-Item -LiteralPath $binary -Destination (Join-Path $stageRoot 'bin\nia.exe')
Copy-Item -LiteralPath $server -Destination (Join-Path $stageRoot 'bin\nia-lsp.exe')
Copy-Item (Join-Path $resourceRoot '*') (Join-Path $stageRoot 'lib') -Recurse
Copy-Item -LiteralPath $lld -Destination (Join-Path $stageRoot 'libexec\ld.lld.exe')
Copy-Item (Join-Path $repoRoot 'README.md'), (Join-Path $repoRoot 'LICENSE.md') $stageRoot
Copy-Item (Join-Path $repoRoot 'LICENSES') $stageRoot -Recurse
New-Item -ItemType Directory -Path (Join-Path $stageRoot 'editors') | Out-Null
Copy-Item (Join-Path $repoRoot 'editors\README.md'), (Join-Path $repoRoot 'editors\neovim'), (Join-Path $repoRoot 'editors\vim') (Join-Path $stageRoot 'editors') -Recurse

@(
	"nia-version=$version"
	"git-revision=$gitRevision"
	"platform=$Platform"
	"rust-target=$target"
	"llvm-version=$llvmVersion"
) | Set-Content -Encoding ascii (Join-Path $stageRoot 'release-manifest.txt')

Compress-Archive -Path $stageRoot -DestinationPath $archive -CompressionLevel Optimal
$digest = (Get-FileHash -Algorithm SHA256 -LiteralPath $archive).Hash.ToLowerInvariant()
"$digest  $(Split-Path $archive -Leaf)" | Set-Content -Encoding ascii $checksums
Write-Host "release archive: $archive"
Write-Host "checksums: $checksums"
$releaseCompleted = $true
} finally {
    if (-not $releaseCompleted) {
        foreach ($output in @($stageRoot, $archive, $checksums)) {
            if ($output -and (Test-Path -LiteralPath $output)) {
                Remove-Item -LiteralPath $output -Recurse -Force -ErrorAction SilentlyContinue
            }
        }
    }
}
