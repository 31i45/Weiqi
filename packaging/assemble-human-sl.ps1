# 组装 Human SL 可选扩展包（独立 Release 资产，不并入 full 包）。
#
# 产物：dist/weiqi-human-sl-addon-windows-x64-v0.1.1.zip
# 用户解压到 full 包根目录（与 weiqi-gui.exe 同级）后，最终路径为：
#   engines/human-sl/manifest.json
#   engines/human-sl/b18c384nbt-humanv0.bin.gz
# 应用会自动发现 engines/*/manifest.json，无需命令行配置。
[CmdletBinding()]
param(
    [Parameter(Mandatory = $true)]
    [string]$FullDir,
    [string]$OutputDir = "dist",
    [string]$ModelUrl,
    [string]$ModelPath,
    [string]$ModelSha256 = "637746e44f0efe00ad1245a50aa9bbf0716efe364c43965ead97bd6835d84ab5",
    [string]$Version,
    [switch]$Verify
)

$ErrorActionPreference = 'Stop'

if (-not (Test-Path -LiteralPath $FullDir)) {
    throw "full package directory not found: $FullDir"
}
$FullDir = (Resolve-Path -LiteralPath $FullDir).Path
foreach ($required in @(
    'weiqi.exe',
    'engines/manifest.json',
    'engines/katago/katago.exe',
    'engines/katago/default.cfg',
    'engines/models/model.bin.gz'
)) {
    $path = Join-Path $FullDir $required
    if (-not (Test-Path -LiteralPath $path)) {
        throw "full package is missing $required"
    }
}

if (-not $Version) {
    $match = [regex]::Match((Get-Content -LiteralPath (Join-Path $PSScriptRoot '..\Cargo.toml') -Raw), '(?m)^version\s*=\s*"([^"]+)"')
    if (-not $match.Success) {
        throw 'cannot read workspace version from Cargo.toml'
    }
    $Version = $match.Groups[1].Value
}
$OutputDir = (New-Item -ItemType Directory -Force -Path $OutputDir).FullName

$modelFile = $null
if ($ModelPath) {
    if (-not (Test-Path -LiteralPath $ModelPath)) {
        throw "human model not found: $ModelPath"
    }
    $modelFile = (Resolve-Path -LiteralPath $ModelPath).Path
} elseif ($ModelUrl) {
    $modelFile = Join-Path $env:TEMP 'b18c384nbt-humanv0.bin.gz'
    if (-not (Test-Path -LiteralPath $modelFile)) {
        Write-Output "downloading Human SL model: $ModelUrl"
        Invoke-WebRequest -Uri $ModelUrl -OutFile $modelFile -UseBasicParsing
    }
} else {
    throw 'provide -ModelPath or -ModelUrl for the Human SL model'
}

$modelHash = (Get-FileHash -Algorithm SHA256 -LiteralPath $modelFile).Hash.ToLower()
if ($ModelSha256 -and $modelHash -ne $ModelSha256.ToLower()) {
    throw "Human SL model sha256 mismatch: expected $ModelSha256, got $modelHash"
}

function Get-RelativeSha256([string]$Root, [string]$Relative) {
    $path = Join-Path $Root $Relative
    if (-not (Test-Path -LiteralPath $path)) {
        throw "cannot hash missing file: $Relative"
    }
    return (Get-FileHash -Algorithm SHA256 -LiteralPath $path).Hash.ToLower()
}

$staging = Join-Path $OutputDir '.human-sl-staging'
if (Test-Path -LiteralPath $staging) {
    Remove-Item -LiteralPath $staging -Recurse -Force
}
$humanDir = Join-Path $staging 'engines/human-sl'
New-Item -ItemType Directory -Force -Path $humanDir | Out-Null
New-Item -ItemType Directory -Force -Path (Join-Path $humanDir 'LICENSES') | Out-Null

$modelName = 'b18c384nbt-humanv0.bin.gz'
$stagedModel = Join-Path $humanDir $modelName
Copy-Item -LiteralPath $modelFile -Destination $stagedModel -Force
$modelHash = (Get-FileHash -Algorithm SHA256 -LiteralPath $stagedModel).Hash.ToLower()

$hashes = [ordered]@{
    'engines/katago/katago.exe'      = Get-RelativeSha256 $FullDir 'engines/katago/katago.exe'
    'engines/katago/default.cfg'     = Get-RelativeSha256 $FullDir 'engines/katago/default.cfg'
    'engines/models/model.bin.gz'    = Get-RelativeSha256 $FullDir 'engines/models/model.bin.gz'
    "engines/human-sl/$modelName"    = $modelHash
}

$manifest = [ordered]@{
    schema            = 1
    name              = 'katago-human'
    command           = @(
        'engines/katago/katago.exe',
        'gtp',
        '-model',
        'engines/models/model.bin.gz',
        '-human-model',
        "engines/human-sl/$modelName",
        '-config',
        'engines/katago/default.cfg'
    )
    model             = 'engines/models/model.bin.gz'
    sha256            = $hashes
    license           = 'KataGo Neural Network License'
    source            = 'https://github.com/lightvector/KataGo/releases/tag/v1.15.0'
    human_sl_profile  = 'rank_5k'
}
$manifestPath = Join-Path $humanDir 'manifest.json'
$utf8 = New-Object System.Text.UTF8Encoding($false)
[System.IO.File]::WriteAllText(
    $manifestPath,
    ($manifest | ConvertTo-Json -Depth 6),
    $utf8
)

$license = @'
weiqi Human SL add-on third-party notices
=========================================

KataGo neural-network weights (b18c384nbt-humanv0.bin.gz):
    KataGo Neural Network License
    https://katagotraining.org/network_license/

The model is downloaded from the official KataGo v1.15.0 release:
    https://github.com/lightvector/KataGo/releases/tag/v1.15.0

This add-on contains only the Human SL model, its manifest and this notice.
It reuses the KataGo executable and b6c96 model already present in the full
package; it does not bundle CUDA, cuDNN or any GPU runtime.
'@
[System.IO.File]::WriteAllText((Join-Path $humanDir 'LICENSES/README.txt'), $license, $utf8)

$readme = @"
Weiqi Human SL 可选扩展（v$Version，Windows x64）

用法（无需命令行）：
1. 先解压 weiqi-full-cpu-windows-x64-v$Version.zip；
2. 把本压缩包解压到同一个文件夹（与 weiqi-gui.exe 同级，合并 engines 目录）；
3. 最终应得到：
     <Weiqi>\engines\human-sl\manifest.json
     <Weiqi>\engines\human-sl\b18c384nbt-humanv0.bin.gz
4. 重新启动 weiqi-gui.exe；human_5k ... human_9d 档位即可使用。

说明：
- 本扩展必须与 v$Version 的 full 包配套；版本不一致时 manifest 哈希校验会失败。
- 不会覆盖 full 包原有的 engines\manifest.json（普通 KataGo 档位保持不变）。
- 如果不想要 Human SL，直接删除 engines\human-sl 目录即可恢复。
"@
[System.IO.File]::WriteAllText((Join-Path $staging 'HUMAN-SL-README.txt'), $readme, $utf8)

$zip = Join-Path $OutputDir "weiqi-human-sl-addon-windows-x64-v$Version.zip"
if (Test-Path -LiteralPath $zip) {
    Remove-Item -LiteralPath $zip -Force
}
Add-Type -AssemblyName System.IO.Compression.FileSystem
[System.IO.Compression.ZipFile]::CreateFromDirectory(
    $staging,
    $zip,
    [System.IO.Compression.CompressionLevel]::Optimal,
    $false
)
$zipHash = (Get-FileHash -Algorithm SHA256 -LiteralPath $zip).Hash.ToLower()
"$zipHash  $(Split-Path $zip -Leaf)" | Out-File "$zip.sha256" -Encoding ascii

if ($Verify) {
    $target = Join-Path $FullDir 'engines/human-sl'
    if (Test-Path -LiteralPath $target) {
        Remove-Item -LiteralPath $target -Recurse -Force
    }
    Expand-Archive -LiteralPath $zip -DestinationPath $FullDir -Force
    $configDir = Join-Path $env:TEMP ("weiqi-human-sl-verify-" + [guid]::NewGuid().ToString('N'))
    New-Item -ItemType Directory -Force -Path $configDir | Out-Null
    $previous = $env:WEIQI_CONFIG_DIR
    try {
        $env:WEIQI_CONFIG_DIR = $configDir
        $listing = & (Join-Path $FullDir 'weiqi.exe') local --list-opponents 2>&1 | Out-String
        if ($LASTEXITCODE -ne 0) {
            throw "weiqi local --list-opponents failed: $listing"
        }
        foreach ($level in @('human_5k', 'human_1d', 'human_9d')) {
            $line = ($listing -split "`n" | Where-Object { $_ -match "^\s*$level\s" } | Select-Object -First 1)
            if (-not $line -or $line -notmatch 'available') {
                throw "Human SL level $level is not available after merge:`n$listing"
            }
        }
    } finally {
        $env:WEIQI_CONFIG_DIR = $previous
        Remove-Item -LiteralPath $target -Recurse -Force -ErrorAction SilentlyContinue
        Remove-Item -LiteralPath $configDir -Recurse -Force -ErrorAction SilentlyContinue
    }
}

Remove-Item -LiteralPath $staging -Recurse -Force
Write-Output "HUMAN_SL_ADDON zip=$zip bytes=$((Get-Item -LiteralPath $zip).Length) sha256=$zipHash version=$Version"
