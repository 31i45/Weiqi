<#
.SYNOPSIS
    Assemble a `weiqi-full-cpu` package around an official KataGo release.

.DESCRIPTION
    Verifies the KataGo release zip and model with SHA-256, trims everything but
    the engine binary, copies the Rust `weiqi` (TUI) and `weiqi-gui` (native
    desktop) binaries, the model and the default config, adds LICENSES/ and
    generates engines/manifest.json plus README.md.
    No CUDA / cuDNN runtime is bundled.

    Nothing is downloaded silently: pass either -KataGoZip or -KataGoUrl and
    either -Model or -ModelUrl explicitly.

.EXAMPLE
    ./packaging/assemble-full.ps1 `
        -KataGoUrl https://github.com/lightvector/KataGo/releases/download/v1.15.3/katago-v1.15.3-eigen-windows-x64.zip `
        -KataGoSha256 <hex> -ModelUrl https://.../model.bin.gz -ModelSha256 <hex> `
        -OutputDir dist/weiqi-full-cpu
#>
[CmdletBinding()]
param(
    [string]$KataGoZip,
    [string]$KataGoUrl,
    [Parameter(Mandatory = $true)][string]$KataGoSha256,
    [string]$Model,
    [string]$ModelUrl,
    [string]$ModelSha256,
    [Parameter(Mandatory = $true)][string]$OutputDir,
    [string]$Config,
    [string]$WeiqiBinary,
    [string]$GuiBinary,
    [string]$Source = "https://github.com/lightvector/KataGo/releases",
    [switch]$SkipWeiqi
)

$ErrorActionPreference = "Stop"

function Assert-Sha256 {
    param([string]$Path, [string]$Expected, [string]$What)
    if ([string]::IsNullOrWhiteSpace($Expected)) {
        throw "missing expected SHA-256 for $What"
    }
    $actual = (Get-FileHash -Algorithm SHA256 -LiteralPath $Path).Hash.ToLowerInvariant()
    if ($actual -ne $Expected.Trim().ToLowerInvariant()) {
        throw "SHA-256 mismatch for ${What}: expected $Expected, got $actual"
    }
    return $actual
}

if ([string]::IsNullOrWhiteSpace($KataGoZip) -eq [string]::IsNullOrWhiteSpace($KataGoUrl)) {
    throw "pass exactly one of -KataGoZip or -KataGoUrl"
}
if ([string]::IsNullOrWhiteSpace($Model) -eq [string]::IsNullOrWhiteSpace($ModelUrl)) {
    throw "pass exactly one of -Model or -ModelUrl"
}
if ([string]::IsNullOrWhiteSpace($ModelSha256)) {
    throw "-ModelSha256 is required"
}

$repoRoot = Split-Path -Parent $PSScriptRoot
if ([string]::IsNullOrWhiteSpace($Config)) {
    $Config = Join-Path $PSScriptRoot "katago-default.cfg"
}
$exeSuffix = if ($IsWindows -or $env:OS -eq "Windows_NT") { ".exe" } else { "" }
if ([string]::IsNullOrWhiteSpace($WeiqiBinary) -and -not $SkipWeiqi) {
    $WeiqiBinary = Join-Path $repoRoot "target/release/weiqi$exeSuffix"
}
if ([string]::IsNullOrWhiteSpace($GuiBinary)) {
    $GuiBinary = Join-Path $repoRoot "target/release/weiqi-gui$exeSuffix"
}

$work = Join-Path ([System.IO.Path]::GetTempPath()) ("weiqi-full-" + [guid]::NewGuid().ToString("N"))
New-Item -ItemType Directory -Path $work | Out-Null
try {
    if ($KataGoZip) {
        $zip = (Resolve-Path -LiteralPath $KataGoZip).Path
    }
    else {
        $zip = Join-Path $work "katago.zip"
        Write-Host "downloading KataGo release: $KataGoUrl"
        Invoke-WebRequest -Uri $KataGoUrl -OutFile $zip -UseBasicParsing
    }
    $zipHash = Assert-Sha256 -Path $zip -Expected $KataGoSha256 -What "KataGo release zip"

    if ($Model) {
        $modelFile = (Resolve-Path -LiteralPath $Model).Path
    }
    else {
        $modelFile = Join-Path $work "model.bin.gz"
        Write-Host "downloading model: $ModelUrl"
        Invoke-WebRequest -Uri $ModelUrl -OutFile $modelFile -UseBasicParsing
    }
    $modelHash = Assert-Sha256 -Path $modelFile -Expected $ModelSha256 -What "KataGo model"

    $extract = Join-Path $work "extract"
    Expand-Archive -LiteralPath $zip -DestinationPath $extract -Force
    $binary = Get-ChildItem -LiteralPath $extract -Recurse -File |
        Where-Object { $_.Name -eq "katago" -or $_.Name -eq "katago.exe" } |
        Select-Object -First 1
    if (-not $binary) {
        throw "no katago / katago.exe found in $zip"
    }

    if (-not (Test-Path -LiteralPath $Config -PathType Leaf)) {
        throw "config template not found: $Config"
    }
    if (-not $SkipWeiqi -and -not (Test-Path -LiteralPath $WeiqiBinary -PathType Leaf)) {
        throw "weiqi binary not found: $WeiqiBinary (build with: cargo build --release -p weiqi-client)"
    }
    if (-not (Test-Path -LiteralPath $GuiBinary -PathType Leaf)) {
        throw "weiqi-gui binary not found: $GuiBinary (build with: cargo build --release -p weiqi-gui)"
    }

    $out = [System.IO.Path]::GetFullPath($OutputDir)
    $engineDir = Join-Path $out "engines/katago"
    $modelDir = Join-Path $out "engines/models"
    $licenseDir = Join-Path $out "LICENSES"
    New-Item -ItemType Directory -Force -Path $engineDir, $modelDir, $licenseDir | Out-Null

    $binaryName = $binary.Name
    $modelName = Split-Path -Leaf $modelFile
    $relBinary = "engines/katago/$binaryName"
    $relModel = "engines/models/$modelName"
    $relConfig = "engines/katago/default.cfg"

    Copy-Item -LiteralPath $binary.FullName -Destination (Join-Path $out $relBinary) -Force
    # KataGo on Windows needs its VC/OpenSSL/zlib/libzip DLLs next to the exe.
    $runtimeFiles = @()
    Get-ChildItem -LiteralPath $binary.Directory.FullName -File |
        Where-Object { $_.Name -match '\.(dll|so(\.\d+)*|dylib)$' -or $_.Name -eq 'cacert.pem' } |
        ForEach-Object {
            Copy-Item -LiteralPath $_.FullName -Destination (Join-Path $engineDir $_.Name) -Force
            $runtimeFiles += "engines/katago/$($_.Name)"
        }
    Copy-Item -LiteralPath $modelFile -Destination (Join-Path $out $relModel) -Force
    Copy-Item -LiteralPath $Config -Destination (Join-Path $out $relConfig) -Force
    if (-not $SkipWeiqi) {
        Copy-Item -LiteralPath $WeiqiBinary -Destination (Join-Path $out (Split-Path -Leaf $WeiqiBinary)) -Force
    }
    Copy-Item -LiteralPath $GuiBinary -Destination (Join-Path $out (Split-Path -Leaf $GuiBinary)) -Force

    Get-ChildItem -LiteralPath $extract -Recurse -File |
        Where-Object { $_.Name -match '^(LICENSE|COPYING|NOTICE)' } |
        ForEach-Object { Copy-Item -LiteralPath $_.FullName -Destination (Join-Path $licenseDir $_.Name) -Force }

    $licenseReadme = @'
weiqi-full-cpu third-party notices
==================================

KataGo engine code: MIT License
    https://github.com/lightvector/KataGo/blob/master/LICENSE

KataGo neural-network weights: KataGo Neural Network License
    https://katagotraining.org/network_license/

Bundled Windows runtime libraries (unmodified, from the official KataGo zip):
- OpenSSL 3 (libcrypto-3-x64.dll, libssl-3-x64.dll): Apache License 2.0
- zlib (libz.dll): zlib License
- libzip (libzip.dll): BSD 3-Clause
- Microsoft Visual C++ runtime (msvcp140*.dll, vcruntime140*.dll):
  Microsoft Visual C++ Redistributable license

This package bundles only the KataGo executable, its runtime libraries, one
model, a CPU config and this notice directory. It does NOT bundle CUDA, cuDNN
or any GPU runtime.
'@
    Set-Content -LiteralPath (Join-Path $licenseDir "README.txt") -Value $licenseReadme -Encoding UTF8
    $hashes = [ordered]@{}
    foreach ($relative in @($relBinary, $relModel, $relConfig) + $runtimeFiles) {
        $hashes[$relative] = (Get-FileHash -Algorithm SHA256 -LiteralPath (Join-Path $out $relative)).Hash.ToLowerInvariant()
    }
    $manifest = [ordered]@{
        schema  = 1
        name    = "katago-cpu"
        command = @($relBinary, "gtp", "-model", $relModel, "-config", $relConfig)
        model   = $relModel
        sha256  = $hashes
        license = "MIT + KataGo Neural Network License"
        source  = $Source
    }
    $manifestPath = Join-Path $out "engines/manifest.json"
    $manifestJson = $manifest | ConvertTo-Json -Depth 6
    [System.IO.File]::WriteAllText($manifestPath, $manifestJson, [System.Text.UTF8Encoding]::new($false))

    # 组装后自检：重新读取 manifest，确认每个 sha256 都与磁盘文件一致。
    $parsedManifest = Get-Content -LiteralPath $manifestPath -Raw | ConvertFrom-Json
    $verified = 0
    foreach ($entry in $parsedManifest.sha256.PSObject.Properties) {
        $actual = (Get-FileHash -Algorithm SHA256 -LiteralPath (Join-Path $out $entry.Name)).Hash.ToLowerInvariant()
        if ($actual -ne [string]$entry.Value) {
            throw "manifest self-check failed for $($entry.Name): expected $($entry.Value), got $actual"
        }
        $verified++
    }

    $readme = @"
weiqi-full-cpu
==============

This package contains:

- weiqi$([System.IO.Path]::GetExtension($WeiqiBinary)) (TUI/CLI client)
- weiqi-gui$([System.IO.Path]::GetExtension($GuiBinary)) (native desktop GUI; double-click to play)
- engines/manifest.json (SHA-256 verified at startup)
- $relBinary
- KataGo runtime libraries (DLLs on Windows)
- $relModel
- $relConfig
- LICENSES/

Run weiqi from this directory for the terminal UI; the client auto-discovers
engines/manifest.json. Double-click weiqi-gui for the native window (no
terminal needed), or start it with `weiqi-gui --lang en`.
If the manifest or any hash is invalid the engine is ignored with a warning and
the pure-Rust fallback stays available. The TUI binary is unchanged.

KataGo release SHA-256: $zipHash
Model SHA-256:          $modelHash
Source:                 $Source

Licensing: KataGo code is MIT; network weights use the KataGo Neural Network
License. See LICENSES/. CUDA/cuDNN runtimes are deliberately not bundled.

Reproducibility: rebuild this package with packaging/assemble-full.ps1 or
packaging/assemble-full.sh and the same verified inputs.
"@
    Set-Content -LiteralPath (Join-Path $out "README.md") -Value $readme -Encoding UTF8

    Write-Host "assembled $out"
    Write-Host "  manifest: $manifestPath"
    Write-Host "  manifest verified: $verified hashes"
    Write-Host "  zip sha256: $zipHash"
    Write-Host "  model sha256: $modelHash"
}
finally {
    Remove-Item -LiteralPath $work -Recurse -Force -ErrorAction SilentlyContinue
}
