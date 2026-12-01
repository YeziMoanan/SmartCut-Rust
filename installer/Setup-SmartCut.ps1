#requires -Version 5.1
[CmdletBinding()]
param(
    [string]$Root = (Join-Path $env:LOCALAPPDATA 'SmartCut-Rust\environment'),
    [string]$FfmpegPath, [string]$FfprobePath, [string]$ReportPath,
    [switch]$PrivateTools, [string]$ArchiveDirectory
)
$ErrorActionPreference = 'Stop'
Set-StrictMode -Version 3
$utf8 = [Text.UTF8Encoding]::new($false)
[Console]::OutputEncoding = $utf8
Add-Type -AssemblyName System.IO.Compression

function Assert-PlainPath([string]$path) {
    for ($p = $path; $p; $p = [IO.Path]::GetDirectoryName($p)) {
        $entry = Get-Item -LiteralPath $p -Force -ErrorAction SilentlyContinue
        if ($entry -and ($entry.Attributes -band [IO.FileAttributes]::ReparsePoint)) { throw "请使用普通目录或文件，路径中含有链接：$p" }
    }
}

function Path-ForTool([string]$candidate) {
    if (-not $candidate) { return }
    if ([IO.Path]::IsPathRooted($candidate)) {
        if ([IO.File]::Exists($candidate) -and [IO.Path]::GetExtension($candidate) -ieq '.exe') { return [IO.Path]::GetFullPath($candidate) }
    } else {
        $app = Get-Command -Name ([Management.Automation.WildcardPattern]::Escape($candidate)) -CommandType Application -ErrorAction SilentlyContinue | Select-Object -First 1
        if ($app -and [IO.Path]::GetExtension($app.Source) -ieq '.exe') { return $app.Source }
    }
}

function Probe([string]$exe, [string]$arguments) {
    $info = [Diagnostics.ProcessStartInfo]::new($exe, $arguments)
    $info.UseShellExecute = $false
    $info.CreateNoWindow = $true
    $info.RedirectStandardOutput = $true
    $info.RedirectStandardError = $true
    $proc = [Diagnostics.Process]::new()
    $proc.StartInfo = $info
    try {
        $null = $proc.Start()
        $stdout = $proc.StandardOutput.ReadToEndAsync()
        $stderr = $proc.StandardError.ReadToEndAsync()
        if (-not $proc.WaitForExit(15000)) { $proc.Kill(); return }
        if ($proc.ExitCode -eq 0) { return $stdout.GetAwaiter().GetResult() }
    } finally { $proc.Dispose() }
}

function Has-DesktopRuntime([string]$exe) {
    # The desktop application and distributed native binaries target x64.
    $file = [IO.File]::OpenRead($exe)
    try {
        $reader = [IO.BinaryReader]::new($file)
        $file.Position = 60
        $file.Position = $reader.ReadInt32()
        if ($reader.ReadUInt32() -ne 17744 -or $reader.ReadUInt16() -ne 0x8664) { return $false }
    } finally { $file.Dispose() }
    $runtimes = Probe $exe '--list-runtimes'
    foreach ($entry in @(@('Microsoft.NETCore.App', 'coreclr.dll'), @('Microsoft.WindowsDesktop.App','PresentationFramework.dll'))) {
        $valid = $false
        foreach ($line in ($runtimes -split '\r?\n')) {
            if ($line -match ('^' + [regex]::Escape($entry[0]) + ' (10\.0\.\d+) \[(.+)\]\s*$')) {
                $valid = [IO.File]::Exists([IO.Path]::Combine($Matches[2], $Matches[1], $entry[1]))
                if ($valid) { break }
            }
        }
        if (-not $valid) { return $false }
    }
    return $true
}

function Find-Tool([string]$kind, [string[]]$candidates) {
    foreach ($candidate in ($candidates | Select-Object -Unique)) {
        try {
            if ($candidate -and [IO.Directory]::Exists($candidate)) { $candidate = [IO.Path]::Combine($candidate, "$kind.exe") }
            $exe = Path-ForTool $candidate
            if (-not $exe) { continue }
            if ($kind -eq 'dotnet') {
                if (Has-DesktopRuntime $exe) { return $exe }
                continue
            }
            $version = Probe $exe '-version'
            if ($version -notmatch ('^' + $kind + ' version ')) { continue }
            if ($kind -eq 'ffmpeg') {
                $encoders = Probe $exe '-hide_banner -encoders'
                if (($encoders -notmatch '(?m)^\s*V\S{5}\s+libx264\s') -or ($encoders -notmatch '(?m)^\s*A\S{5}\s+aac\s')) { continue }
            }
            return $exe
        } catch { continue }
    }
}

function Get-Zip([pscustomobject]$pin) {
    $zipPath = Join-Path $stage $pin.file
    if ($ArchiveDirectory) {
        $zipPath = Join-Path $ArchiveDirectory $pin.file
        if (-not [IO.File]::Exists($zipPath)) { throw "找不到离线包：$zipPath" }
    } else {
        [Console]::WriteLine("正在下载 $($pin.file)（$([math]::Round($pin.bytes / 1MB)) MiB）")
        $request = [Net.HttpWebRequest]::Create($pin.url)
        $request.UserAgent = 'SmartCut-Environment/1.0'
        $request.Timeout = 60000
        $request.ReadWriteTimeout = 60000
        $response = $request.GetResponse()
        try {
            if ($response.ResponseUri.Scheme -ne 'https') { throw '下载地址必须使用 HTTPS。' }
            $inputStream = $response.GetResponseStream()
            $file = [IO.File]::Open($zipPath, 'CreateNew', 'Write', 'None')
            try {
                $buffer = [byte[]]::new(128KB)
                $written = 0L
                $nextReport = 16MB
                while (($count = $inputStream.Read($buffer, 0, $buffer.Length)) -gt 0) {
                    $written += $count
                    if ($written -gt $pin.bytes) { throw "下载大小超过发行清单：$($pin.file)" }
                    $file.Write($buffer, 0, $count)
                    if ($written -ge $nextReport) {
                        [Console]::WriteLine("  $($pin.file) $([int]($written * 100 / $pin.bytes))%")
                        $nextReport += 16MB
                    }
                }
            } finally { $file.Dispose(); $inputStream.Dispose() }
        } finally { $response.Dispose() }
    }
    [Console]::WriteLine("正在校验 $($pin.file)")
    $file = [IO.File]::Open($zipPath, 'Open', 'Read', 'Read')
    try {
        $hash = if ($pin.algorithm -eq 'SHA512') { [Security.Cryptography.SHA512]::Create() } else { [Security.Cryptography.SHA256]::Create() }
        try {
            if (($file.Length -ne $pin.bytes) -or ([BitConverter]::ToString($hash.ComputeHash($file)).Replace('-', '') -ne $pin.hash)) {
                throw "大小或 $($pin.algorithm) 不匹配：$($pin.file)。请重新下载完整文件。"
            }
        } finally { $hash.Dispose() }
        $file.Position = 0
        return [IO.Compression.ZipArchive]::new($file, 'Read', $false)
    } catch { $file.Dispose(); throw }
}

function Expand-Pin([pscustomobject]$pin, [string]$destination, [string]$mediaPrefix) {
    $zip = Get-Zip $pin
    try {
        foreach ($member in $zip.Entries) {
            $name = $member.FullName.Replace('\','/')
            if ($name.EndsWith('/')) { continue }
            if ($mediaPrefix) {
                if (-not $name.StartsWith($mediaPrefix, [StringComparison]::Ordinal)) { continue }
                $name = $name.Substring($mediaPrefix.Length)
                if ($name -cnotin @('bin/ffmpeg.exe', 'bin/ffprobe.exe', 'LICENSE', 'README.txt')) { continue }
            }
            foreach ($part in $name.Split('/')) {
                if (-not $part -or $part.IndexOfAny([IO.Path]::GetInvalidFileNameChars()) -ge 0 -or $part -match '[. ]$|^(CON|PRN|AUX|NUL|COM[1-9]|LPT[1-9])([.]|$)') { throw "无效压缩包路径：$name" }
            }
            $target = [IO.Path]::GetFullPath([IO.Path]::Combine($destination, $name))
            if (-not $target.StartsWith($destination + '\',[StringComparison]::OrdinalIgnoreCase)) { throw "无效压缩包路径：$name" }
            $null = [IO.Directory]::CreateDirectory([IO.Path]::GetDirectoryName($target))
            $inputStream = $member.Open()
            try {
                $outputStream = [IO.File]::Open($target,'CreateNew','Write','None')
                try { $inputStream.CopyTo($outputStream) } finally { $outputStream.Dispose() }
            } finally { $inputStream.Dispose() }
        }
    } finally { $zip.Dispose() }
}

function Write-Report([string]$path, [string]$json) {
    Assert-PlainPath $path
    $null = [IO.Directory]::CreateDirectory([IO.Path]::GetDirectoryName($path))
    $temporary = "$path.$([guid]::NewGuid().ToString('N')).tmp"
    try {
        [IO.File]::WriteAllText($temporary, $json, $utf8)
        if ([IO.File]::Exists($path)) {
            [IO.File]::Replace($temporary,$path,[Management.Automation.Language.NullString]::Value)
        } else { [IO.File]::Move($temporary,$path) }
    } finally { if ([IO.File]::Exists($temporary)) { [IO.File]::Delete($temporary) } }
}

function Remove-Stage([string]$path) {
    $item = [IO.DirectoryInfo]::new([IO.Path]::GetFullPath($path))
    if ($item.Name -notmatch '^\.setup-[a-f0-9]{32}$' -or $item.Parent.FullName -ine $Root -or -not $item.Exists) { return }
    Assert-PlainPath $item.FullName
    # A private marker distinguishes an interrupted extraction from the user's folders.
    $marker = Join-Path $item.FullName 'smartcut-stage'
    Assert-PlainPath $marker
    if (-not [IO.File]::Exists($marker) -or [IO.File]::ReadAllText($marker) -cne $item.Name) { return }
    $dirs = [Collections.Generic.Stack[IO.DirectoryInfo]]::new()
    $dirs.Push($item)
    while ($dirs.Count) {
        foreach ($child in $dirs.Pop().GetFileSystemInfos()) {
            if ($child.Attributes -band [IO.FileAttributes]::ReparsePoint) { return }
            if ($child -is [IO.DirectoryInfo]) { $dirs.Push($child) }
        }
    }
    $item.Delete($true)
}

function Managed-Paths([string]$family, [string]$leaf) {
    foreach ($dir in [IO.Directory]::EnumerateDirectories($Root, "$family*")) {
        if ([IO.Path]::GetFileName($dir) -notmatch ('^' + [regex]::Escape($family) + '(-[0-9a-f]{32})?$')) { continue }
        $path = Join-Path $dir $leaf
        Assert-PlainPath $path
        $path
    }
}

function Publish-Payload([string]$payload, [string]$family) {
    $path = Join-Path $Root $family
    if (Test-Path -LiteralPath $path) { $path = "$path-$([guid]::NewGuid().ToString('N'))" }
    # A reader may briefly hold a newly extracted file as Windows scans it.
    for ($attempt = 0; ; $attempt++) {
        try { [IO.Directory]::Move($payload, $path); break }
        catch [IO.IOException], [UnauthorizedAccessException] {
            if ($attempt -ge 24) { throw }
            Start-Sleep -Milliseconds 250
        }
    }
    return $path
}

$stage = $null
$lock = $null
try {
    if (-not [Environment]::Is64BitOperatingSystem) { throw 'SmartCut 需要 64 位 Windows。' }
    $fullRoot = [IO.Path]::GetFullPath($Root)
    $Root = $fullRoot.TrimEnd('\')
    if ($Root -ieq [IO.Path]::GetPathRoot($fullRoot).TrimEnd('\')) { throw '请选择专用环境目录。' }
    Assert-PlainPath $Root
    if (-not [IO.Path]::GetFileName($Root)) { throw '请选择专用环境目录。' }
    $ready = Join-Path $Root 'ready.json'
    if ($ReportPath) {
        $ReportPath = [IO.Path]::GetFullPath($ReportPath)
        if ([IO.Path]::GetExtension($ReportPath) -ine '.json') { throw '报告路径应以 .json 结尾。' }
        Assert-PlainPath $ReportPath
    }
    $null = [IO.Directory]::CreateDirectory($Root)
    $lockFile = Join-Path $Root '.smartcut-base.lock'
    Assert-PlainPath $lockFile
    try { $lock = [IO.File]::Open($lockFile,'OpenOrCreate','ReadWrite','None') }
    catch [IO.IOException] { throw "基础环境正由另一进程使用，或目录不可写。请稍后重试：$Root" }
    foreach ($oldStage in [IO.Directory]::EnumerateDirectories($Root, '.setup-*')) { Remove-Stage $oldStage }
    $pins = [IO.File]::ReadAllText((Join-Path $PSScriptRoot 'environment-pins.json'), $utf8) | ConvertFrom-Json
    $runtimeFamily = "dotnet-$($pins.dotnetVersion)-win-x64"
    $mediaFamily = "ffmpeg-$($pins.mediaVersion)-win-x64"
    $runtimeCandidates = @()
    $ffmpegCandidates = @()
    $ffprobeCandidates = @()
    if (-not $PrivateTools) {
        $runtimeCandidates = @('dotnet.exe')
        $programFiles64 = [Environment]::GetEnvironmentVariable('ProgramW6432')
        if ($programFiles64) { $runtimeCandidates += (Join-Path $programFiles64 'dotnet\dotnet.exe') }
        $ffmpegCandidates = @($FfmpegPath, 'ffmpeg.exe')
        $ffprobeCandidates = @($FfprobePath, 'ffprobe.exe')
    }
    [Console]::WriteLine('正在检查 .NET 桌面运行时、FFmpeg 和 ffprobe…')
    $dotnet = Find-Tool 'dotnet' ($runtimeCandidates + @(Managed-Paths $runtimeFamily 'dotnet.exe'))
    $ffmpeg = Find-Tool 'ffmpeg' ($ffmpegCandidates + @(Managed-Paths $mediaFamily 'bin\ffmpeg.exe'))
    $ffprobe = Find-Tool 'ffprobe' ($ffprobeCandidates + @(Managed-Paths $mediaFamily 'bin\ffprobe.exe'))
    if (-not $dotnet -or -not $ffmpeg -or -not $ffprobe) {
        $stageName = '.setup-' + [guid]::NewGuid().ToString('N')
        $stage = Join-Path $Root $stageName
        $null = [IO.Directory]::CreateDirectory($stage)
        [IO.File]::WriteAllText((Join-Path $stage 'smartcut-stage'), $stageName)
    }
    if (-not $dotnet) {
        $runtimeDir = Join-Path $stage 'dotnet'
        Expand-Pin $pins.runtime $runtimeDir ''
        Expand-Pin $pins.desktop $runtimeDir ''
        $dotnet = Join-Path (Publish-Payload $runtimeDir $runtimeFamily) 'dotnet.exe'
        if (-not (Find-Tool 'dotnet' @($dotnet))) { throw '.NET 桌面运行时校验失败。' }
    }
    if (-not $ffmpeg -or -not $ffprobe) {
        $mediaDir = Join-Path $stage 'media'
        Expand-Pin $pins.media $mediaDir "ffmpeg-$($pins.mediaVersion)-essentials_build/"
        $installedMedia = Publish-Payload $mediaDir $mediaFamily
        if (-not $ffmpeg) { $ffmpeg = Join-Path $installedMedia 'bin\ffmpeg.exe' }
        if (-not $ffprobe) { $ffprobe = Join-Path $installedMedia 'bin\ffprobe.exe' }
        if (-not (Find-Tool 'ffmpeg' @($ffmpeg)) -or -not (Find-Tool 'ffprobe' @($ffprobe))) { throw '媒体工具或 H.264/AAC 编码器校验失败。' }
    }
    $json = [ordered]@{schema=1;dotnet=$dotnet;ffmpeg=$ffmpeg;ffprobe=$ffprobe} | ConvertTo-Json
    Write-Report $ready $json
    if ($ReportPath -and $ReportPath -ine $ready) { Write-Report $ReportPath $json }
    [Console]::WriteLine("基础环境已就绪。报告：$ready")
} catch {
    [Console]::Error.WriteLine("基础环境未补齐：$($_.Exception.Message)")
    exit 1
} finally {
    try { if ($stage) { Remove-Stage $stage } } finally { if ($lock) { $lock.Dispose() } }
}
