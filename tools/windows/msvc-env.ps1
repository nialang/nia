# SPDX-License-Identifier: GPL-3.0-or-later
#
# Locates the newest Visual Studio MSVC tools and Windows SDK for one
# architecture and puts them on this process's PATH, LIB, and INCLUDE, so the
# build scripts run from a plain PowerShell instead of a Developer PowerShell.
# Dot-source this file, then call Initialize-MsvcEnvironment:
#
#   . (Join-Path $PSScriptRoot '..\windows\msvc-env.ps1')
#   $msvc = Initialize-MsvcEnvironment -Architecture x64
#
# The tools are the `Host<arch>\<arch>` compiler, the matching MSVC and SDK
# libraries (never another architecture's), and the SDK's rc.exe and mt.exe.

# The MSVC architecture name for a Windows MSVC Rust target triple.
function Get-MsvcArchitecture([string] $Triple) {
    switch ($Triple) {
        'x86_64-pc-windows-msvc' { 'x64' }
        'aarch64-pc-windows-msvc' { 'arm64' }
        default { throw "unsupported Windows target: $Triple" }
    }
}

# Returns the selected installation: VsRoot, VcTools and Sdk (directories),
# CompilerBin, and SdkBin.
function Initialize-MsvcEnvironment {
    param(
        [Parameter(Mandatory)]
        [ValidateSet('x64', 'arm64')]
        [string] $Architecture
    )

    $vcComponent = if ($Architecture -eq 'arm64') {
        'Microsoft.VisualStudio.Component.VC.Tools.ARM64'
    } else {
        'Microsoft.VisualStudio.Component.VC.Tools.x86.x64'
    }
    $programFilesX86 = [Environment]::GetEnvironmentVariable('ProgramFiles(x86)')
    $vswhere = Join-Path $programFilesX86 'Microsoft Visual Studio\Installer\vswhere.exe'
    if (-not (Test-Path $vswhere)) { throw 'Visual Studio Installer vswhere.exe was not found.' }
    $vsRoot = (& $vswhere -latest -products * -requires $vcComponent -property installationPath | Out-String).Trim()
    if (-not $vsRoot) { throw "Visual Studio with the native $Architecture MSVC tools was not found." }

    $vcTools = Get-ChildItem (Join-Path $vsRoot 'VC\Tools\MSVC') -Directory |
        Sort-Object Name -Descending |
        Select-Object -First 1
    $sdk = Get-ChildItem (Join-Path $programFilesX86 'Windows Kits\10\Lib') -Directory |
        Where-Object { $_.Name -match '^\d+\.' } |
        Sort-Object Name -Descending |
        Select-Object -First 1
    if (-not $vcTools -or -not $sdk) { throw 'The MSVC or Windows SDK library directories were not found.' }
    $sdkInclude = Join-Path (Join-Path $programFilesX86 'Windows Kits\10\Include') $sdk.Name

    $compilerBin = Join-Path $vcTools.FullName "bin\Host$Architecture\$Architecture"
    if (-not (Test-Path (Join-Path $compilerBin 'cl.exe'))) { throw "Native MSVC compiler was not found: $compilerBin" }
    # ARM64 SDK tools are preferred; older SDKs can use x64 rc/mt under emulation.
    $sdkBin = foreach ($toolArchitecture in @($Architecture, 'x64') | Select-Object -Unique) {
        $candidate = Join-Path (Join-Path (Join-Path $programFilesX86 'Windows Kits\10\bin') $sdk.Name) $toolArchitecture
        if ((Test-Path (Join-Path $candidate 'rc.exe')) -and (Test-Path (Join-Path $candidate 'mt.exe'))) {
            $candidate
            break
        }
    }
    if (-not $sdkBin) { throw 'The selected Windows SDK must contain rc.exe and mt.exe.' }

    $libraries = @(
        (Join-Path $vcTools.FullName "lib\$Architecture"),
        (Join-Path $sdk.FullName "um\$Architecture"),
        (Join-Path $sdk.FullName "ucrt\$Architecture")
    )
    foreach ($library in $libraries) {
        if (-not (Test-Path $library)) { throw "MSVC or Windows SDK library directory was not found: $library" }
    }

    $env:Path = (@($compilerBin, $sdkBin) + ($env:Path -split ';') |
        Where-Object { $_ -and (Test-Path $_) } | Select-Object -Unique) -join ';'
    $env:LIB = ($libraries + ($env:LIB -split ';') |
        Where-Object { $_ -and (Test-Path $_) } | Select-Object -Unique) -join ';'
    $env:INCLUDE = (@(
        (Join-Path $vcTools.FullName 'include'),
        (Join-Path $sdkInclude 'shared'),
        (Join-Path $sdkInclude 'um'),
        (Join-Path $sdkInclude 'ucrt')
    ) + ($env:INCLUDE -split ';') |
        Where-Object { $_ -and (Test-Path $_) } | Select-Object -Unique) -join ';'

    [pscustomobject]@{
        VsRoot = $vsRoot
        VcTools = $vcTools
        Sdk = $sdk
        CompilerBin = $compilerBin
        SdkBin = $sdkBin
    }
}
