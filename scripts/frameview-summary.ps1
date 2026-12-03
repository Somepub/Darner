<#
.SYNOPSIS
Summarises one NVIDIA FrameView per-frame CSV for displayed-frame pacing.

.DESCRIPTION
Uses MsBetweenDisplayChange (not MsBetweenPresents) for displayed-frame
timing. By default, it selects the darner.exe swap chain with the most rows.
FrameView's TimeInSeconds is measured from the start of its recording; use
-FromSeconds and -Seconds to trim a longer capture to the measured window.

This script reads the CSV and prints a summary. It does not modify the input.

.EXAMPLE
.\scripts\frameview-summary.ps1 -Csv .\FrameView_darner.exe_Log.csv

.EXAMPLE
# Skip a 30-second warmup in the FrameView recording, then summarize 180 s.
.\scripts\frameview-summary.ps1 -Csv .\FrameView_darner.exe_Log.csv -FromSeconds 30 -Seconds 180
#>
[CmdletBinding()]
param(
    [Parameter(Mandatory = $true)][string]$Csv,
    [string]$Process = 'darner.exe',
    [string]$SwapChainAddress,
    [ValidateRange(0, 1000000000)][double]$FromSeconds = 0,
    [ValidateRange(0, 1000000000)][double]$Seconds = 0
)

$culture = [Globalization.CultureInfo]::InvariantCulture
$rows = @(Import-Csv -LiteralPath $Csv)
if (-not $rows.Count) { throw "FrameView CSV has no rows: $Csv" }

$required = @('Application', 'SwapChainAddress', 'Dropped', 'TimeInSeconds', 'MsBetweenDisplayChange')
$headers = @($rows[0].PSObject.Properties.Name)
foreach ($name in $required) {
    if ($headers -notcontains $name) { throw "FrameView CSV is missing the '$name' column: $Csv" }
}

$forProcess = @($rows | Where-Object { $_.Application -ieq $Process })
if (-not $forProcess.Count) { throw "No FrameView rows for process '$Process' in $Csv" }
if ($SwapChainAddress) {
    $forSwapChain = @($forProcess | Where-Object { $_.SwapChainAddress -ieq $SwapChainAddress })
    if (-not $forSwapChain.Count) { throw "No FrameView rows for swap chain '$SwapChainAddress' and process '$Process'" }
} else {
    $mostUsed = $forProcess | Group-Object -Property SwapChainAddress | Sort-Object -Property Count -Descending | Select-Object -First 1
    $SwapChainAddress = [string]$mostUsed.Name
    $forSwapChain = @($forProcess | Where-Object { $_.SwapChainAddress -ieq $SwapChainAddress })
}

$endSeconds = if ($Seconds -gt 0) { $FromSeconds + $Seconds } else { [double]::PositiveInfinity }
$window = @(
    foreach ($row in $forSwapChain) {
        try { $time = [double]::Parse([string]$row.TimeInSeconds, $culture) } catch { continue }
        if ($time -lt $FromSeconds -or $time -ge $endSeconds) { continue }
        try { $dropped = [int]::Parse([string]$row.Dropped, $culture) } catch { continue }
        $ms = [double]::NaN
        [void][double]::TryParse([string]$row.MsBetweenDisplayChange,
            [Globalization.NumberStyles]::Float, $culture, [ref]$ms)
        [pscustomobject]@{ Dropped = $dropped; DisplayMs = $ms }
    }
)
if (-not $window.Count) { throw 'No FrameView rows fall inside the requested time window.' }

$droppedCount = @($window | Where-Object { $_.Dropped -eq 1 }).Count
$intervals = [double[]]@($window | Where-Object {
    $_.Dropped -eq 0 -and -not [double]::IsNaN($_.DisplayMs) -and -not [double]::IsInfinity($_.DisplayMs) -and $_.DisplayMs -gt 0
} | ForEach-Object { $_.DisplayMs } | Sort-Object)
if (-not $intervals.Count) { throw 'The selected rows contain no displayed-frame intervals.' }

function Get-Percentile([double[]]$Values, [double]$Fraction) {
    $index = [int]([math]::Ceiling($Values.Count * $Fraction) - 1)
    $index = [math]::Max(0, [math]::Min($Values.Count - 1, $index))
    return $Values[$index]
}

$sumMs = ($intervals | Measure-Object -Sum).Sum
$p50 = Get-Percentile $intervals 0.50
$p99 = Get-Percentile $intervals 0.99
$fps = 1000.0 * $intervals.Count / $sumMs
$dropPercent = 100.0 * $droppedCount / $window.Count

[pscustomobject]@{
    Process                  = $Process
    SwapChainAddress         = $SwapChainAddress
    FromSeconds              = $FromSeconds
    RequestedSeconds         = $Seconds
    Rows                     = $window.Count
    DroppedPresents          = $droppedCount
    DroppedPercent           = [math]::Round($dropPercent, 2)
    DisplayedIntervals       = $intervals.Count
    DisplayedSeconds         = [math]::Round($sumMs / 1000.0, 3)
    AverageDisplayedFps      = [math]::Round($fps, 2)
    MedianDisplayChangeMs    = [math]::Round($p50, 3)
    P99DisplayChangeMs       = [math]::Round($p99, 3)
    OnePercentLowDisplayedFps = [math]::Round(1000.0 / $p99, 2)
}
