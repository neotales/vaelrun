#!/usr/bin/env pwsh
#Requires -Version 5.1
# Install vrun from a Vaelrun GitHub Release.
#
# Works in Windows PowerShell and in PowerShell 7 on Linux and macOS. Pick the
# version with VAELRUN_VERSION, or the install directory with
# VAELRUN_INSTALL_DIR. The archive is downloaded over HTTPS and its SHA-256 is
# checked before anything is extracted. On Windows the archive and the
# installed vrun.exe are unblocked only after that check passes.

[CmdletBinding()]
param(
    [switch]$Help,
    [switch]$Check,
    [switch]$SelfTest
)

$ErrorActionPreference = 'Stop'
$ProgressPreference = 'SilentlyContinue'

$script:TargetTriple = $null
$script:UnblockHook = $null
$script:SelfTestLog = $null

function Show-Help {
    @'
Install vrun from a Vaelrun GitHub Release.

Usage:
  install.ps1 [-Help] [-Check] [-SelfTest]

Environment:
  VAELRUN_VERSION      Release to install, with or without the leading "v".
                       Defaults to the newest release published at
                       https://vaelrun.dev/latest.txt.
  VAELRUN_INSTALL_DIR  Directory that receives the binary.
                       VAELRUN_INSTALL_DIR overrides XDG_BIN_HOME, which
                       defaults to $HOME/.local/bin on Linux/macOS and
                       %LOCALAPPDATA%\Programs\bin
                       ($HOME/AppData/Local/Programs/bin) on Windows.
  XDG_BIN_HOME         Directory for user-installed binaries. Honored on
                       Windows, Linux, and macOS when VAELRUN_INSTALL_DIR
                       is unset.
  ARCH                 CPU name to install for. Takes precedence over
                       VAELRUN_ARCH and the machine detection, and is
                       normalized (x86_64 to amd64, aarch64 to arm64, ...).
  VAELRUN_ARCH         CPU name used when ARCH is unset.

-Help       Show this help.
-Check      Print the archive this machine would install and exit.
-SelfTest   Run the local checksum and archive-entry checks. No network.
'@ | Write-Output
}

function Test-Windows {
    if ($null -ne $IsWindows) {
        return [bool]$IsWindows
    }
    return ($env:OS -eq 'Windows_NT')
}

# Resolve the install directory. Precedence: VAELRUN_INSTALL_DIR, then
# XDG_BIN_HOME (honored on Windows, Linux, and macOS), then the platform
# default: %LOCALAPPDATA%\Programs\bin on Windows (or a USERPROFILE-based
# path), else $HOME/.local/bin under PowerShell 7 on Linux/macOS.
function Get-InstallDir {
    if ($env:VAELRUN_INSTALL_DIR) {
        return $env:VAELRUN_INSTALL_DIR
    }
    if ($env:XDG_BIN_HOME) {
        return $env:XDG_BIN_HOME
    }
    if (Test-Windows) {
        if ($env:LOCALAPPDATA) {
            return (Join-Path $env:LOCALAPPDATA 'Programs\bin')
        }
        return (Join-Path $env:USERPROFILE 'AppData\Local\Programs\bin')
    }
    return (Join-Path $HOME '.local/bin')
}

function Get-Platform {
    if (Test-Windows) {
        return 'pc-windows-msvc'
    }
    if ($IsMacOS) {
        return 'apple-darwin'
    }
    if ($IsLinux) {
        return 'unknown-linux-gnu'
    }
    throw "unsupported operating system: $([System.Runtime.InteropServices.RuntimeInformation]::OSDescription)"
}

# Lowercase and map a CPU name to the four canonical names. The same table
# lives in vrun and install.sh.
function Get-NormalizedArch([string]$Value) {
    switch ($Value.ToLowerInvariant()) {
        'amd64' { return 'amd64' }
        'x86_64' { return 'amd64' }
        'x64' { return 'amd64' }
        'amd32' { return 'amd32' }
        'x86' { return 'amd32' }
        'i386' { return 'amd32' }
        'i486' { return 'amd32' }
        'i586' { return 'amd32' }
        'i686' { return 'amd32' }
        'ia32' { return 'amd32' }
        'arm64' { return 'arm64' }
        'aarch64' { return 'arm64' }
        'arm64ec' { return 'arm64' }
        'arm32' { return 'arm32' }
        'arm' { return 'arm32' }
        'armv6' { return 'arm32' }
        'armv6l' { return 'arm32' }
        'armv7' { return 'arm32' }
        'armv7l' { return 'arm32' }
        'armhf' { return 'arm32' }
        default { return $Value.ToLowerInvariant() }
    }
}

function Get-Target {
    $platform = Get-Platform

    # ARCH wins over VAELRUN_ARCH, which wins over the machine detection.
    $raw = $env:ARCH
    if (-not $raw) {
        $raw = $env:VAELRUN_ARCH
    }
    if (-not $raw) {
        try {
            $raw = [System.Runtime.InteropServices.RuntimeInformation]::OSArchitecture.ToString()
        } catch {
            $raw = $null
        }
    }
    if (-not $raw) {
        $raw = $env:PROCESSOR_ARCHITECTURE
    }

    $arch = $raw
    if ($raw) {
        $arch = Get-NormalizedArch $raw
    }

    switch ($arch) {
        'amd64' { return "x86_64-$platform" }
        'arm64' { return "aarch64-$platform" }
        default {
            throw "unsupported platform: $platform / $arch"
        }
    }
}

function Get-ArchiveExt([string]$Triple) {
    if ($Triple -like '*pc-windows-msvc') {
        return 'zip'
    }
    return 'tar.gz'
}

function ConvertTo-Version([string]$Value) {
    $version = $Value.Trim()
    if ($version.StartsWith('v')) {
        $version = $version.Substring(1)
    }
    if ($version -notmatch '^[0-9]+\.[0-9]+\.[0-9]+(-[0-9A-Za-z][0-9A-Za-z.-]*)?$') {
        throw "not a vaelrun version: $Value"
    }
    return $version
}

function Get-Version {
    if ($env:VAELRUN_VERSION) {
        return (ConvertTo-Version $env:VAELRUN_VERSION)
    }
    foreach ($url in @(
            'https://raw.githubusercontent.com/vaelworks/vaelrun/dev/latest.txt',
            'https://vaelrun.dev/latest.txt'
        )) {
        try {
            $raw = (Invoke-WebRequest -UseBasicParsing -Uri $url -TimeoutSec 30).Content
            return (ConvertTo-Version ([string]$raw))
        } catch {
            continue
        }
    }
    throw 'cannot determine the latest version; set VAELRUN_VERSION'
}

function Get-CheckVersion {
    if ($env:VAELRUN_VERSION) {
        return (ConvertTo-Version $env:VAELRUN_VERSION)
    }
    $file = Join-Path $PSScriptRoot 'latest.txt'
    if (Test-Path -LiteralPath $file) {
        return (ConvertTo-Version (Get-Content -LiteralPath $file -Raw))
    }
    throw '-Check needs VAELRUN_VERSION or latest.txt beside install.ps1'
}

function Save-Https([string]$Url, [string]$Path) {
    if (-not $Url.StartsWith('https://')) {
        throw "refusing non-HTTPS URL: $Url"
    }
    Invoke-WebRequest -UseBasicParsing -Uri $Url -OutFile $Path -TimeoutSec 300
}

function Get-ExpectedHash([string]$SumsPath, [string]$Name) {
    foreach ($line in Get-Content -LiteralPath $SumsPath) {
        $trimmed = $line.Trim()
        if (-not $trimmed) {
            continue
        }
        $parts = $trimmed -split '\s+', 2
        if ($parts.Count -eq 2 -and $parts[1] -eq $Name) {
            return $parts[0].ToLowerInvariant()
        }
    }
    throw "SHA256SUMS.txt has no entry for $Name"
}

function Assert-Checksum([string]$Archive, [string]$SumsPath, [string]$Name) {
    if (-not (Test-Path -LiteralPath $SumsPath)) {
        throw "checksum file is missing: $SumsPath"
    }
    $expected = Get-ExpectedHash $SumsPath $Name
    $actual = (Get-FileHash -LiteralPath $Archive -Algorithm SHA256).Hash.ToLowerInvariant()
    if ($actual -ne $expected) {
        throw "checksum mismatch for $Name`: expected $expected, got $actual"
    }
}

function Unblock-Path([string]$Path) {
    if ($script:UnblockHook) {
        & $script:UnblockHook $Path
        return
    }
    if (-not (Test-Windows)) {
        return
    }
    Unblock-File -LiteralPath $Path
}

function Assert-ZipEntries([string]$Archive) {
    Add-Type -AssemblyName System.IO.Compression
    Add-Type -AssemblyName System.IO.Compression.FileSystem
    $zip = [System.IO.Compression.ZipFile]::OpenRead($Archive)
    try {
        foreach ($entry in $zip.Entries) {
            $name = $entry.FullName
            if ([System.IO.Path]::IsPathRooted($name) -or (($name -split '[\\/]') -contains '..')) {
                throw "unsafe archive entry: $name"
            }
        }
    } finally {
        $zip.Dispose()
    }
}

function Expand-SafeArchive([string]$Archive, [string]$Dest) {
    if ($Archive.EndsWith('.zip')) {
        Assert-ZipEntries $Archive
        Expand-Archive -LiteralPath $Archive -DestinationPath $Dest -Force
        return
    }

    $entries = & tar -tzf $Archive
    if ($LASTEXITCODE -ne 0) {
        throw "cannot list archive: $Archive"
    }
    foreach ($entry in $entries) {
        if ($entry.StartsWith('/') -or (($entry -split '/') -contains '..')) {
            throw "unsafe archive entry: $entry"
        }
    }
    & tar -xzf $Archive -C $Dest
    if ($LASTEXITCODE -ne 0) {
        throw "cannot extract archive: $Archive"
    }
}

# Verify, then unblock the download, extract, install one binary, unblock it.
# Nothing is extracted and nothing is unblocked until the checksum matches.
function Install-Archive([string]$Archive, [string]$SumsPath, [string]$Dest) {
    $name = Split-Path -Leaf $Archive

    Assert-Checksum $Archive $SumsPath $name

    if ($script:TargetTriple -like '*pc-windows-msvc') {
        $binary = 'vrun.exe'
    } else {
        $binary = 'vrun'
    }

    Unblock-Path $Archive

    $stage = Join-Path ([System.IO.Path]::GetTempPath()) ("vaelrun-extract-" + [guid]::NewGuid().ToString('N'))
    New-Item -ItemType Directory -Path $stage | Out-Null
    try {
        Expand-SafeArchive $Archive $stage
        $source = Join-Path $stage $binary
        if (-not (Test-Path -LiteralPath $source)) {
            throw "archive does not contain $binary"
        }
        if (-not (Test-Path -LiteralPath $Dest)) {
            New-Item -ItemType Directory -Path $Dest -Force | Out-Null
        }
        Copy-Item -LiteralPath $source -Destination (Join-Path $Dest $binary) -Force
    } finally {
        Remove-Item -LiteralPath $stage -Recurse -Force
    }

    Unblock-Path (Join-Path $Dest $binary)
}

function Invoke-Check {
    $script:TargetTriple = Get-Target
    $version = Get-CheckVersion
    $ext = Get-ArchiveExt $script:TargetTriple
    Write-Output ("{0} vrun-{1}-{0}.{2}" -f $script:TargetTriple, $version, $ext)
}

function Invoke-SelfTest {
    $script:TargetTriple = 'x86_64-pc-windows-msvc'
    Add-Type -AssemblyName System.IO.Compression
    Add-Type -AssemblyName System.IO.Compression.FileSystem

    $tmp = Join-Path ([System.IO.Path]::GetTempPath()) ("vaelrun-selftest-" + [guid]::NewGuid().ToString('N'))
    New-Item -ItemType Directory -Path $tmp | Out-Null
    $savedInstallDir = $env:VAELRUN_INSTALL_DIR
    $savedXdgBinHome = $env:XDG_BIN_HOME
    $savedLocalAppData = $env:LOCALAPPDATA
    try {
        $log = Join-Path $tmp 'unblock.log'
        $script:SelfTestLog = $log
        $script:UnblockHook = {
            param([string]$Path)
            Add-Content -LiteralPath $script:SelfTestLog -Value $Path
        }

        $name = 'vrun-0.0.0-alpha.5-x86_64-pc-windows-msvc.zip'
        $archive = Join-Path $tmp $name
        Set-Content -LiteralPath $archive -Value 'this is not an archive'
        $sums = Join-Path $tmp 'SHA256SUMS.txt'
        Set-Content -LiteralPath $sums -Value (('0' * 64) + '  ' + $name)
        $dest = Join-Path $tmp 'installed'
        New-Item -ItemType Directory -Path $dest | Out-Null

        $accepted = $false
        try {
            Install-Archive $archive $sums $dest
            $accepted = $true
        } catch {
            $accepted = $false
        }
        if ($accepted) {
            throw 'self-test: a mismatched checksum was accepted'
        }
        if ((Test-Path -LiteralPath $log) -and (Get-Content -LiteralPath $log)) {
            throw 'self-test: unblock ran before the checksum matched'
        }
        if (Test-Path -LiteralPath (Join-Path $dest 'vrun.exe')) {
            throw 'self-test: a mismatched checksum extracted a binary'
        }

        $badZip = Join-Path $tmp 'bad.zip'
        $stream = [System.IO.File]::Open($badZip, [System.IO.FileMode]::Create)
        try {
            $zip = New-Object System.IO.Compression.ZipArchive($stream, [System.IO.Compression.ZipArchiveMode]::Create)
            try {
                $entry = $zip.CreateEntry('../escape')
                $writer = New-Object System.IO.StreamWriter($entry.Open())
                $writer.Write('x')
                $writer.Dispose()
            } finally {
                $zip.Dispose()
            }
        } finally {
            $stream.Dispose()
        }
        $rejected = $false
        try {
            Assert-ZipEntries $badZip
        } catch {
            $rejected = $true
        }
        if (-not $rejected) {
            throw 'self-test: accepted an archive entry outside the extract directory'
        }

        # Get-InstallDir precedence: VAELRUN_INSTALL_DIR > XDG_BIN_HOME >
        # default. It only computes a path, so no real directory is touched.
        $env:VAELRUN_INSTALL_DIR = Join-Path $tmp 'override'
        $env:XDG_BIN_HOME = Join-Path $tmp 'xdg-bin'
        if ((Get-InstallDir) -ne $env:VAELRUN_INSTALL_DIR) {
            throw 'self-test: VAELRUN_INSTALL_DIR did not win over XDG_BIN_HOME'
        }
        Remove-Item -Path 'Env:VAELRUN_INSTALL_DIR' -ErrorAction SilentlyContinue
        if ((Get-InstallDir) -ne $env:XDG_BIN_HOME) {
            throw 'self-test: XDG_BIN_HOME was not honored'
        }
        Remove-Item -Path 'Env:XDG_BIN_HOME' -ErrorAction SilentlyContinue
        if (Test-Windows) {
            if ($savedLocalAppData) {
                $expectedDefault = Join-Path $savedLocalAppData 'Programs\bin'
            } else {
                $expectedDefault = Join-Path $env:USERPROFILE 'AppData\Local\Programs\bin'
            }
        } else {
            $expectedDefault = Join-Path $HOME '.local/bin'
        }
        if ((Get-InstallDir) -ne $expectedDefault) {
            throw "self-test: default install dir is $(Get-InstallDir), expected $expectedDefault"
        }

        Write-Output 'install.ps1 self-test passed'
    } finally {
        if ($null -eq $savedInstallDir) {
            Remove-Item -Path 'Env:VAELRUN_INSTALL_DIR' -ErrorAction SilentlyContinue
        } else {
            $env:VAELRUN_INSTALL_DIR = $savedInstallDir
        }
        if ($null -eq $savedXdgBinHome) {
            Remove-Item -Path 'Env:XDG_BIN_HOME' -ErrorAction SilentlyContinue
        } else {
            $env:XDG_BIN_HOME = $savedXdgBinHome
        }
        if ($null -eq $savedLocalAppData) {
            Remove-Item -Path 'Env:LOCALAPPDATA' -ErrorAction SilentlyContinue
        } else {
            $env:LOCALAPPDATA = $savedLocalAppData
        }
        Remove-Item -LiteralPath $tmp -Recurse -Force
    }
}

function Invoke-Install {
    $version = Get-Version

    $dest = Get-InstallDir
    if (-not $dest) {
        throw 'install directory is empty'
    }

    $ext = Get-ArchiveExt $script:TargetTriple
    $asset = "vrun-$version-$($script:TargetTriple).$ext"
    $release = "https://github.com/vaelworks/vaelrun/releases/download/v$version"

    $tmp = Join-Path ([System.IO.Path]::GetTempPath()) ("vaelrun-install-" + [guid]::NewGuid().ToString('N'))
    New-Item -ItemType Directory -Path $tmp | Out-Null
    try {
        Save-Https "$release/$asset" (Join-Path $tmp $asset)
        Save-Https "$release/SHA256SUMS.txt" (Join-Path $tmp 'SHA256SUMS.txt')
        Install-Archive (Join-Path $tmp $asset) (Join-Path $tmp 'SHA256SUMS.txt') $dest
    } finally {
        Remove-Item -LiteralPath $tmp -Recurse -Force
    }

    Write-Output "Installed vrun $version to $dest"
    Write-Output "Add $dest to PATH to run vrun without the full path."
}

if ($Help) {
    Show-Help
    exit 0
}
if ($SelfTest) {
    Invoke-SelfTest
    exit 0
}
if ($Check) {
    Invoke-Check
    exit 0
}

$script:TargetTriple = Get-Target
Invoke-Install
