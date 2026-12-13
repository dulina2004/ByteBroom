[CmdletBinding()]
param(
    [ValidateRange(1, 10000000)] [int[]]$Files = @(10000),
    [ValidateRange(128, 65536)] [int]$Batch = 8192,
    [switch]$LocalAppData,
    [switch]$WarmTraversal
)
$ErrorActionPreference = 'Stop'
$root = Split-Path -Parent $PSScriptRoot
$manifest = Join-Path $root 'Cargo.toml'
$artifacts = cargo test --manifest-path $manifest --locked --release --no-run --message-format=json |
    ForEach-Object { ConvertFrom-Json -InputObject $_ } |
    Where-Object { $_.reason -eq 'compiler-artifact' -and $_.target.name -eq 'bytebroom' -and $_.profile.test -and $_.executable }
if ($LASTEXITCODE -or @($artifacts).Count -ne 1) { throw 'Unable to identify the release test binary.' }
$logs = Join-Path $root ('target\measure-' + [Guid]::NewGuid().ToString('N'))
[void][IO.Directory]::CreateDirectory($logs)
$old = @{}
foreach ($key in 'BYTEBROOM_LOCAL','BYTEBROOM_RAW','BYTEBROOM_FILES','BYTEBROOM_BATCH','TMP','TEMP') {
    $old[$key] = [Environment]::GetEnvironmentVariable($key)
}
try {
    $env:TMP = $logs
    $env:TEMP = $logs
    $env:BYTEBROOM_LOCAL = if ($LocalAppData) { '1' } else { $null }
    $env:BYTEBROOM_RAW = if ($WarmTraversal) { '1' } else { $null }
    $env:BYTEBROOM_BATCH = "$Batch"
    foreach ($size in $Files) {
        $env:BYTEBROOM_FILES = "$size"
        $trace = Join-Path $logs "$size.err"
        $process = Start-Process -FilePath $artifacts.executable -WorkingDirectory $root -WindowStyle Hidden -PassThru -ArgumentList @(
            'benchmark_inventory', '--ignored', '--nocapture'
        ) -RedirectStandardOutput (Join-Path $logs "$size.out") -RedirectStandardError $trace
        $peak = 0L
        $cpu = 0.0
        $handles = 0
        while (!$process.HasExited) {
            $peak = [Math]::Max($peak, $process.PeakWorkingSet64)
            $handles = [Math]::Max($handles, $process.HandleCount)
            $cpu = $process.TotalProcessorTime.TotalSeconds
            Start-Sleep -Milliseconds 100
            $process.Refresh()
        }
        Get-Content -LiteralPath $trace
        if ($process.ExitCode -ne 0) { throw "Benchmark failed. See $logs" }
        [pscustomobject]@{
            FilesOrCancelThreshold = $size
            Batch = $Batch
            PeakWorkingSetBytes = $peak
            PeakSampledHandles = $handles
            ProcessCpuSecondsIncludingFixture = $cpu
            Trace = $trace
        }
    }
} finally {
    foreach ($key in $old.Keys) {
        [Environment]::SetEnvironmentVariable($key, $old[$key])
    }
}
