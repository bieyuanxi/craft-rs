# Craft-rs Windows 性能基准脚本（release 构建 + headless 10k/100k + 可选 300k/500k + GUI 采样）。
#
# 用法：
#   powershell -ExecutionPolicy Bypass -File scripts/perf_bench.ps1
#   powershell -ExecutionPolicy Bypass -File scripts/perf_bench.ps1 -Ticks 400 -SkipBuild
#   powershell -ExecutionPolicy Bypass -File scripts/perf_bench.ps1 -SkipGui
#   powershell -ExecutionPolicy Bypass -File scripts/perf_bench.ps1 -SkipBuild -SkipGui -HighScales
#   powershell -ExecutionPolicy Bypass -File scripts/perf_bench.ps1 -SkipBuild -SkipGui -VerifyHash
#
# 输出：
#   target/perf-bench/10k.json / 100k.json      headless 原始报告（含 tick_ms/stage_ms/state_hash/rss_kb）
#   target/perf-bench/300k.json / 500k.json     高量级基准报告（-HighScales 时生成）
#   target/perf-bench/gui_default_perf.log      默认远景 GUI 采样日志（可选）
#   target/perf-bench/gui_closeup_perf.log      固定近景 GUI 采样日志（可选）
#   target/perf-bench/summary.json              汇总报告（含阈值校验结果）
param(
    [int]$Ticks = 200,
    [string]$OutDir = "",
    [switch]$SkipBuild,
    [switch]$SkipGui,
    [switch]$HighScales,
    [switch]$VerifyHash,
    [int]$GuiFrames = 360,
    [double]$Max10kAvgMs = 8.0,
    [double]$Max100kAvgMs = 40.0,
    [double]$Max100kP95Ms = 55.0,
    [double]$MaxGuiPackMs = 50.0,
    [double]$MaxGuiCloseupPackMs = 30.0,
    [double]$MinGuiFps = 20.0
)

$ErrorActionPreference = "Stop"
$root = Split-Path -Parent $PSScriptRoot
if ([string]::IsNullOrWhiteSpace($OutDir)) {
    $OutDir = Join-Path $root "target/perf-bench"
}
if (-not [System.IO.Path]::IsPathRooted($OutDir)) {
    $OutDir = Join-Path $root $OutDir
}
New-Item -ItemType Directory -Force -Path $OutDir | Out-Null

$toolsExe = Join-Path $root "target/release/craft-tools.exe"
$guiExe = Join-Path $root "target/release/craft-app.exe"
if (-not $SkipBuild) {
    Push-Location $root
    try {
        Write-Host "[perf] cargo build --release --offline --bin craft-tools"
        & cargo build --release --offline --bin craft-tools
        if ($LASTEXITCODE -ne 0) {
            throw "release 构建失败（craft-tools）"
        }
        if (-not $SkipGui) {
            Write-Host "[perf] cargo build --release --offline --bin craft-app"
            & cargo build --release --offline --bin craft-app
            if ($LASTEXITCODE -ne 0) {
                throw "release 构建失败（craft-app）"
            }
        }
    } finally {
        Pop-Location
    }
}
if (-not (Test-Path $toolsExe)) {
    throw "未找到 release 无头工具可执行文件：$toolsExe（请先运行 cargo build --release --offline --bin craft-tools）"
}
if (-not $SkipGui -and -not (Test-Path $guiExe)) {
    throw "未找到 release GUI 可执行文件：$guiExe（请先运行 cargo build --release --offline --bin craft-app）"
}

function Invoke-HeadlessBench {
    param([string]$Label, [string]$SceneRel)
    $scene = Join-Path $root $SceneRel
    $reportPath = Join-Path $OutDir "$Label.json"
    Write-Host "[perf] headless $Label ticks=$Ticks"
    & $toolsExe --headless --scene $scene --ticks $Ticks --report $reportPath | Out-Null
    if ($LASTEXITCODE -ne 0) {
        throw "headless 基准失败：$Label"
    }
    $j = Get-Content $reportPath -Raw -Encoding UTF8 | ConvertFrom-Json
    if ($VerifyHash) {
        $hash = $j.state_hash
        Write-Host "[perf] verify $Label expect-hash $hash"
        & $toolsExe --headless --scene $scene --ticks $Ticks --expect-hash $hash | Out-Null
        if ($LASTEXITCODE -ne 0) {
            throw "重复运行 state_hash 不一致：$Label"
        }
    }
    return [ordered]@{
        scene = $j.scene
        ticks = $j.ticks_run
        build_ms = $j.build_ms
        wall_ms = $j.wall_ms
        tick_avg_ms = $j.tick_ms.avg
        tick_p50_ms = $j.tick_ms.p50
        tick_p95_ms = $j.tick_ms.p95
        tick_p99_ms = $j.tick_ms.p99
        tick_max_ms = $j.tick_ms.max
        stage_ms = $j.stage_ms
        rss_kb = $j.rss_kb
        state_hash = $j.state_hash
        alive_units = $j.alive_units
        ai_max_ms = $j.ai_max_ms
    }
}

function Invoke-GuiPerf {
    param([string]$Label, [string]$SceneRel, [hashtable]$CameraEnv = @{})
    $scene = Join-Path $root $SceneRel
    $shot = Join-Path $OutDir "gui_${Label}.png"
    $log = Join-Path $OutDir "gui_${Label}_perf.log"
    Remove-Item $shot, $log -ErrorAction SilentlyContinue
    $envKeys = @(
        "CRAFT_PERF_LOG", "CRAFT_SCREENSHOT", "CRAFT_SCREENSHOT_FRAME", "CRAFT_SCREENSHOT_MIN_SECONDS",
        "CRAFT_CAM_FOCUS_X", "CRAFT_CAM_FOCUS_Y", "CRAFT_CAM_FOCUS_Z",
        "CRAFT_CAM_YAW", "CRAFT_CAM_PITCH", "CRAFT_CAM_DIST"
    )
    $saved = @{}
    foreach ($key in $envKeys) {
        $saved[$key] = [System.Environment]::GetEnvironmentVariable($key, "Process")
    }
    try {
        foreach ($key in $envKeys) {
            Remove-Item "Env:$key" -ErrorAction SilentlyContinue
        }
        $env:CRAFT_PERF_LOG = "1"
        $env:CRAFT_SCREENSHOT = $shot
        $env:CRAFT_SCREENSHOT_FRAME = "$GuiFrames"
        # 保证至少运行 2.5 秒（perf_log 每 2 秒输出一次），避免高帧率下按帧数过早退出无采样。
        $env:CRAFT_SCREENSHOT_MIN_SECONDS = "2.5"
        foreach ($k in $CameraEnv.Keys) {
            Set-Item -Path "Env:$k" -Value ([string]$CameraEnv[$k])
        }
        Write-Host "[perf] GUI 采样 $Label alpha_100k frames=$GuiFrames min_seconds=2.5（CRAFT_PERF_LOG=1）"
        $p = Start-Process -FilePath $guiExe -ArgumentList @("--scene", $scene) `
            -RedirectStandardError $log -PassThru -NoNewWindow
        if (-not $p.WaitForExit(120000)) {
            try { $p.Kill() } catch {}
        }
    } finally {
        foreach ($key in $envKeys) {
            if ($null -eq $saved[$key]) {
                Remove-Item "Env:$key" -ErrorAction SilentlyContinue
            } else {
                Set-Item -Path "Env:$key" -Value $saved[$key]
            }
        }
    }
    if (-not (Test-Path $log)) { return $null }
    $samples = @()
    foreach ($line in Get-Content $log -Encoding UTF8) {
        if ($line -match '^\[perf\]\s+fps=([\d.]+)\s+units=(\d+)\s+inst=(\d+)\s+lod=\[([^\]]*)\]\s+sim_ms=([\d.]+)\s+pack_ms=([\d.]+)\s+tick=(\d+)') {
            $lod = @($Matches[4] -split ',' | ForEach-Object { [int]$_.Trim() })
            $samples += [ordered]@{
                fps = [double]$Matches[1]
                units = [int]$Matches[2]
                instances = [int]$Matches[3]
                lod = $lod
                sim_ms = [double]$Matches[5]
                pack_ms = [double]$Matches[6]
                tick = [int]$Matches[7]
            }
        }
    }
    if ($samples.Count -eq 0) { return $null }
    # 取最后一条稳定采样作为代表值，同时保留全部采样。
    $last = $samples[-1]
    return [ordered]@{
        view = $Label
        frames = $GuiFrames
        fps = $last.fps
        sim_ms = $last.sim_ms
        pack_ms = $last.pack_ms
        instances = $last.instances
        units = $last.units
        lod = $last.lod
        samples = $samples
    }
}

$report10k = Invoke-HeadlessBench -Label "10k" -SceneRel "scenes/alpha_10k.ron"
$report100k = Invoke-HeadlessBench -Label "100k" -SceneRel "scenes/alpha_100k.ron"
$report300k = $null
$report500k = $null
if ($HighScales) {
    $report300k = Invoke-HeadlessBench -Label "300k" -SceneRel "scenes/alpha_300k.ron"
    $report500k = Invoke-HeadlessBench -Label "500k" -SceneRel "scenes/alpha_500k.ron"
}
$gui = $null
$guiCloseup = $null
if (-not $SkipGui) {
    $gui = Invoke-GuiPerf -Label "default" -SceneRel "scenes/alpha_100k.ron"
    # 固定近景机位：聚焦蓝方主战线（x=256,z=110），俯角 0.45、视距 70、朝向 +Z。
    # 覆盖 ~20 万级实例与 LOD0/L1/L2 混合的密集会战负载，用于防止实例打包回退。
    $closeupCam = @{
        CRAFT_CAM_FOCUS_X = "256"
        CRAFT_CAM_FOCUS_Z = "110"
        CRAFT_CAM_YAW = "3.14159265"
        CRAFT_CAM_PITCH = "0.45"
        CRAFT_CAM_DIST = "70"
    }
    $guiCloseup = Invoke-GuiPerf -Label "closeup" -SceneRel "scenes/alpha_100k.ron" -CameraEnv $closeupCam
}

$failures = @()
if ($report10k.tick_avg_ms -gt $Max10kAvgMs) {
    $failures += ("10k tick_avg_ms={0:N2} 超过阈值 {1:N2}" -f $report10k.tick_avg_ms, $Max10kAvgMs)
}
if ($report100k.tick_avg_ms -gt $Max100kAvgMs) {
    $failures += ("100k tick_avg_ms={0:N2} 超过阈值 {1:N2}" -f $report100k.tick_avg_ms, $Max100kAvgMs)
}
if ($report100k.tick_p95_ms -gt $Max100kP95Ms) {
    $failures += ("100k tick_p95_ms={0:N2} 超过阈值 {1:N2}" -f $report100k.tick_p95_ms, $Max100kP95Ms)
}
if ($null -ne $gui) {
    if ($gui.pack_ms -gt $MaxGuiPackMs) {
        $failures += ("GUI default pack_ms={0:N2} 超过阈值 {1:N2}" -f $gui.pack_ms, $MaxGuiPackMs)
    }
    if ($gui.fps -lt $MinGuiFps) {
        $failures += ("GUI default fps={0:N1} 低于阈值 {1:N1}" -f $gui.fps, $MinGuiFps)
    }
} elseif (-not $SkipGui) {
    $failures += "GUI default 未采集到 [perf] 日志（请检查显示环境，或显式使用 -SkipGui）"
}
if ($null -ne $guiCloseup) {
    if ($guiCloseup.pack_ms -gt $MaxGuiCloseupPackMs) {
        $failures += ("GUI closeup pack_ms={0:N2} 超过阈值 {1:N2}" -f $guiCloseup.pack_ms, $MaxGuiCloseupPackMs)
    }
    if ($guiCloseup.fps -lt $MinGuiFps) {
        $failures += ("GUI closeup fps={0:N1} 低于阈值 {1:N1}" -f $guiCloseup.fps, $MinGuiFps)
    }
} elseif (-not $SkipGui) {
    $failures += "GUI closeup 未采集到 [perf] 日志（请检查显示环境，或显式使用 -SkipGui）"
}

$scenes = [ordered]@{
    "10k" = $report10k
    "100k" = $report100k
}
if ($HighScales) {
    $scenes["300k"] = $report300k
    $scenes["500k"] = $report500k
}
$summary = [ordered]@{
    timestamp = (Get-Date).ToString("o")
    platform = [System.Environment]::OSVersion.VersionString
    machine = $env:COMPUTERNAME
    profile = "release"
    ticks = $Ticks
    binary = $toolsExe
    gui_binary = $guiExe
    scenes = $scenes
    gui = $gui
    gui_closeup = $guiCloseup
    thresholds = [ordered]@{
        max_10k_avg_ms = $Max10kAvgMs
        max_100k_avg_ms = $Max100kAvgMs
        max_100k_p95_ms = $Max100kP95Ms
        max_gui_pack_ms = $MaxGuiPackMs
        max_gui_closeup_pack_ms = $MaxGuiCloseupPackMs
        min_gui_fps = $MinGuiFps
    }
    passed = ($failures.Count -eq 0)
    failures = $failures
}
$summaryPath = Join-Path $OutDir "summary.json"
$summary | ConvertTo-Json -Depth 8 | Set-Content -Encoding utf8 $summaryPath

Write-Host ("[perf] 10k  avg={0:N2}ms p95={1:N2}ms max={2:N2}ms rss={3}KB hash={4}" -f `
    $report10k.tick_avg_ms, $report10k.tick_p95_ms, $report10k.tick_max_ms, $report10k.rss_kb, $report10k.state_hash)
Write-Host ("[perf] 100k avg={0:N2}ms p95={1:N2}ms max={2:N2}ms rss={3}KB hash={4}" -f `
    $report100k.tick_avg_ms, $report100k.tick_p95_ms, $report100k.tick_max_ms, $report100k.rss_kb, $report100k.state_hash)
if ($HighScales) {
    Write-Host ("[perf] 300k avg={0:N2}ms p95={1:N2}ms max={2:N2}ms rss={3}KB hash={4}" -f `
        $report300k.tick_avg_ms, $report300k.tick_p95_ms, $report300k.tick_max_ms, $report300k.rss_kb, $report300k.state_hash)
    Write-Host ("[perf] 500k avg={0:N2}ms p95={1:N2}ms max={2:N2}ms rss={3}KB hash={4}" -f `
        $report500k.tick_avg_ms, $report500k.tick_p95_ms, $report500k.tick_max_ms, $report500k.rss_kb, $report500k.state_hash)
}
if ($null -ne $gui) {
    Write-Host ("[perf] GUI default fps={0:N1} sim_ms={1:N2} pack_ms={2:N2} inst={3} samples={4}" -f `
        $gui.fps, $gui.sim_ms, $gui.pack_ms, $gui.instances, $gui.samples.Count)
} else {
    Write-Host "[perf] GUI default 未采集到 [perf] 日志（可检查显示环境或使用 -SkipGui）"
}
if ($null -ne $guiCloseup) {
    Write-Host ("[perf] GUI closeup fps={0:N1} sim_ms={1:N2} pack_ms={2:N2} inst={3} samples={4}" -f `
        $guiCloseup.fps, $guiCloseup.sim_ms, $guiCloseup.pack_ms, $guiCloseup.instances, $guiCloseup.samples.Count)
} else {
    Write-Host "[perf] GUI closeup 未采集到 [perf] 日志（可检查显示环境或使用 -SkipGui）"
}
Write-Host "[perf] 汇总：$summaryPath"
if ($failures.Count -gt 0) {
    foreach ($f in $failures) {
        Write-Host "[perf][FAIL] $f"
    }
    exit 1
}
Write-Host "[perf][PASS] 性能烟测通过"
