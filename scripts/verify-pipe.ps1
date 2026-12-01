param([string]$Cli = '.\target\debug\smartcut-cli.exe')
$ErrorActionPreference = 'Stop'
$requestId = [guid]::NewGuid().ToString('N')
$name = "smartcut-$requestId"
$pipe = [IO.Pipes.NamedPipeServerStream]::new($name, 'InOut', 1, 'Byte',
    [IO.Pipes.PipeOptions]::Asynchronous -bor [IO.Pipes.PipeOptions]::CurrentUserOnly)
$psi = [Diagnostics.ProcessStartInfo]::new((Resolve-Path -LiteralPath $Cli))
$psi.UseShellExecute = $false
$psi.CreateNoWindow = $true
$psi.RedirectStandardOutput = $true
$psi.RedirectStandardError = $true
$state = Join-Path ([IO.Path]::GetTempPath()) "smartcut-$requestId.db"
$psi.Environment['SMARTCUT_DATABASE'] = $state
foreach ($arg in @('pipe','--name',$name)) { $psi.ArgumentList.Add($arg) }
try {
    $process = [Diagnostics.Process]::Start($psi)
    if (!$pipe.WaitForConnectionAsync().Wait(8000)) { throw 'Pipe connection timed out' }
    $utf8 = [Text.UTF8Encoding]::new($false)
    $writer = [IO.StreamWriter]::new($pipe,$utf8,4096,$true)
    $reader = [IO.StreamReader]::new($pipe,$utf8,$false,4096,$true)
    $writer.WriteLine((@{schema=1;requestId=$requestId;method='list-jobs';params=@{}} | ConvertTo-Json -Compress))
    $writer.Flush()
    $reply = $reader.ReadLine() | ConvertFrom-Json
    if ($reply.schema -ne 1 -or $reply.requestId -ne $requestId) { throw 'Protocol handshake failed' }
    if (!$process.WaitForExit(10000)) { throw 'Worker did not exit' }
    $result = $process.StandardOutput.ReadToEnd() | ConvertFrom-Json
    if ($process.ExitCode -ne 0 -or !$result.ok -or $result.jobs.Count -ne 0) { throw 'Unexpected list-jobs result' }
    Write-Output 'Pipe handshake and isolated store query passed.'
} finally {
    $pipe.Dispose()
    if ($process -and !$process.HasExited) { $process.Kill($true); $process.WaitForExit() }
    if ($process) { $process.Dispose() }
    foreach ($suffix in @('','-wal','-shm')) {
        $file = $state + $suffix
        if ([IO.File]::Exists($file)) { [IO.File]::Delete($file) }
    }
}

