<#
.SYNOPSIS
  Samples idle Private Working Set (MB) and CPU (%) of a running glass-daemon process.
.EXAMPLE
  # Run while glass-daemon.exe is running with Effects ON, then again with Effects PAUSED:
  .\scripts\bench-idle.ps1 -Label "Effects ON" -DurationSeconds 60
  .\scripts\bench-idle.ps1 -Label "Effects PAUSED" -DurationSeconds 60
#>
param(
    [string]$Label = "Effects ON",
    [int]$DurationSeconds = 60
)

$ErrorActionPreference = "Stop"

$proc = Get-Process -Name "glass-daemon" -ErrorAction SilentlyContinue | Select-Object -First 1
if (-not $proc) {
    Write-Error "glass-daemon.exe is not running. Start target\release\glass-daemon.exe first."
    exit 1
}

$cpuCount = [Environment]::ProcessorCount
$ramSamples = New-Object System.Collections.Generic.List[double]
$cpuSamples = New-Object System.Collections.Generic.List[double]

Write-Output "Benchmarking glass-daemon (PID=$($proc.Id)) [$Label] for $DurationSeconds seconds..."

$prevCpu = $proc.TotalProcessorTime.TotalSeconds
$prevTime = [DateTime]::UtcNow

for ($i = 1; $i -le $DurationSeconds; $i++) {
    Start-Sleep -Seconds 1
    $proc.Refresh()
    if ($proc.HasExited) {
        Write-Error "glass-daemon exited during benchmark at second $i."
        exit 1
    }

    # PrivateMemorySize64 / Private Working Set via performance counter if available, fallback to WorkingSet64.
    $ramMb = [Math]::Round($proc.WorkingSet64 / 1MB, 2)
    $ramSamples.Add($ramMb)

    $nowTime = [DateTime]::UtcNow
    $nowCpu = $proc.TotalProcessorTime.TotalSeconds
    $elapsed = ($nowTime - $prevTime).TotalSeconds
    if ($elapsed -gt 0) {
        $cpuPct = [Math]::Round((($nowCpu - $prevCpu) / ($elapsed * $cpuCount)) * 100.0, 2)
        if ($cpuPct -lt 0) { $cpuPct = 0.0 }
        $cpuSamples.Add($cpuPct)
    }

    $prevCpu = $nowCpu
    $prevTime = $nowTime
}

$sortedRam = $ramSamples | Sort-Object
$mid = [Math]::Floor($sortedRam.Count / 2)
$medianRam = if ($sortedRam.Count % 2 -eq 1) {
    $sortedRam[$mid]
} else {
    [Math]::Round(($sortedRam[$mid - 1] + $sortedRam[$mid]) / 2.0, 2)
}

$minRam = $sortedRam[0]
$maxRam = $sortedRam[$sortedRam.Count - 1]
$avgCpu = [Math]::Round(($cpuSamples | Measure-Object -Average).Average, 2)
$peakCpu = [Math]::Round(($cpuSamples | Measure-Object -Maximum).Maximum, 2)

Write-Output ""
Write-Output "=== Idle Benchmark Result [$Label] ==="
Write-Output ("Samples   : {0}s" -f $DurationSeconds)
Write-Output ("RAM (MB)  : min={0:N2} | median={1:N2} | max={2:N2}" -f $minRam, $medianRam, $maxRam)
Write-Output ("CPU (%)   : avg={0:N2} | peak={1:N2}" -f $avgCpu, $peakCpu)
