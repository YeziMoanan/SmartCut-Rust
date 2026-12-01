#requires -Version 5.1
[CmdletBinding()]
param([switch]$PrepareOnly)

$ErrorActionPreference = 'Stop'
$desktop = Join-Path $PSScriptRoot 'SmartCut.Desktop.dll'
foreach ($name in @('SmartCut.Desktop.dll', 'SmartCut.Desktop.runtimeconfig.json', 'smartcut-cli.exe',
                     'Setup-SmartCut.ps1', 'environment-pins.json')) {
    if (-not [IO.File]::Exists((Join-Path $PSScriptRoot $name))) {
        throw "Missing $name. Extract the complete SmartCut Windows ZIP before launching."
    }
}
# Use a report unique to this invocation so another launch cannot replace it mid-read.
$report = Join-Path ([IO.Path]::GetTempPath()) ('smartcut-launch-' + [guid]::NewGuid().ToString('N') + '.json')
try {
    $setupArgs = @{ ReportPath = $report }
    if ($env:SMARTCUT_ENVIRONMENT_ROOT) { $setupArgs.Root = $env:SMARTCUT_ENVIRONMENT_ROOT }
    [Console]::OutputEncoding = [Text.UTF8Encoding]::new($false)
    $pathsJson = & (Join-Path $PSScriptRoot 'smartcut-cli.exe') get-tools --json
    if ($LASTEXITCODE -eq 0) {
        $saved = $pathsJson | ConvertFrom-Json
        if ($saved.ffmpeg) { $setupArgs.FfmpegPath = $saved.ffmpeg }
        if ($saved.ffprobe) { $setupArgs.FfprobePath = $saved.ffprobe }
    }
    & (Join-Path $PSScriptRoot 'Setup-SmartCut.ps1') @setupArgs
    if (-not [IO.File]::Exists($report)) { throw 'SmartCut environment setup did not finish.' }
    $ready = [IO.File]::ReadAllText($report) | ConvertFrom-Json
    $hostPath = [string]$ready.dotnet
    if (-not [IO.Path]::IsPathRooted($hostPath) -or -not [IO.File]::Exists($hostPath)) {
        throw 'The prepared .NET host could not be found.'
    }
    if (-not $PrepareOnly) {
        $start = New-Object Diagnostics.ProcessStartInfo
        $start.FileName = $hostPath
        $start.Arguments = '"' + $desktop + '"'
        $start.WorkingDirectory = $PSScriptRoot
        $start.UseShellExecute = $false
        $start.CreateNoWindow = $true
        $app = [Diagnostics.Process]::Start($start)
        $app.Dispose()
    }
} finally {
    if ([IO.File]::Exists($report)) { [IO.File]::Delete($report) }
}
