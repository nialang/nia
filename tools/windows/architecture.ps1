# SPDX-License-Identifier: GPL-3.0-or-later
#
# Windows exposes the native OS architecture and the current process
# architecture through these environment variables, including on the .NET
# Framework used by Windows PowerShell 5.1.
function ConvertTo-WindowsArchitecture([string] $Name) {
    if (-not $Name) { return $null }
    switch ($Name.ToUpperInvariant()) {
        'AMD64' { 'x64' }
        'X64' { 'x64' }
        'ARM64' { 'arm64' }
        'AARCH64' { 'arm64' }
        'X86' { 'x86' }
        default { $null }
    }
}

function Get-WindowsArchitecture {
    $processArchitecture = ConvertTo-WindowsArchitecture $env:PROCESSOR_ARCHITECTURE
    $nativeArchitectureName = if ($env:PROCESSOR_ARCHITEW6432) {
        $env:PROCESSOR_ARCHITEW6432
    } else {
        $env:PROCESSOR_ARCHITECTURE
    }
    $nativeArchitecture = ConvertTo-WindowsArchitecture $nativeArchitectureName

    if (-not $processArchitecture -or -not $nativeArchitecture) {
        throw 'Could not determine the Windows host and process architectures from the Windows environment.'
    }

    [pscustomobject]@{
        Host = $nativeArchitecture
        Process = $processArchitecture
    }
}
