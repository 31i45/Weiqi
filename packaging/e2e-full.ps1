<#
.SYNOPSIS
    weiqi-full-cpu 包的端到端冒烟测试。

.DESCRIPTION
    职责边界：本脚本只做已组装目录上的行为级端到端冒烟；打包/交付由
    packaging/assemble-full.ps1（组装）与 packaging/deliver-full.ps1（ZIP + 一致性检查）负责。
    若刚跑过 deliver-full.ps1，可用 -SkipBuild 直接复用已刷新的 exe，避免重复构建。

    默认先 `cargo build --release -p weiqi-client` 与 `-p weiqi-gui` 并把两个
    二进制复制进 full 包，然后在独立的临时配置目录（WEIQI_CONFIG_DIR）下依次验证：

      1. version 输出（TUI）
      2. weiqi-gui --version 输出（不启动窗口）
      3. version / local --list-opponents 启动耗时（含 sidecar 发现）
      4. engine setup --verify <FullDir>
      5. engine setup --from-dir <FullDir> 并生成 engines.json
      6. engine test --name katago-cpu（真实 GTP 握手 + genmove）
      7. library review <missing-id> 的可行动错误
      8. 非 TTY 的 local --select-opponent 拒绝

    完整人机终局无法在脚本中自动操作；该路径由 `cargo test -p weiqi-client` 覆盖，
    本脚本聚焦 full 包启动 / 发现 / 导入 / 错误路径。不影响用户真实配置目录。

.EXAMPLE
    pwsh -NoProfile -File packaging/e2e-full.ps1

.EXAMPLE
    pwsh -NoProfile -File packaging/e2e-full.ps1 -FullDir local-engine/weiqi-full-cpu -StartupRuns 5 -SkipBuild
#>
[CmdletBinding()]
param(
    [string]$FullDir = "local-engine/weiqi-full-cpu",
    [int]$StartupRuns = 3,
    [switch]$SkipBuild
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

# GUI 子系统的 exe 在 PowerShell 里 `&` 不会等待，必须重定向输出并等待进程退出。
function Invoke-CapturedRun {
    param(
        [Parameter(Mandatory = $true)][string]$Exe,
        [string[]]$Arguments = @()
    )
    $outFile = Join-Path ([System.IO.Path]::GetTempPath()) ("weiqi-run-" + [guid]::NewGuid().ToString("N") + ".out")
    $errFile = "$outFile.err"
    try {
        $process = Start-Process -FilePath (Resolve-Path -LiteralPath $Exe).Path `
            -ArgumentList $Arguments -NoNewWindow -Wait -PassThru `
            -RedirectStandardOutput $outFile -RedirectStandardError $errFile
        $text = ""
        if (Test-Path -LiteralPath $outFile) { $text = [System.IO.File]::ReadAllText($outFile) }
        if (Test-Path -LiteralPath $errFile) { $text += [System.IO.File]::ReadAllText($errFile) }
        return [pscustomobject]@{ ExitCode = [int]$process.ExitCode; Text = $text }
    }
    finally {
        Remove-Item -LiteralPath $outFile, $errFile -Force -ErrorAction SilentlyContinue
    }
}

$repoRoot = Split-Path -Parent $PSScriptRoot
$full = Resolve-RepoPath -Path $FullDir -Root $repoRoot
$exeName = if ($IsWindows -or $env:OS -eq "Windows_NT") { "weiqi.exe" } else { "weiqi" }
$guiExeName = if ($IsWindows -or $env:OS -eq "Windows_NT") { "weiqi-gui.exe" } else { "weiqi-gui" }
$exe = Join-Path $full $exeName
$guiExe = Join-Path $full $guiExeName
$builtExe = Join-Path $repoRoot (Join-Path "target/release" $exeName)
$builtGuiExe = Join-Path $repoRoot (Join-Path "target/release" $guiExeName)

if ($StartupRuns -lt 1) {
    throw "-StartupRuns must be >= 1"
}
if (-not (Test-Path -LiteralPath $full -PathType Container)) {
    throw "full package directory not found: $full"
}
if (-not (Test-Path -LiteralPath (Join-Path $full "engines/manifest.json") -PathType Leaf)) {
    throw "engines/manifest.json not found under $full"
}

$cargoToml = Join-Path $repoRoot "Cargo.toml"
$versionMatch = [regex]::Match((Get-Content -LiteralPath $cargoToml -Raw), '(?m)^version\s*=\s*"([^"]+)"')
if (-not $versionMatch.Success) {
    throw "workspace version not found in $cargoToml"
}
$version = $versionMatch.Groups[1].Value

function Invoke-CargoBuild {
    param([Parameter(Mandatory = $true)][string]$Package)
    Write-Host "[..] cargo build --release -p $Package"
    Push-Location -LiteralPath $repoRoot
    try {
        & cargo build --release -p $Package
        $code = $LASTEXITCODE
    }
    finally {
        Pop-Location
    }
    if ($code -ne 0) {
        Write-Host "[FAIL] cargo build -p $Package exited $code; aborting before touching the package"
        exit 1
    }
}

if (-not $SkipBuild) {
    Invoke-CargoBuild -Package "weiqi-client"
    if (-not (Test-Path -LiteralPath $builtExe -PathType Leaf)) {
        throw "build output not found: $builtExe"
    }
    Copy-Item -LiteralPath $builtExe -Destination $exe -Force
    Write-Host "copied $builtExe -> $exe"

    Invoke-CargoBuild -Package "weiqi-gui"
    if (-not (Test-Path -LiteralPath $builtGuiExe -PathType Leaf)) {
        throw "build output not found: $builtGuiExe"
    }
    Copy-Item -LiteralPath $builtGuiExe -Destination $guiExe -Force
    Write-Host "copied $builtGuiExe -> $guiExe"
}
if (-not (Test-Path -LiteralPath $exe -PathType Leaf)) {
    throw "weiqi binary not found in package: $exe (run without -SkipBuild)"
}
if (-not (Test-Path -LiteralPath $guiExe -PathType Leaf)) {
    throw "weiqi-gui binary not found in package: $guiExe (build with: cargo build --release -p weiqi-gui)"
}

$exeSize = (Get-Item -LiteralPath $exe).Length
Write-Host ("weiqi binary: {0} ({1} bytes, {2:N1} MiB)" -f $exe, $exeSize, ($exeSize / 1MB))
$guiExeSize = (Get-Item -LiteralPath $guiExe).Length
Write-Host ("weiqi-gui binary: {0} ({1} bytes, {2:N1} MiB)" -f $guiExe, $guiExeSize, ($guiExeSize / 1MB))

# 独立配置目录：不污染用户真实 WEIQI_CONFIG_DIR。
$tempConfig = Join-Path ([System.IO.Path]::GetTempPath()) ("weiqi-e2e-" + [guid]::NewGuid().ToString("N"))
New-Item -ItemType Directory -Path $tempConfig | Out-Null
$hadConfigEnv = Test-Path Env:WEIQI_CONFIG_DIR
$oldConfigEnv = $env:WEIQI_CONFIG_DIR
$env:WEIQI_CONFIG_DIR = $tempConfig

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
        [switch]$ExpectNonZero,
        [string[]]$ExpectMatch = @(),
        [switch]$EmptyStdin
    )
    $lines = [System.Collections.Generic.List[string]]::new()
    $exitCode = -1
    $started = $false
    $sw = [System.Diagnostics.Stopwatch]::StartNew()
    try {
        $global:LASTEXITCODE = 0
        if ($EmptyStdin) {
            # `$null |` 让子进程 stdin 成为（空）管道，从而模拟非 TTY。
            $null | & $Exe @Arguments 2>&1 | ForEach-Object { $lines.Add([string]$_) }
        }
        else {
            & $Exe @Arguments 2>&1 | ForEach-Object { $lines.Add([string]$_) }
        }
        $started = $true
        $exitCode = $LASTEXITCODE
        if ($null -eq $exitCode) { $exitCode = 0 }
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
    if ($ExpectNonZero) {
        if (-not $started) { $problems.Add("command failed to start") }
        elseif ($exitCode -eq 0) { $problems.Add("expected non-zero exit, got 0") }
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

function Measure-Startup {
    param(
        [Parameter(Mandatory = $true)][string]$Label,
        [Parameter(Mandatory = $true)][string]$Exe,
        [string[]]$Arguments = @(),
        [Parameter(Mandatory = $true)][int]$Runs
    )
    $times = [System.Collections.Generic.List[double]]::new()
    $failures = [System.Collections.Generic.List[string]]::new()
    $lastLines = [System.Collections.Generic.List[string]]::new()
    for ($i = 1; $i -le $Runs; $i++) {
        $lines = [System.Collections.Generic.List[string]]::new()
        $sw = [System.Diagnostics.Stopwatch]::StartNew()
        try {
            $global:LASTEXITCODE = 0
            & $Exe @Arguments 2>&1 | ForEach-Object { $lines.Add([string]$_) }
            $code = $LASTEXITCODE
            if ($null -eq $code) { $code = 0 }
            if ($code -ne 0) { $failures.Add("run $i exit=$code") }
        }
        catch {
            $failures.Add("run ${i} failed: $($_.Exception.Message)")
        }
        finally {
            $sw.Stop()
        }
        $times.Add($sw.Elapsed.TotalMilliseconds)
        $lastLines = $lines
    }
    $min = ($times | Measure-Object -Minimum).Minimum
    $max = ($times | Measure-Object -Maximum).Maximum
    $avg = ($times | Measure-Object -Average).Average
    $line = [string]::Format(
        [System.Globalization.CultureInfo]::InvariantCulture,
        "STARTUP $Label min={0:0.0}ms avg={1:0.0}ms max={2:0.0}ms",
        $min, $avg, $max
    )
    Write-Host $line
    return [pscustomobject]@{
        Min      = $min
        Avg      = $avg
        Max      = $max
        Failures = $failures
        LastText = ($lastLines -join "`n")
    }
}

$finalFailCount = 0
try {
    Write-Host ""
    Write-Host "package:    $full"
    Write-Host "binary:     $exe"
    Write-Host "gui binary: $guiExe"
    Write-Host "temp config: $tempConfig"
    Write-Host ""

    # 1. version
    Invoke-Checked -Name "weiqi version" -Exe $exe -Arguments @("version") -ExpectMatch @("weiqi") | Out-Null

    # 1b. GUI 版本冒烟：只解析参数并打印版本，不创建窗口。
    # GUI 子系统进程需要重定向输出后等待，`&` 在 PowerShell 7 下不保证等待。
    $expectedGuiVersion = "weiqi-gui $version (protocol 3)"
    $guiRun = Invoke-CapturedRun -Exe $guiExe -Arguments @("--version")
    $guiText = $guiRun.Text.Trim()
    Write-Result -Name "weiqi-gui --version (redirected)" `
        -Ok ($guiRun.ExitCode -eq 0 -and $guiText.Contains($expectedGuiVersion)) `
        -Detail ("exit={0} output='{1}'" -f $guiRun.ExitCode, $guiText)
    if ($guiText) { Write-Host ("  output: {0}" -f $guiText) }

    # 2. 启动耗时（含 exe 同目录 sidecar 发现与哈希校验）
    Write-Host ""
    Write-Host "measuring startup ($StartupRuns runs each)..."
    $versionTiming = Measure-Startup -Label "version" -Exe $exe -Arguments @("version") -Runs $StartupRuns
    Write-Result -Name "startup version exit codes" -Ok ($versionTiming.Failures.Count -eq 0) -Detail ($versionTiming.Failures -join "; ")

    $listTiming = Measure-Startup -Label "list-opponents" -Exe $exe -Arguments @("local", "--list-opponents") -Runs $StartupRuns
    $danPattern = '(?m)^dan_1d[ \t]+.*\bavailable\b'
    $listProblems = [System.Collections.Generic.List[string]]::new()
    foreach ($failure in $listTiming.Failures) { $listProblems.Add($failure) }
    if ($listTiming.LastText -notmatch '(?m)^dan_1d\b') {
        $listProblems.Add("dan_1d row missing from --list-opponents")
    }
    elseif ($listTiming.LastText -notmatch $danPattern) {
        $listProblems.Add("dan_1d row is not marked available (sidecar not discovered / hash mismatch)")
    }
    Write-Result -Name "startup list-opponents discovers bundled engine" -Ok ($listProblems.Count -eq 0) -Detail ($listProblems -join "; ")
    if ($listProblems.Count -gt 0 -or $listTiming.LastText -notmatch $danPattern) {
        foreach ($line in ($listTiming.LastText -split "`n")) {
            Write-Host "  $line"
        }
    }

    # 3. manifest 与全部哈希校验（不执行）
    Write-Host ""
    Invoke-Checked -Name "engine setup --verify" -Exe $exe -Arguments @("engine", "setup", "--verify", $full) -ExpectExit @(0) | Out-Null

    # 4. 导入到临时配置目录：校验 + 握手试走 + 写 engines.json
    Invoke-Checked -Name "engine setup --from-dir" -Exe $exe -Arguments @("engine", "setup", "--from-dir", $full) -ExpectExit @(0) | Out-Null
    $enginesJson = Join-Path $tempConfig "engines.json"
    Write-Result -Name "engines.json written to temp config" -Ok (Test-Path -LiteralPath $enginesJson -PathType Leaf) -Detail $enginesJson

    # 5. 真实 GTP 握手 + genmove（可能要几秒到几十秒）
    Write-Host ""
    Write-Host "running engine test (real GTP handshake + genmove, may take a while)..."
    Invoke-Checked -Name "engine test --name katago-cpu" -Exe $exe -Arguments @("engine", "test", "--name", "katago-cpu") -ExpectExit @(0) | Out-Null

    # 6. 错误路径：期望非零退出且给出可行动提示
    Write-Host ""
    Invoke-Checked -Name "library review missing-id (expected failure)" -Exe $exe -Arguments @("library", "review", "missing-id") -ExpectNonZero -ExpectMatch @("library list") | Out-Null

    # 7. 非 TTY 的预 TUI 选择器：stdin 为管道时应拒绝并提示
    Invoke-Checked -Name "local --select-opponent without TTY (expected failure)" -Exe $exe -Arguments @("local", "--select-opponent") -ExpectNonZero -EmptyStdin -ExpectMatch @("interactive|交互式终端") | Out-Null

    Write-Host ""
    Write-Host "NOTE: 完整人机终局由 cargo test -p weiqi-client 覆盖；本脚本聚焦 full 包启动/发现/导入/错误路径。"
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
    Remove-Item -LiteralPath $tempConfig -Recurse -Force -ErrorAction SilentlyContinue
}

Write-Host "RESULT pass=$($script:passCount) fail=$finalFailCount temp_config=$tempConfig"
if ($finalFailCount -gt 0) {
    exit 1
}
exit 0
