<#
.SYNOPSIS
    交付脚本：刷新 release 客户端，产出 full / lite 两个 ZIP 与 .sha256，并做产物一致性检查。

.DESCRIPTION
    职责边界：
      - packaging/assemble-full.ps1 负责用官方 KataGo release 组装 full 目录并生成 manifest；
      - 本脚本负责产出 dist/*.zip + .sha256，并对 ZIP 内的交付物做一致性冒烟；
      - packaging/e2e-full.ps1 负责已组装目录上的行为级端到端冒烟（GTP 握手等）。

    1. 从 Cargo.toml 读取 workspace version；
    2. 除非 -SkipBuild，重新构建 release 客户端（weiqi TUI + weiqi-gui 原生窗口）
       并刷新 full 包里的两个 exe；除非 -SkipLite，同时构建纯 Rust 版
       （--no-default-features）到 target/lite；
    3. 产出 full 包 ZIP（内容位于 zip 根）与 lite 包 ZIP（仅 TUI exe + README.txt），
       并在旁边写 <zip>.sha256（`<hex>  <filename>`，小写 hex）；
    4. 在独立临时目录解压并验证：两个 exe 的 version / --list-opponents /
       engine setup --verify、exe 内嵌图标、weiqi-gui --version（重定向读取）、
       weiqi-gui 的 PE 子系统为 GUI、ZIP 清单与解压结果一致。

    不会删除 dist 中其他产物；同名文件直接覆盖。

.EXAMPLE
    pwsh -NoProfile -File packaging/deliver-full.ps1

.EXAMPLE
    pwsh -NoProfile -File packaging/deliver-full.ps1 -SkipBuild
#>
[CmdletBinding()]
param(
    [string]$FullDir = "local-engine/weiqi-full-cpu",
    [string]$OutputDir = "dist",
    [switch]$SkipBuild,
    [switch]$SkipLite
)

$ErrorActionPreference = "Stop"
# 原生命令写 stderr 时不触发终止错误；失败由退出码统一判断。
$PSNativeCommandUseErrorActionPreference = $false

function Resolve-RepoPath {
    param(
        [Parameter(Mandatory = $true)][string]$Path,
        [Parameter(Mandatory = $true)][string]$Root
    )
    if ([System.IO.Path]::IsPathRooted($Path)) {
        return [System.IO.Path]::GetFullPath($Path)
    }
    return [System.IO.Path]::GetFullPath((Join-Path $Root $Path))
}

# 读取 PE 头 OptionalHeader.Subsystem（偏移 e_lfanew + 0x5C，u16）。
# 2 = IMAGE_SUBSYSTEM_WINDOWS_GUI，3 = IMAGE_SUBSYSTEM_WINDOWS_CUI。
function Get-PeSubsystem {
    param([Parameter(Mandatory = $true)][string]$Path)
    $stream = [System.IO.File]::OpenRead((Resolve-Path -LiteralPath $Path).Path)
    try {
        $reader = New-Object System.IO.BinaryReader($stream)
        $stream.Position = 0x3C
        $lfanew = $reader.ReadUInt32()
        $stream.Position = [int64]$lfanew + 0x5C
        return [int]$reader.ReadUInt16()
    }
    finally {
        $stream.Dispose()
    }
}

# ExtractAssociatedIcon 从 exe 资源段取图标；null 表示没有可提取的图标。
function Get-IconSize {
    param([Parameter(Mandatory = $true)][string]$Path)
    try {
        Add-Type -AssemblyName System.Drawing -ErrorAction Stop
        $icon = [System.Drawing.Icon]::ExtractAssociatedIcon((Resolve-Path -LiteralPath $Path).Path)
        if ($null -eq $icon) { return $null }
        try {
            return ("{0}x{1}" -f $icon.Width, $icon.Height)
        }
        finally {
            $icon.Dispose()
        }
    }
    catch {
        return $null
    }
}

# GUI 子系统的 exe 在 PowerShell 里 `&` 不会等待，因此统一走 Start-Process -Wait
# 并把 stdout/stderr 重定向到临时文件，稳定拿到输出与退出码。
function Invoke-CapturedRun {
    param(
        [Parameter(Mandatory = $true)][string]$Exe,
        [string[]]$Arguments = @(),
        [string]$WorkingDirectory = ""
    )
    $outFile = Join-Path ([System.IO.Path]::GetTempPath()) ("weiqi-run-" + [guid]::NewGuid().ToString("N") + ".out")
    $errFile = "$outFile.err"
    $sw = [System.Diagnostics.Stopwatch]::StartNew()
    try {
        $startParams = @{
            FilePath               = (Resolve-Path -LiteralPath $Exe).Path
            NoNewWindow            = $true
            Wait                   = $true
            PassThru               = $true
            RedirectStandardOutput = $outFile
            RedirectStandardError  = $errFile
        }
        if ($Arguments.Count -gt 0) { $startParams["ArgumentList"] = $Arguments }
        if ($WorkingDirectory) { $startParams["WorkingDirectory"] = $WorkingDirectory }
        $process = Start-Process @startParams
        $sw.Stop()
        $text = ""
        if (Test-Path -LiteralPath $outFile) { $text = [System.IO.File]::ReadAllText($outFile) }
        if (Test-Path -LiteralPath $errFile) { $text += [System.IO.File]::ReadAllText($errFile) }
        return [pscustomobject]@{ ExitCode = [int]$process.ExitCode; Text = $text; ElapsedMs = $sw.ElapsedMilliseconds }
    }
    finally {
        $sw.Stop()
        Remove-Item -LiteralPath $outFile, $errFile -Force -ErrorAction SilentlyContinue
    }
}

# 读取 ZIP 条目清单（不含目录条目），用于固定格式输出与解压一致性检查。
function Get-ZipManifest {
    param([Parameter(Mandatory = $true)][string]$Path)
    Add-Type -AssemblyName System.IO.Compression.FileSystem -ErrorAction SilentlyContinue
    $archive = [System.IO.Compression.ZipFile]::OpenRead((Resolve-Path -LiteralPath $Path).Path)
    try {
        $entries = @($archive.Entries | Where-Object { $_.Name -ne "" } | Sort-Object FullName)
        $bytes = [int64]0
        foreach ($entry in $entries) { $bytes += $entry.Length }
        return [pscustomobject]@{ Entries = $entries; Count = $entries.Count; Bytes = $bytes }
    }
    finally {
        $archive.Dispose()
    }
}

# full / lite 统一格式：产物名、体积（字节 + MiB）、SHA-256、ZIP 内文件清单。
function Write-PackageSummary {
    param(
        [Parameter(Mandatory = $true)][string]$Label,
        [Parameter(Mandatory = $true)][string]$Path,
        [Parameter(Mandatory = $true)][string]$Hash,
        [Parameter(Mandatory = $true)][object]$Manifest
    )
    $item = Get-Item -LiteralPath $Path
    Write-Host ""
    Write-Host "[OK] $Label package"
    Write-Host ("  product:     {0}" -f $item.Name)
    Write-Host ("  path:        {0}" -f $item.FullName)
    Write-Host ("  bytes:       {0}" -f $item.Length)
    Write-Host ("  MiB:         {0:N2}" -f ($item.Length / 1MB))
    Write-Host ("  sha256:      {0}" -f $Hash)
    Write-Host ("  sha256 file: {0}.sha256" -f $item.FullName)
    Write-Host ("  entries:     {0}" -f $Manifest.Count)
    foreach ($entry in $Manifest.Entries) {
        Write-Host ("    - {0}  {1} bytes ({2:N2} MiB)" -f $entry.FullName, $entry.Length, ($entry.Length / 1MB))
    }
    Write-Host ("  unpacked:    {0} bytes ({1:N2} MiB)" -f $Manifest.Bytes, ($Manifest.Bytes / 1MB))
}

$repoRoot = Split-Path -Parent $PSScriptRoot
$full = Resolve-RepoPath -Path $FullDir -Root $repoRoot
$outDir = Resolve-RepoPath -Path $OutputDir -Root $repoRoot
$isWin = ($IsWindows -or $env:OS -eq "Windows_NT")
$exeName = if ($isWin) { "weiqi.exe" } else { "weiqi" }
$guiExeName = if ($isWin) { "weiqi-gui.exe" } else { "weiqi-gui" }
$fullExe = Join-Path $full $exeName
$fullGuiExe = Join-Path $full $guiExeName
$builtExe = Join-Path $repoRoot (Join-Path "target/release" $exeName)
$builtGuiExe = Join-Path $repoRoot (Join-Path "target/release" $guiExeName)
$liteExe = Join-Path $repoRoot (Join-Path "target/lite/release" $exeName)

if (-not (Test-Path -LiteralPath $full -PathType Container)) {
    throw "full package directory not found: $full"
}
if (-not (Test-Path -LiteralPath (Join-Path $full "engines/manifest.json") -PathType Leaf)) {
    throw "engines/manifest.json not found under $full"
}

# 1. workspace version
$cargoToml = Join-Path $repoRoot "Cargo.toml"
$versionMatch = [regex]::Match((Get-Content -LiteralPath $cargoToml -Raw), '(?m)^version\s*=\s*"([^"]+)"')
if (-not $versionMatch.Success) {
    throw "workspace version not found in $cargoToml (expected a line like: version = `"0.1.0`")"
}
$version = $versionMatch.Groups[1].Value

function Invoke-CargoBuild {
    param([Parameter(Mandatory = $true)][string[]]$Arguments)
    Write-Host ("[..] cargo " + ($Arguments -join " "))
    Push-Location -LiteralPath $repoRoot
    try {
        $global:LASTEXITCODE = 0
        & cargo @Arguments
        $code = $LASTEXITCODE
        if ($null -eq $code) { $code = 0 }
    }
    finally {
        Pop-Location
    }
    if ($code -ne 0) {
        Write-Host "[FAIL] cargo $($Arguments -join ' ') exited $code"
        exit 1
    }
}

# 2. build
if (-not $SkipBuild) {
    Invoke-CargoBuild -Arguments @("build", "--release", "-p", "weiqi-client")
    if (-not (Test-Path -LiteralPath $builtExe -PathType Leaf)) {
        throw "build output not found: $builtExe"
    }
    Copy-Item -LiteralPath $builtExe -Destination $fullExe -Force
    Write-Host "copied $builtExe -> $fullExe"

    Invoke-CargoBuild -Arguments @("build", "--release", "-p", "weiqi-gui")
    if (-not (Test-Path -LiteralPath $builtGuiExe -PathType Leaf)) {
        throw "build output not found: $builtGuiExe"
    }
    Copy-Item -LiteralPath $builtGuiExe -Destination $fullGuiExe -Force
    Write-Host "copied $builtGuiExe -> $fullGuiExe"

    if (-not $SkipLite) {
        Invoke-CargoBuild -Arguments @("build", "--release", "-p", "weiqi-client", "--no-default-features", "--target-dir", "target/lite")
    }
}
if (-not (Test-Path -LiteralPath $fullExe -PathType Leaf)) {
    throw "weiqi binary not found in package: $fullExe (run without -SkipBuild)"
}
if (-not (Test-Path -LiteralPath $fullGuiExe -PathType Leaf)) {
    throw "weiqi-gui binary not found in package: $fullGuiExe (build with: cargo build --release -p weiqi-gui)"
}

$fullExeSize = (Get-Item -LiteralPath $fullExe).Length
Write-Host ("weiqi binary: {0} ({1} bytes, {2:N1} MiB)" -f $fullExe, $fullExeSize, ($fullExeSize / 1MB))
$fullGuiSize = (Get-Item -LiteralPath $fullGuiExe).Length
Write-Host ("weiqi-gui binary: {0} ({1} bytes, {2:N1} MiB)" -f $fullGuiExe, $fullGuiSize, ($fullGuiSize / 1MB))

$makeLiteZip = -not $SkipLite
if ($makeLiteZip) {
    if (-not (Test-Path -LiteralPath $liteExe -PathType Leaf)) {
        throw "lite binary not found: $liteExe (run without -SkipBuild/-SkipLite)"
    }
    $liteExeSize = (Get-Item -LiteralPath $liteExe).Length
    Write-Host ("lite binary:  {0} ({1} bytes, {2:N1} MiB)" -f $liteExe, $liteExeSize, ($liteExeSize / 1MB))
}

# 3. zips
New-Item -ItemType Directory -Force -Path $outDir | Out-Null

function Get-Sha256 {
    param([Parameter(Mandatory = $true)][string]$Path)
    return (Get-FileHash -Algorithm SHA256 -LiteralPath $Path).Hash.ToLowerInvariant()
}

function Write-Sha256File {
    param([Parameter(Mandatory = $true)][string]$Path)
    $hash = Get-Sha256 -Path $Path
    $name = Split-Path -Leaf $Path
    [System.IO.File]::WriteAllText("$Path.sha256", "$hash  $name`n", [System.Text.UTF8Encoding]::new($false))
    return $hash
}

$fullZip = Join-Path $outDir ("weiqi-full-cpu-windows-x64-v$version.zip")
Write-Host ""
Write-Host "[..] Compress-Archive full package -> $fullZip"
Compress-Archive -Path (Join-Path $full "*") -DestinationPath $fullZip -CompressionLevel Optimal -Force
$fullHash = Write-Sha256File -Path $fullZip
$fullManifest = Get-ZipManifest -Path $fullZip
Write-PackageSummary -Label "full" -Path $fullZip -Hash $fullHash -Manifest $fullManifest

$liteZip = $null
$liteHash = $null
$liteManifest = $null
if ($makeLiteZip) {
    $stage = Join-Path ([System.IO.Path]::GetTempPath()) ("weiqi-lite-stage-" + [guid]::NewGuid().ToString("N"))
    New-Item -ItemType Directory -Path $stage | Out-Null
    try {
        Copy-Item -LiteralPath $liteExe -Destination (Join-Path $stage $exeName) -Force
        $liteReadme = @"
解压即用：本目录中的 $exeName 可直接运行，无需安装。
开始对局：weiqi local --opponent novice_20k
纯 Rust 离线保底：本包不附带 KataGo 引擎，dan_1d 等档位会显示 needs engine。
图形界面：本 lite 包仅含终端版；$guiExeName 随 full 包提供。
"@
        [System.IO.File]::WriteAllText((Join-Path $stage "README.txt"), $liteReadme, [System.Text.UTF8Encoding]::new($false))

        $liteZip = Join-Path $outDir ("weiqi-lite-windows-x64-v$version.zip")
        Write-Host ""
        Write-Host "[..] Compress-Archive lite package -> $liteZip"
        Compress-Archive -Path (Join-Path $stage "*") -DestinationPath $liteZip -CompressionLevel Optimal -Force
        $liteHash = Write-Sha256File -Path $liteZip
        $liteManifest = Get-ZipManifest -Path $liteZip
        Write-PackageSummary -Label "lite" -Path $liteZip -Hash $liteHash -Manifest $liteManifest
    }
    finally {
        Remove-Item -LiteralPath $stage -Recurse -Force -ErrorAction SilentlyContinue
    }
}

# 4. verify from fresh extractions
$script:passCount = 0
$script:failCount = 0
$script:failures = [System.Collections.Generic.List[string]]::new()

function Write-Result {
    param(
        [Parameter(Mandatory = $true)][string]$Name,
        [Parameter(Mandatory = $true)][bool]$Ok,
        [string]$Detail = ""
    )
    if ($Ok) {
        $script:passCount++
        Write-Host "[PASS] $Name"
    }
    else {
        $script:failCount++
        $suffix = if ($Detail) { ": $Detail" } else { "" }
        $script:failures.Add("${Name}${suffix}")
        Write-Host ("[FAIL] {0}{1}" -f $Name, $suffix)
    }
}

function Invoke-Checked {
    param(
        [Parameter(Mandatory = $true)][string]$Name,
        [Parameter(Mandatory = $true)][string]$Exe,
        [string[]]$Arguments = @(),
        [int[]]$ExpectExit = @(0),
        [string[]]$ExpectMatch = @(),
        [string]$WorkingDirectory = ""
    )
    $lines = [System.Collections.Generic.List[string]]::new()
    $exitCode = -1
    $started = $false
    $sw = [System.Diagnostics.Stopwatch]::StartNew()
    try {
        $pushed = $false
        if ($WorkingDirectory) {
            Push-Location -LiteralPath $WorkingDirectory
            $pushed = $true
        }
        try {
            $global:LASTEXITCODE = 0
            & $Exe @Arguments 2>&1 | ForEach-Object { $lines.Add([string]$_) }
            $started = $true
            $exitCode = $LASTEXITCODE
            if ($null -eq $exitCode) { $exitCode = 0 }
        }
        finally {
            if ($pushed) { Pop-Location }
        }
    }
    catch {
        $lines.Add("invocation failed: $($_.Exception.Message)")
        $exitCode = -1
    }
    finally {
        $sw.Stop()
    }

    $text = $lines -join "`n"
    $problems = [System.Collections.Generic.List[string]]::new()
    if (-not $started) {
        $problems.Add("command failed to start")
    }
    elseif ($ExpectExit -notcontains $exitCode) {
        $problems.Add("exit=$exitCode expected=$($ExpectExit -join '/')")
    }
    foreach ($pattern in $ExpectMatch) {
        if ($text -notmatch $pattern) { $problems.Add("missing output /$pattern/") }
    }

    $ok = $problems.Count -eq 0
    if ($ok) {
        $script:passCount++
        Write-Host "[PASS] $Name (exit=$exitCode, $($sw.ElapsedMilliseconds)ms)"
    }
    else {
        $script:failCount++
        $msg = $problems -join "; "
        $script:failures.Add("${Name}: $msg")
        Write-Host "[FAIL] $Name (exit=$exitCode, $($sw.ElapsedMilliseconds)ms): $msg"
    }
    foreach ($line in $lines) {
        Write-Host "  $line"
    }
    return [pscustomobject]@{ Ok = $ok; ExitCode = $exitCode; Text = $text }
}

# ZIP 条目数/解压字节数应与写出的 ZIP 清单一致。
function Get-ExtractionSize {
    param([Parameter(Mandatory = $true)][string]$Path)
    $files = @(Get-ChildItem -LiteralPath $Path -Recurse -File)
    $bytes = [int64]0
    foreach ($file in $files) { $bytes += $file.Length }
    return [pscustomobject]@{ Count = $files.Count; Bytes = $bytes }
}

$tempRoot = Join-Path ([System.IO.Path]::GetTempPath()) ("weiqi-deliver-" + [guid]::NewGuid().ToString("N"))
New-Item -ItemType Directory -Path $tempRoot | Out-Null
$hadConfigEnv = Test-Path Env:WEIQI_CONFIG_DIR
$oldConfigEnv = $env:WEIQI_CONFIG_DIR
$finalFailCount = 0

try {
    Write-Host ""
    Write-Host "[..] verifying full package (fresh extraction)"
    $fullExtract = Join-Path $tempRoot "full"
    Expand-Archive -LiteralPath $fullZip -DestinationPath $fullExtract -Force
    $extractedFullExe = Join-Path $fullExtract $exeName
    $extractedFullGuiExe = Join-Path $fullExtract $guiExeName
    $fullConfig = Join-Path $tempRoot "config-full"
    New-Item -ItemType Directory -Force -Path $fullConfig | Out-Null
    $env:WEIQI_CONFIG_DIR = $fullConfig

    Invoke-Checked -Name "full: weiqi version" -Exe $extractedFullExe -Arguments @("version") -ExpectExit @(0) -ExpectMatch @("weiqi") -WorkingDirectory $fullExtract | Out-Null
    Invoke-Checked -Name "full: local --list-opponents (dan_1d available)" -Exe $extractedFullExe -Arguments @("local", "--list-opponents") -ExpectExit @(0) -ExpectMatch @('(?m)^dan_1d[ \t]+.*\bavailable\b') -WorkingDirectory $fullExtract | Out-Null
    Invoke-Checked -Name "full: engine setup --verify" -Exe $extractedFullExe -Arguments @("engine", "setup", "--verify", $fullExtract) -ExpectExit @(0) -WorkingDirectory $fullExtract | Out-Null

    # GUI 是 Windows GUI 子系统：必须重定向输出再等待，不能依赖 `&` 的隐含等待。
    $expectedGuiVersion = "weiqi-gui $version (protocol 3)"
    $guiRun = Invoke-CapturedRun -Exe $extractedFullGuiExe -Arguments @("--version") -WorkingDirectory $fullExtract
    $guiText = $guiRun.Text.Trim()
    Write-Result -Name "full: $guiExeName --version (redirected) == $expectedGuiVersion" `
        -Ok ($guiRun.ExitCode -eq 0 -and $guiText.Contains($expectedGuiVersion)) `
        -Detail ("exit={0} output='{1}'" -f $guiRun.ExitCode, $guiText)
    if ($guiText) { Write-Host ("  output: {0}" -f $guiText) }

    if ($isWin) {
        $tuiIcon = Get-IconSize -Path $extractedFullExe
        Write-Result -Name "full: $exeName has an embedded icon" -Ok (-not [string]::IsNullOrWhiteSpace($tuiIcon)) -Detail ("icon={0}" -f $(if ($tuiIcon) { $tuiIcon } else { "<none>" }))
        if ($tuiIcon) { Write-Host ("  $exeName icon: {0}" -f $tuiIcon) }

        $guiIcon = Get-IconSize -Path $extractedFullGuiExe
        Write-Result -Name "full: $guiExeName has an embedded icon" -Ok (-not [string]::IsNullOrWhiteSpace($guiIcon)) -Detail ("icon={0}" -f $(if ($guiIcon) { $guiIcon } else { "<none>" }))
        if ($guiIcon) { Write-Host ("  $guiExeName icon: {0}" -f $guiIcon) }

        $guiSubsystem = Get-PeSubsystem -Path $extractedFullGuiExe
        Write-Result -Name "full: $guiExeName PE subsystem is GUI (2)" -Ok ($guiSubsystem -eq 2) -Detail ("subsystem={0}" -f $guiSubsystem)
        Write-Host ("  $guiExeName subsystem: {0}" -f $guiSubsystem)
    }
    else {
        Write-Host "[SKIP] icon/subsystem checks are Windows-only"
    }

    Write-Result -Name "full zip contains $exeName" -Ok (Test-Path -LiteralPath $extractedFullExe -PathType Leaf) -Detail $extractedFullExe
    Write-Result -Name "full zip contains $guiExeName" -Ok (Test-Path -LiteralPath $extractedFullGuiExe -PathType Leaf) -Detail $extractedFullGuiExe

    $fullExtracted = Get-ExtractionSize -Path $fullExtract
    Write-Result -Name ("full: zip manifest matches extraction ({0} files, {1} bytes)" -f $fullManifest.Count, $fullManifest.Bytes) `
        -Ok ($fullExtracted.Count -eq $fullManifest.Count -and $fullExtracted.Bytes -eq $fullManifest.Bytes) `
        -Detail ("extracted {0} files, {1} bytes" -f $fullExtracted.Count, $fullExtracted.Bytes)

    if ($makeLiteZip) {
        Write-Host ""
        Write-Host "[..] verifying lite package (fresh extraction)"
        $liteExtract = Join-Path $tempRoot "lite"
        Expand-Archive -LiteralPath $liteZip -DestinationPath $liteExtract -Force
        $extractedLiteExe = Join-Path $liteExtract $exeName
        $liteConfig = Join-Path $tempRoot "config-lite"
        New-Item -ItemType Directory -Force -Path $liteConfig | Out-Null
        $env:WEIQI_CONFIG_DIR = $liteConfig

        Invoke-Checked -Name "lite: weiqi version" -Exe $extractedLiteExe -Arguments @("version") -ExpectExit @(0) -ExpectMatch @("weiqi") -WorkingDirectory $liteExtract | Out-Null
        Invoke-Checked -Name "lite: local --list-opponents (dan_1d needs engine)" -Exe $extractedLiteExe -Arguments @("local", "--list-opponents") -ExpectExit @(0) -ExpectMatch @('(?m)^dan_1d[ \t]+.*\bneeds engine\b') -WorkingDirectory $liteExtract | Out-Null

        $liteExtracted = Get-ExtractionSize -Path $liteExtract
        Write-Result -Name ("lite: zip manifest matches extraction ({0} files, {1} bytes)" -f $liteManifest.Count, $liteManifest.Bytes) `
            -Ok ($liteExtracted.Count -eq $liteManifest.Count -and $liteExtracted.Bytes -eq $liteManifest.Bytes) `
            -Detail ("extracted {0} files, {1} bytes" -f $liteExtracted.Count, $liteExtracted.Bytes)

        $env:WEIQI_CONFIG_DIR = $fullConfig
    }

    Write-Result -Name "sha256 sidecar matches full zip" -Ok ((Get-Content -LiteralPath "$fullZip.sha256" -Raw) -match ("^" + [regex]::Escape($fullHash) + "  " + [regex]::Escape((Split-Path -Leaf $fullZip)))) -Detail "$fullZip.sha256"
    if ($makeLiteZip) {
        Write-Result -Name "sha256 sidecar matches lite zip" -Ok ((Get-Content -LiteralPath "$liteZip.sha256" -Raw) -match ("^" + [regex]::Escape($liteHash) + "  " + [regex]::Escape((Split-Path -Leaf $liteZip)))) -Detail "$liteZip.sha256"
    }

    if ($script:failCount -gt 0) {
        Write-Host "FAILURES:"
        foreach ($failure in $script:failures) {
            Write-Host "  - $failure"
        }
    }
    $finalFailCount = $script:failCount
}
finally {
    if ($hadConfigEnv) {
        $env:WEIQI_CONFIG_DIR = $oldConfigEnv
    }
    else {
        Remove-Item Env:\WEIQI_CONFIG_DIR -ErrorAction SilentlyContinue
    }
    Remove-Item -LiteralPath $tempRoot -Recurse -Force -ErrorAction SilentlyContinue
}

Write-Host ""
Write-Host "DELIVERY"
$fullItem = Get-Item -LiteralPath $fullZip
Write-Host ("  full: {0}  bytes={1}  MiB={2:N2}  sha256={3}" -f $fullItem.Name, $fullItem.Length, ($fullItem.Length / 1MB), $fullHash)
if ($makeLiteZip) {
    $liteItem = Get-Item -LiteralPath $liteZip
    Write-Host ("  lite: {0}  bytes={1}  MiB={2:N2}  sha256={3}" -f $liteItem.Name, $liteItem.Length, ($liteItem.Length / 1MB), $liteHash)
}
Write-Host ""
Write-Host "RESULT pass=$($script:passCount) fail=$finalFailCount"
if ($finalFailCount -gt 0) {
    exit 1
}
exit 0
