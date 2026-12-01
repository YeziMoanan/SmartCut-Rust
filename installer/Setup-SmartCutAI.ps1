#requires -Version 5.1
[CmdletBinding()]
param(
    [string]$Root = (Join-Path $env:LOCALAPPDATA 'SmartCut-Rust\environment'),
    [string]$PythonPath = 'python',
    [ValidateSet('asr-cpu','rank-cpu')][string]$Profile = 'asr-cpu',
    [string]$ReportPath,
    [switch]$Offline
)
$ErrorActionPreference = 'Stop'
Set-StrictMode -Version 3
$utf8 = [Text.UTF8Encoding]::new($false)
[Console]::OutputEncoding = $utf8

function Write-Step([string]$message) { [Console]::WriteLine($message) }

function Assert-PlainPath([string]$path) {
    for ($node = $path; $node; $node = [IO.Path]::GetDirectoryName($node)) {
        $item = Get-Item -LiteralPath $node -Force -ErrorAction SilentlyContinue
        if ($item -and ($item.Attributes -band [IO.FileAttributes]::ReparsePoint)) {
            throw "环境目录不支持符号链接或联接：$node"
        }
    }
}
function Save-Json([string]$path, $data) {
    Assert-PlainPath $path
    $temporary = "$path.$([Guid]::NewGuid().ToString('N')).tmp"
    try {
        [IO.File]::WriteAllText($temporary, ($data | ConvertTo-Json -Depth 3), $utf8)
        if ([IO.File]::Exists($path)) {
            [IO.File]::Replace($temporary, $path, [System.Management.Automation.Language.NullString]::Value)
        } else { [IO.File]::Move($temporary, $path) }
    } finally { if ([IO.File]::Exists($temporary)) { [IO.File]::Delete($temporary) } }
}
function Resolve-Python([string]$candidate) {
    if (-not $candidate) { return }
    if ([IO.Path]::IsPathRooted($candidate)) {
        $path = [IO.Path]::GetFullPath($candidate)
    } else {
        $exe = Get-Command $candidate -CommandType Application -ErrorAction SilentlyContinue | Select-Object -First 1
        if (-not $exe) { return }
        $path = $exe.Path
    }
    if ($path -match '\\Microsoft\\WindowsApps\\' -or [IO.Path]::GetExtension($path) -ine '.exe' -or -not [IO.File]::Exists($path)) { return }
    return $path
}
function Test-CpuPython([string]$candidate, [bool]$privateRuntime = $false) {
    if (-not $candidate) { return $false }
    # Validate the native engines and bundled VAD graph actually used by the worker.
    $probe = @'
import struct,sys
from importlib.metadata import version
assert sys.version_info[:2] == (3,12) and struct.calcsize('P') == 8
assert version('faster-whisper') == '1.1.1' and version('ctranslate2') == '4.5.0'
import ctranslate2
from faster_whisper import WhisperModel
from faster_whisper.vad import get_vad_model
assert 'int8' in ctranslate2.get_supported_compute_types('cpu')
get_vad_model()
'@
    if ($Profile -eq 'rank-cpu') {
        $probe = @'
import struct,sys
from importlib.metadata import version
assert sys.version_info[:2] == (3,12) and struct.calcsize('P') == 8
assert version('llama-cpp-python') == '0.3.38'
from llama_cpp import Llama, llama_supports_mmap
llama_supports_mmap()
'@
    }
    if ($privateRuntime) {
        $probe += [Environment]::NewLine + @'
import ctypes, pathlib
from ctypes import wintypes
kernel = ctypes.WinDLL('kernel32', use_last_error=True)
get_handle = kernel.GetModuleHandleW
get_handle.argtypes, get_handle.restype = [wintypes.LPCWSTR], wintypes.HMODULE
get_name = kernel.GetModuleFileNameW
get_name.argtypes, get_name.restype = [wintypes.HMODULE,wintypes.LPWSTR,wintypes.DWORD], wintypes.DWORD
base = pathlib.Path(sys.executable).resolve().parent
required = ['vcruntime140.dll','vcruntime140_1.dll','msvcp140.dll']
required += ['msvcp140_1.dll'] if 'faster_whisper' in sys.modules else ['vcomp140.dll']
for name in required:
    module = get_handle(name)
    buffer = ctypes.create_unicode_buffer(32768)
    assert module and get_name(module,buffer,len(buffer)) and pathlib.Path(buffer.value).samefile(base / name), name
'@
    }
    # Windows PowerShell 5.1 represents native stderr as ErrorRecords.
    $ErrorActionPreference = 'Continue'
    & $candidate -I -B -W ignore -c $probe *> $null
    return ($LASTEXITCODE -eq 0)
}
function Get-Sha256([string]$path) {
    $stream = [IO.File]::OpenRead($path)
    $sha = [Security.Cryptography.SHA256]::Create()
    try { return [BitConverter]::ToString($sha.ComputeHash($stream)).Replace('-','').ToLowerInvariant() }
    finally { $sha.Dispose(); $stream.Dispose() }
}
function Test-Archive([string]$path, $pin) {
    if (-not [IO.File]::Exists($path) -or [IO.FileInfo]::new($path).Length -ne [int64]$pin.bytes) { return $false }
    return (Get-Sha256 $path) -ceq $pin.sha256
}
function Fetch-Pin($pin, [string]$cache) {
    $name = $pin.filename
    $source = [Uri]$pin.url
    $llamaRelease = $source.AbsoluteUri -ceq 'https://github.com/abetlen/llama-cpp-python/releases/download/v0.3.38/llama_cpp_python-0.3.38-py3-none-win_amd64.whl'
    if ($name -cnotmatch '^[A-Za-z0-9_+.-]+\.(whl|zip|vsix)$' -or $pin.sha256 -cnotmatch '^[a-f0-9]{64}$' -or
        [int64]$pin.bytes -lt 1 -or [int64]$pin.bytes -gt 256MB -or $source.Scheme -cne 'https' -or
        ($source.Host -notin @('www.python.org','files.pythonhosted.org','download.visualstudio.microsoft.com') -and -not $llamaRelease) -or
        [Uri]::UnescapeDataString($source.Segments[-1]) -cne $name) {
        throw "无效的依赖清单条目：$name"
    }
    $target = Join-Path $cache $name
    Assert-PlainPath $target
    if (Test-Archive $target $pin) { return $target }
    if ($Offline) { throw "离线缓存缺失或校验失败：$name" }
    Write-Step ("下载 {0}（{1:N1} MB）" -f $name, ($pin.bytes / 1MB))
    $temporary = "$target.$([Guid]::NewGuid().ToString('N')).part"
    for ($attempt = 1; $attempt -le 3; $attempt++) {
        try {
            $request = [Net.HttpWebRequest]::Create($source)
            $request.Timeout = 60000
            $request.ReadWriteTimeout = 60000
            $request.AllowAutoRedirect = $llamaRelease
            $request.MaximumAutomaticRedirections = 3
            $response = $request.GetResponse()
            try {
                if ([int]$response.StatusCode -ne 200) { throw "HTTP $([int]$response.StatusCode)" }
                if ($llamaRelease -and ($response.ResponseUri.Scheme -cne 'https' -or $response.ResponseUri.Host -notin @('github.com','release-assets.githubusercontent.com','objects.githubusercontent.com'))) {
                    throw 'GitHub 下载重定向至清单之外的服务器。'
                }
                $inputStream = $response.GetResponseStream()
                $outputStream = [IO.File]::Open($temporary,'CreateNew','Write','None')
                try {
                    $buffer = New-Object byte[] 65536
                    $total = [int64]0
                    while (($count = $inputStream.Read($buffer, 0, $buffer.Length)) -gt 0) {
                        $total += $count
                        if ($total -gt [int64]$pin.bytes) { throw "下载大小超出清单：$name" }
                        $outputStream.Write($buffer, 0, $count)
                    }
                } finally { $outputStream.Dispose(); $inputStream.Dispose() }
            } finally { $response.Dispose() }
            if (-not (Test-Archive $temporary $pin)) { throw "大小或 SHA-256 不匹配：$name" }
            if ([IO.File]::Exists($target)) {
                [IO.File]::Replace($temporary, $target, [System.Management.Automation.Language.NullString]::Value)
            } else { [IO.File]::Move($temporary, $target) }
            return $target
        } catch {
            if ($attempt -eq 3) { throw }
            Write-Step ("重试 {0}（{1}/3）" -f $name, ($attempt + 1))
        } finally { if ([IO.File]::Exists($temporary)) { [IO.File]::Delete($temporary) } }
    }
}
function Install-PrivateRuntime([string]$archive, [string]$destination) {
    # Use the five release DLLs alongside python.exe. CPython's two bundled runtime DLLs
    # are replaced by their counterparts from the same Microsoft x64 redistributable.
    $location = "Contents/VC/Redist/MSVC/$($manifest.vcRuntime.version)/x64/Microsoft.VC143"
    $zip = [IO.Compression.ZipFile]::OpenRead($archive)
    try {
        foreach ($name in @('vcruntime140.dll','vcruntime140_1.dll','msvcp140.dll','msvcp140_1.dll','vcomp140.dll')) {
            $family = if ($name -eq 'vcomp140.dll') { 'OpenMP' } else { 'CRT' }
            $member = $zip.GetEntry("$location.$family/$name")
            if (-not $member) { throw "微软运行库缺少 $name" }
            [IO.Compression.ZipFileExtensions]::ExtractToFile($member, (Join-Path $destination $name), $true)
        }
    } finally { $zip.Dispose() }
}
function Install-ManagedPython {
    $cache = Join-Path $managed 'downloads'
    Assert-PlainPath $cache
    [void][IO.Directory]::CreateDirectory($cache)
    $pythonZip = Fetch-Pin $manifest.python $cache
    $vcArchive = Fetch-Pin $manifest.vcRuntime $cache
    $pipWheel = Fetch-Pin $manifest.pip $cache
    $wheelPaths = foreach ($wheel in $manifest.wheels) { Fetch-Pin $wheel $cache }
    $id = [Guid]::NewGuid().ToString('N')
    $stageDir = Join-Path $managed ".install-$id"
    $newName = "$fingerprint-$id"
    $finalDir = Join-Path $managed $newName
    try {
        Add-Type -AssemblyName System.IO.Compression.FileSystem
        [IO.Compression.ZipFile]::ExtractToDirectory($pythonZip, $stageDir)
        Install-PrivateRuntime $vcArchive $stageDir
        # The embeddable runtime ignores user/system site-packages and environment variables.
        $site = Join-Path $stageDir 'site-packages'
        $pathSpec = [string]::Join([Environment]::NewLine, @('python312.zip','.','site-packages',''))
        [IO.File]::WriteAllText((Join-Path $stageDir 'python312._pth'), $pathSpec, $utf8)
        $embedded = Join-Path $stageDir 'python.exe'
        $install = "import runpy,sys;sys.path.insert(0,sys.argv.pop(1));runpy.run_module('pip',run_name='__main__')"
        Write-Step "正在安装已校验的${label}组件。"
        & $embedded -I -B -X utf8 -c $install $pipWheel --isolated --disable-pip-version-check --quiet install --no-input --no-index --no-deps --no-cache-dir --no-compile --target $site @wheelPaths | Out-Host
        if ($LASTEXITCODE -ne 0) { throw "${label}组件安装失败。已校验的下载可在重试时复用。" }
        Write-Step "正在验证本地${label}引擎。"
        if (-not (Test-CpuPython $embedded $true)) { throw "本地${label}引擎或专用运行库未通过验证。请检查 Windows x64 和 CPU 兼容性后重试。" }
        [IO.Directory]::Move($stageDir, $finalDir)
        Save-Json $pointer @{version=$newName}
        return (Join-Path $finalDir 'python.exe')
    } finally {
        if ([IO.Directory]::Exists($stageDir)) {
            if ([IO.Path]::GetDirectoryName([IO.Path]::GetFullPath($stageDir)) -ine $managed) { throw '无效的临时目录。' }
            Assert-PlainPath $stageDir
            [IO.Directory]::Delete($stageDir, $true)
        }
    }
}
$lock = $null
try {
    $component = if ($Profile -eq 'asr-cpu') { 'asr' } else { 'rank' }
    $label = if ($Profile -eq 'asr-cpu') { '语音识别' } else { '语义排序' }
    if (-not [Environment]::Is64BitOperatingSystem) { throw '本地 AI 环境需要 Windows x64。' }
    $Root = [IO.Path]::GetFullPath($Root)
    $managed = Join-Path $Root $component
    Assert-PlainPath $managed
    [void][IO.Directory]::CreateDirectory($managed)
    if (-not $ReportPath) { $ReportPath = Join-Path $Root "$component-ready.json" }
    $ReportPath = [IO.Path]::GetFullPath($ReportPath)
    $lockPath = Join-Path $managed '.setup-lock'
    Assert-PlainPath $lockPath
    try { $lock = [IO.File]::Open($lockPath, 'OpenOrCreate', 'ReadWrite', 'None') }
    catch [IO.IOException] { throw "另一个${label}环境准备任务正在运行，请稍后重试。" }
    $manifestPath = Join-Path $PSScriptRoot "smartcut-$component-win-x64.json"
    $manifest = [IO.File]::ReadAllText($manifestPath, $utf8) | ConvertFrom-Json
    $fingerprint = (Get-Sha256 $manifestPath).Substring(0,16)
    $pointer = Join-Path $managed 'current.json'
    Assert-PlainPath $pointer
    $selected = Resolve-Python $PythonPath
    Write-Step "正在检查本地 Python 与${label}引擎。"
    $sourceKind = 'existing'
    if ($selected -and $selected.StartsWith(($managed + '\'), [StringComparison]::OrdinalIgnoreCase)) {
        # Revalidate managed installations against this release's manifest and private DLL paths.
        $selected = $null
    }
    if (-not (Test-CpuPython $selected)) {
        $selected = $null
        $sourceKind = 'managed'
        if ([IO.File]::Exists($pointer)) {
            $active = $null
            try { $active = ([IO.File]::ReadAllText($pointer, $utf8) | ConvertFrom-Json).version } catch {}
            if ($active -cmatch "^$fingerprint-[0-9a-f]{32}$") {
                $previous = Join-Path (Join-Path $managed $active) 'python.exe'
                Assert-PlainPath $previous
                if ([IO.File]::Exists($previous) -and (Test-CpuPython $previous $true)) { $selected = $previous }
            }
        }
        if (-not $selected) { $selected = Install-ManagedPython }
    }
    Save-Json $ReportPath @{schema=1; profile=$Profile; python=$selected; source=$sourceKind}
    Write-Step "本地${label}环境已就绪。请在模型卡中选择或下载模型。"
} catch {
    [Console]::Error.WriteLine($_.Exception.Message)
    exit 1
} finally { if ($null -ne $lock) { $lock.Dispose() } }
