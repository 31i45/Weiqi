<#
.SYNOPSIS
    产出 Windows 安装器：从已组装的 full 目录打包成单文件 setup.exe，并做静默安装/卸载验收。

.DESCRIPTION
    前置：先运行 packaging/deliver-full.ps1（或至少 cargo build --release 并把
    weiqi.exe / weiqi-gui.exe 复制到 local-engine/weiqi-full-cpu）。

    1. 读取 workspace 版本，确认 full 目录内有 TUI/GUI 两个 exe 与 engines/manifest.json；
    2. 调用 makensis（NSIS 3）编译 packaging/installer.nsi，输出
       dist/weiqi-setup-windows-x64-v<version>.exe 与 .sha256；
    3. 静默安装到 target/installer-verify（/S /D=...，跳过快捷方式），验证两个 exe、
       engines/manifest.json、卸载器与 HKCU 卸载项；
    4. 运行安装后的 weiqi.exe version 与 engine setup --verify；
    5. 静默卸载并等待目录与注册表项消失。

    安装器为当前用户安装（无需管理员），未签名；签名需外部证书，见 README。

.EXAMPLE
    pwsh -NoProfile -File packaging/build-installer.ps1

.EXAMPLE
    pwsh -NoProfile -File packaging/build-installer.ps1 -SkipVerify
#>
[CmdletBinding()]
param(
    [string]$FullDir = "local-engine/weiqi-full-cpu",
    [string]$OutputDir = "dist",
    [switch]$SkipVerify
)

$ErrorActionPreference = "Stop"
$PSNativeCommandUseErrorActionPreference = $false

$script:passCount = 0
$script:failCount = 0
$script:failures = [System.Collections.Generic.List[string]]::new()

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

function Find-Makensis {
    $command = Get-Command makensis -ErrorAction SilentlyContinue
    if ($command) { return $command.Source }
    $candidates = @(
        "C:\Program Files (x86)\NSIS\makensis.exe",
        "C:\Program Files\NSIS\makensis.exe"
    )
    foreach ($candidate in $candidates) {
        if (Test-Path -LiteralPath $candidate -PathType Leaf) { return $candidate }
    }
    throw "makensis not found; install NSIS 3 (winget install NSIS.NSIS) or add it to PATH"
}

$repoRoot = Split-Path -Parent $PSScriptRoot
$full = Resolve-RepoPath -Path $FullDir -Root $repoRoot
$outDir = Resolve-RepoPath -Path $OutputDir -Root $repoRoot
$scriptPath = Join-Path $PSScriptRoot "installer.nsi"
$iconPath = Join-Path $repoRoot "crates/weiqi-gui/assets/weiqi.ico"

if (-not (Test-Path -LiteralPath $full -PathType Container)) {
    throw "full package directory not found: $full (run packaging/deliver-full.ps1 first)"
}
foreach ($name in @("weiqi.exe", "weiqi-gui.exe")) {
    if (-not (Test-Path -LiteralPath (Join-Path $full $name) -PathType Leaf)) {
        throw "missing $name under $full (run packaging/deliver-full.ps1 first)"
    }
}
if (-not (Test-Path -LiteralPath (Join-Path $full "engines/manifest.json") -PathType Leaf)) {
    throw "engines/manifest.json not found under $full"
}

$versionMatch = [regex]::Match(
    (Get-Content -LiteralPath (Join-Path $repoRoot "Cargo.toml") -Raw),
    '(?m)^version\s*=\s*"([^"]+)"'
)
if (-not $versionMatch.Success) {
    throw "workspace version not found in Cargo.toml"
}
$version = $versionMatch.Groups[1].Value

New-Item -ItemType Directory -Force -Path $outDir | Out-Null
$outExe = Join-Path $outDir ("weiqi-setup-windows-x64-v$version.exe")
$makensis = Find-Makensis

$iconArg = ""
if (Test-Path -LiteralPath $iconPath -PathType Leaf) { $iconArg = "/DICON_FILE=$iconPath" }

$arguments = @(
    "/DAPP_VERSION=$version",
    "/DSOURCE_DIR=$full",
    "/DOUT_FILE=$outExe"
)
if ($iconArg) { $arguments += $iconArg }
$arguments += $scriptPath

Write-Host ("[..] makensis: {0}" -f $makensis)
Write-Host ("[..] installer: {0}" -f $outExe)
& $makensis @arguments
if ($LASTEXITCODE -ne 0) {
    throw "makensis failed with exit code $LASTEXITCODE"
}
if (-not (Test-Path -LiteralPath $outExe -PathType Leaf)) {
    throw "installer was not produced: $outExe"
}

$hash = (Get-FileHash -Algorithm SHA256 -LiteralPath $outExe).Hash.ToLowerInvariant()
$name = Split-Path -Leaf $outExe
[System.IO.File]::WriteAllText("$outExe.sha256", "$hash  $name`n", [System.Text.UTF8Encoding]::new($false))
$item = Get-Item -LiteralPath $outExe
Write-Host ""
Write-Host "[OK] installer"
Write-Host ("  product:     {0}" -f $item.Name)
Write-Host ("  bytes:       {0}" -f $item.Length)
Write-Host ("  MiB:         {0:N2}" -f ($item.Length / 1MB))
Write-Host ("  sha256:      {0}" -f $hash)
Write-Host ("  sha256 file: {0}.sha256" -f $outExe)

if ($SkipVerify) {
    Write-Host "RESULT pass=$($script:passCount) fail=$($script:failCount) (verify skipped)"
    exit 0
}

# ---- 静默安装 / 卸载验收 ----
$installDir = Join-Path $repoRoot "target/installer-verify"
$configDir = Join-Path $repoRoot "target/installer-verify-config"
$hadConfigEnv = Test-Path Env:WEIQI_CONFIG_DIR
$oldConfigEnv = $env:WEIQI_CONFIG_DIR
$uninstallKey = "HKCU:\Software\Microsoft\Windows\CurrentVersion\Uninstall\Weiqi"

function Invoke-Quiet {
    param(
        [Parameter(Mandatory = $true)][string]$Exe,
        [string[]]$Arguments = @()
    )
    $result = Start-Process -FilePath $Exe -ArgumentList $Arguments -Wait -PassThru
    return $result.ExitCode
}

try {
    Write-Host ""
    Write-Host "[..] silent install -> $installDir"
    Remove-Item -LiteralPath $installDir -Recurse -Force -ErrorAction SilentlyContinue
    Remove-Item -LiteralPath $configDir -Recurse -Force -ErrorAction SilentlyContinue
    New-Item -ItemType Directory -Force -Path $configDir | Out-Null

    # /D 必须是最后一个参数且不加引号；这里路径无空格。
    $code = Invoke-Quiet -Exe $outExe -Arguments @("/S", "/D=$installDir")
    Write-Result -Name "silent install exits 0" -Ok ($code -eq 0) -Detail "exit=$code"

    foreach ($name in @("weiqi.exe", "weiqi-gui.exe", "uninstall.exe", "engines/manifest.json")) {
        $target = Join-Path $installDir $name
        Write-Result -Name "installed: $name" -Ok (Test-Path -LiteralPath $target -PathType Leaf) -Detail $target
    }

    $reg = Get-ItemProperty -Path $uninstallKey -ErrorAction SilentlyContinue
    $regOk = ($null -ne $reg) -and ($reg.DisplayVersion -eq $version) -and ($reg.DisplayName -like "*Weiqi*")
    Write-Result -Name "uninstall registry entry (HKCU, version $version)" -Ok $regOk `
        -Detail ("DisplayVersion={0} DisplayName={1}" -f $reg.DisplayVersion, $reg.DisplayName)

    $env:WEIQI_CONFIG_DIR = $configDir
    $versionOut = & (Join-Path $installDir "weiqi.exe") version 2>&1
    $versionCode = $LASTEXITCODE
    Write-Result -Name "installed weiqi version" -Ok ($versionCode -eq 0 -and ($versionOut -match "weiqi")) `
        -Detail ("exit={0} output={1}" -f $versionCode, ($versionOut -join " "))

    $verifyOut = & (Join-Path $installDir "weiqi.exe") engine setup --verify $installDir 2>&1
    $verifyCode = $LASTEXITCODE
    Write-Result -Name "installed engine setup --verify" -Ok ($verifyCode -eq 0) `
        -Detail ("exit={0} output={1}" -f $verifyCode, ($verifyOut -join " "))

    foreach ($name in @("weiqi.exe", "weiqi-gui.exe")) {
        $srcHash = (Get-FileHash -Algorithm SHA256 -LiteralPath (Join-Path $full $name)).Hash
        $dstHash = (Get-FileHash -Algorithm SHA256 -LiteralPath (Join-Path $installDir $name)).Hash
        Write-Result -Name "installed $name matches package hash" -Ok ($srcHash -eq $dstHash)
    }

    $guiOut = Join-Path $configDir "gui-version.out"
    $guiErr = "$guiOut.err"
    $guiProc = Start-Process -FilePath (Join-Path $installDir "weiqi-gui.exe") `
        -ArgumentList @("--version") -Wait -PassThru `
        -RedirectStandardOutput $guiOut -RedirectStandardError $guiErr
    $guiText = ""
    if (Test-Path -LiteralPath $guiOut) { $guiText += [System.IO.File]::ReadAllText($guiOut) }
    if (Test-Path -LiteralPath $guiErr) { $guiText += [System.IO.File]::ReadAllText($guiErr) }
    $expectedGui = "weiqi-gui $version (protocol 3)"
    Write-Result -Name "installed weiqi-gui --version" `
        -Ok ($guiProc.ExitCode -eq 0 -and $guiText.Contains($expectedGui)) `
        -Detail ("exit={0} output={1}" -f $guiProc.ExitCode, $guiText.Trim())

    Write-Host "[..] silent uninstall"
    $uninstaller = Join-Path $installDir "uninstall.exe"
    $code = Invoke-Quiet -Exe $uninstaller -Arguments @("/S")
    Write-Result -Name "silent uninstall exits 0" -Ok ($code -eq 0) -Detail "exit=$code"

    $deadline = (Get-Date).AddSeconds(30)
    while ((Test-Path -LiteralPath $installDir) -and (Get-Date) -lt $deadline) {
        Start-Sleep -Milliseconds 250
    }
    Write-Result -Name "install directory removed" -Ok (-not (Test-Path -LiteralPath $installDir)) -Detail $installDir
    Write-Result -Name "uninstall registry entry removed" -Ok ($null -eq (Get-ItemProperty -Path $uninstallKey -ErrorAction SilentlyContinue))
}
finally {
    if ($hadConfigEnv) { $env:WEIQI_CONFIG_DIR = $oldConfigEnv }
    else { Remove-Item Env:\WEIQI_CONFIG_DIR -ErrorAction SilentlyContinue }
    Remove-Item -LiteralPath $installDir -Recurse -Force -ErrorAction SilentlyContinue
    Remove-Item -LiteralPath $configDir -Recurse -Force -ErrorAction SilentlyContinue
}

if ($script:failCount -gt 0) {
    Write-Host "FAILURES:"
    foreach ($failure in $script:failures) { Write-Host "  - $failure" }
}
Write-Host ""
Write-Host "RESULT pass=$($script:passCount) fail=$($script:failCount)"
if ($script:failCount -gt 0) { exit 1 }
exit 0
