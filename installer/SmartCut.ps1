#requires -Version 5.1
[CmdletBinding()]
param(
    [Parameter(Position=0)][ValidateSet('Install','Status','Launch','Rollback','Uninstall')][string]$Action = 'Status',
    [string]$Archive,
    [string]$Sha256,
    [string]$Root
)
$ErrorActionPreference = 'Stop'
Set-StrictMode -Version 3.0
Add-Type -AssemblyName System.IO.Compression
$marker = 'smartcut-install.json'
$utf8 = [Text.UTF8Encoding]::new($false, $true)
$required = @('SmartCut.Desktop.exe','SmartCut.Desktop.dll','SmartCut.Desktop.deps.json','SmartCut.Desktop.runtimeconfig.json',
    'smartcut-cli.exe','smartcut-premiere.exe','SBOM.cdx.json','LICENSE','README.md')
function Test-ChildPath([string]$base, [string]$path) {
    $full = [IO.Path]::GetFullPath($path)
    return $full.StartsWith(($base.TrimEnd('\') + '\'), [StringComparison]::OrdinalIgnoreCase)
}
function Assert-PlainPath([string]$path) {
    for ($node = $path; $node; $node = [IO.Path]::GetDirectoryName($node)) {
        if ([IO.File]::Exists($node) -or [IO.Directory]::Exists($node)) {
            if ([IO.File]::GetAttributes($node) -band [IO.FileAttributes]::ReparsePoint) {
                throw "Linked paths are unsupported: $node"
            }
        }
    }
}
function Get-MemberPath([string]$base,[string]$name) {
    foreach ($part in $name.Split('/')) {
        if (-not $part -or $part.IndexOfAny([IO.Path]::GetInvalidFileNameChars()) -ge 0 -or
            $part -match '[. ]$|^(CON|PRN|AUX|NUL|COM[1-9]|LPT[1-9])([.]|$)') { throw "Invalid ZIP member: $name" }
    }
    $path = [IO.Path]::GetFullPath([IO.Path]::Combine($base, $name.Replace('/','\')))
    if (-not (Test-ChildPath $base $path)) { throw "Member outside package: $name" }
    return $path
}
function Read-Manifest([string]$path) {
    if (([IO.FileInfo]::new($path)).Length -gt 4MB) { throw 'Package manifest exceeds 4 MiB.' }
    $manifest = [IO.File]::ReadAllText($path, $utf8) | ConvertFrom-Json
    if ($manifest.commit -cnotmatch '^[0-9a-f]{40}$' -or $manifest.version -notmatch '^\d+\.\d+\.\d+([-+][0-9A-Za-z.-]+)?$') {
        throw 'Missing package commit or version.'
    }
    $hashes = @{}
    foreach ($p in $manifest.files.PSObject.Properties) {
        if ($p.Value -notmatch '^[a-f0-9]{64}$' -or $p.Name -ieq 'package-manifest.json') { throw "Invalid manifest entry: $($p.Name)" }
        $hashes.Add($p.Name, $p.Value)
    }
    foreach ($name in $required) { if (-not $hashes.ContainsKey($name)) { throw "Incomplete release: $name" } }
    return @{ id=$manifest.commit; version=$manifest.version; hashes=$hashes }
}
function Get-Digest([string]$path) {
    $file = [IO.File]::OpenRead($path)
    try {
        $sha = [Security.Cryptography.SHA256]::Create()
        try { return [BitConverter]::ToString($sha.ComputeHash($file)).Replace('-','').ToLowerInvariant() }
        finally { $sha.Dispose() }
    } finally { $file.Dispose() }
}
function Read-Package([string]$zipPath,[string]$expected,[string]$stage) {
    if (-not $expected) {
        $line = [IO.File]::ReadAllText(($zipPath + '.sha256'), $utf8).Trim()
        if ($line -notmatch '^([a-fA-F0-9]{64})\s+[*]?(.+)$' -or $Matches[2] -cne [IO.Path]::GetFileName($zipPath)) {
            throw 'Invalid checksum sidecar. Use the matching .zip.sha256 from this release.'
        }
        $expected = $Matches[1]
    }
    if ($expected -notmatch '^[a-fA-F0-9]{64}$') { throw 'Expected a SHA-256 hex digest.' }
    $inputFile = [IO.File]::Open($zipPath, 'Open', 'Read', 'Read')
    try {
        $sha = [Security.Cryptography.SHA256]::Create()
        try { $digest = [BitConverter]::ToString($sha.ComputeHash($inputFile)).Replace('-','') }
        finally { $sha.Dispose() }
        if ($digest -ne $expected) { throw 'ZIP checksum mismatch.' }
        $inputFile.Position = 0
        $zip = [IO.Compression.ZipArchive]::new($inputFile,'Read',$true)
        try {
            if ($zip.Entries.Count -gt 10000) { throw 'ZIP has too many entries.' }
            $entries = @{}
            [long]$size = 0
            foreach ($entry in $zip.Entries) {
                $null = Get-MemberPath $stage $entry.FullName
                $size += $entry.Length
                if ($size -gt 1GB -or $entry.Length -gt 256MB) { throw 'ZIP exceeds preview size limits.' }
                $entries.Add($entry.FullName,$entry)
            }
            if (-not $entries.ContainsKey('package-manifest.json') -or $entries['package-manifest.json'].Length -gt 4MB) {
                throw 'Missing or oversized package manifest.'
            }
            $manifestPath = Join-Path $stage 'package-manifest.json'
            Write-Member $entries['package-manifest.json'] $manifestPath
            $release = Read-Manifest $manifestPath
            if ($entries.Count -ne $release.hashes.Count + 1) { throw 'ZIP and manifest file sets differ.' }
            foreach ($name in $release.hashes.Keys) {
                if (-not $entries.ContainsKey($name)) { throw "ZIP member missing: $name" }
                $path = Get-MemberPath $stage $name
                $null = [IO.Directory]::CreateDirectory([IO.Path]::GetDirectoryName($path))
                Write-Member $entries[$name] $path
                if ((Get-Digest $path) -ne $release.hashes[$name]) { throw "File checksum mismatch: $name" }
            }
            return [pscustomobject]@{ id=$release.id; version=$release.version; manifest=(Get-Digest $manifestPath) }
        } finally { $zip.Dispose() }
    } finally { $inputFile.Dispose() }
}
function Write-Member($entry,[string]$path) {
    $inputStream = $entry.Open()
    try {
        $output = [IO.File]::Open($path, 'CreateNew', 'Write', 'None')
        try {
            $buffer = New-Object byte[] 65536
            while (($read = $inputStream.Read($buffer,0,$buffer.Length)) -gt 0) {
                if ($output.Length + $read -gt $entry.Length) { throw 'ZIP decompressed length mismatch.' }
                $output.Write($buffer,0,$read)
            }
            if ($output.Length -ne $entry.Length) { throw 'Incomplete ZIP member.' }
        } finally { $output.Dispose() }
    } finally { $inputStream.Dispose() }
}
function Save-State($state) {
    $temp = Join-Path $Root ('.state-' + [guid]::NewGuid().ToString('N'))
    try {
        [IO.File]::WriteAllText($temp, ($state | ConvertTo-Json -Depth 6), $utf8)
        if ([IO.File]::Exists($statePath)) {
            # Use an actual null filename for the optional backup argument on Windows PowerShell.
            [IO.File]::Replace($temp,$statePath,[System.Management.Automation.Language.NullString]::Value)
        } else { [IO.File]::Move($temp,$statePath) }
    } finally { if ([IO.File]::Exists($temp)) { [IO.File]::Delete($temp) } }
}
function Read-State {
    $state = [IO.File]::ReadAllText($statePath, $utf8) | ConvertFrom-Json
    if ($state.format -cne 'SmartCut user install 1') { throw 'Unrecognized install directory.' }
    $ids = @{}
    foreach ($v in $state.versions) {
        if ($v.id -cnotmatch '^[0-9a-f]{40}$' -or $v.manifest -notmatch '^[a-f0-9]{64}$') { throw 'Invalid installed version.' }
        $ids.Add($v.id, $true)
    }
    if (-not $ids.ContainsKey($state.active) -or ($state.previous -and -not $ids.ContainsKey($state.previous))) { throw 'Invalid active version.' }
    return $state
}
function Check-Version($v, [switch]$AllowMissing) {
    $dir = Join-Path $versions $v.id
    Assert-PlainPath $dir
    $path = Join-Path $dir 'package-manifest.json'
    if ($AllowMissing -and -not [IO.File]::Exists($path)) {
        if ([IO.Directory]::Exists($dir) -and [IO.Directory]::GetFileSystemEntries($dir).Count) { throw "Missing manifest: $dir" }
        return
    }
    Assert-PlainPath $path
    if ((Get-Digest $path) -ne $v.manifest) { throw "Installed manifest changed: $dir" }
    $release = Read-Manifest $path
    if ($release.id -ne $v.id) { throw "Installed commit mismatch: $dir" }
    foreach ($name in $release.hashes.Keys) {
        $member = Get-MemberPath $dir $name
        Assert-PlainPath $member
        if ($AllowMissing -and -not [IO.File]::Exists($member)) { continue }
        if ((Get-Digest $member) -ne $release.hashes[$name]) { throw "Installed file changed: $member" }
    }
    return $release
}
function Remove-Version($v) {
    $dir = Join-Path $versions $v.id
    $release = Check-Version $v -AllowMissing
    if ($release) {
        $dirs = @{}
        foreach ($name in $release.hashes.Keys) {
            $member = Get-MemberPath $dir $name
            if ([IO.File]::Exists($member)) { [IO.File]::Delete($member) }
            for ($parentDir = [IO.Path]::GetDirectoryName($member); $parentDir -ne $dir; $parentDir = [IO.Path]::GetDirectoryName($parentDir)) {
                $dirs[$parentDir] = $true
            }
        }
        foreach ($p in @($dirs.Keys | Sort-Object Length -Descending)) {
            if ([IO.Directory]::Exists($p) -and [IO.Directory]::GetFileSystemEntries($p).Count -eq 0) { [IO.Directory]::Delete($p) }
        }
        $remaining = @([IO.Directory]::GetFileSystemEntries($dir) | Where-Object { $_ -ne (Join-Path $dir 'package-manifest.json') })
        if ($remaining.Count) { throw "Unrecognized files retained. Move them out and re-run Uninstall: $dir" }
        [IO.File]::Delete((Join-Path $dir 'package-manifest.json'))
    }
    if ([IO.Directory]::Exists($dir)) { [IO.Directory]::Delete($dir) }
}
if (-not $Root) {
    $Root = if ([IO.File]::Exists((Join-Path $PSScriptRoot $marker))) { $PSScriptRoot } else { Join-Path $env:LOCALAPPDATA 'Programs\SmartCut-Rust' }
}
$Root = [IO.Path]::GetFullPath($Root).TrimEnd('\')
if (-not [IO.Path]::GetDirectoryName($Root)) { throw 'Use a dedicated install folder.' }
$dataDir = [IO.Path]::GetFullPath((Join-Path $env:LOCALAPPDATA 'SmartCut-Rust'))
if ($Root -ieq $dataDir -or (Test-ChildPath $dataDir $Root) -or (Test-ChildPath $Root $dataDir)) { throw 'Install and user data directories must be separate.' }
Assert-PlainPath $Root
$statePath = Join-Path $Root $marker
$versions = Join-Path $Root 'versions'
$manager = Join-Path $Root 'SmartCut.ps1'
if ($Action -eq 'Install') { $null = [IO.Directory]::CreateDirectory($Root) }
elseif (-not [IO.File]::Exists($statePath)) { throw 'This folder has no SmartCut installation.' }
$lockPath = Join-Path $Root '.smartcut-lock'
foreach ($p in @($lockPath,$statePath,$versions,$manager)) { Assert-PlainPath $p }
$lock = [IO.FileStream]::new($lockPath, [IO.FileMode]::CreateNew, [IO.FileAccess]::ReadWrite,
    [IO.FileShare]::None, 4096, [IO.FileOptions]::DeleteOnClose)
try {
    $state = if ([IO.File]::Exists($statePath)) { Read-State } else { $null }
    if ($state -and $state.removing -and $Action -ne 'Uninstall') { throw 'An uninstall is pending. Re-run Uninstall first.' }
    if ($Action -eq 'Install') {
        if (-not $Archive) { throw 'Supply -Archive with a release ZIP.' }
        if (-not $state -and @([IO.Directory]::GetFileSystemEntries($Root) | Where-Object { $_ -ne $lockPath }).Count) {
            throw 'Choose a new, empty install directory.'
        }
        $stage = Join-Path $Root ('.install-' + [guid]::NewGuid().ToString('N'))
        $null = [IO.Directory]::CreateDirectory($stage)
        $newDir = $null
        $createdManager = $false
        try {
            $release = Read-Package ([IO.Path]::GetFullPath($Archive)) $Sha256 $stage
            $dest = Join-Path $versions $release.id
            if ([IO.Directory]::Exists($dest) -or ($state -and $release.id -in @($state.versions.id))) { throw 'This build already exists. No files were overwritten.' }
            $null = [IO.Directory]::CreateDirectory($versions)
            if (-not $state) {
                $verifiedManager = Join-Path $stage 'SmartCut.ps1'
                $bootstrap = if ([IO.File]::Exists($verifiedManager)) { $verifiedManager } else { $PSCommandPath }
                [IO.File]::Copy($bootstrap,$manager,$false)
                $createdManager = $true
                $state = [pscustomobject]@{format='SmartCut user install 1';active='';previous='';versions=@();removing=$false;managerHash=(Get-Digest $manager)}
            }
            [IO.Directory]::Move($stage,$dest)
            $newDir = $dest
            $state.previous = $state.active
            $state.active = $release.id
            $state.versions = @($state.versions) + $release
            Save-State $state
            $newDir = $null
            $createdManager = $false
        } finally {
            foreach ($p in @($stage,$newDir)) {
                if ($p -and (Test-ChildPath $Root $p) -and [IO.Directory]::Exists($p)) {
                    Assert-PlainPath $p
                    [IO.Directory]::Delete($p,$true)
                }
            }
            if ($createdManager) { [IO.File]::Delete($manager) }
            if (-not [IO.File]::Exists($statePath) -and [IO.Directory]::Exists($versions) -and [IO.Directory]::GetFileSystemEntries($versions).Count -eq 0) { [IO.Directory]::Delete($versions) }
        }
    } elseif ($Action -eq 'Rollback') {
        if (-not $state.previous) { throw 'No previous release is installed.' }
        $previous = $state.previous
        $release = @($state.versions | Where-Object id -eq $previous)[0]
        $null = Check-Version $release
        $state.previous = $state.active
        $state.active = $previous
        Save-State $state
    } elseif ($Action -eq 'Uninstall') {
        if (-not $state.removing) {
            foreach ($v in $state.versions) { $null = Check-Version $v }
            $state.removing = $true
            Save-State $state
        }
        foreach ($v in $state.versions) { Remove-Version $v }
        if ([IO.Directory]::Exists($versions)) { [IO.Directory]::Delete($versions) }
        if ([IO.File]::Exists($manager) -and (Get-Digest $manager) -eq $state.managerHash) { [IO.File]::Delete($manager) }
        [IO.File]::Delete($statePath)
    }
    if ($Action -ne 'Uninstall') {
        $active = Join-Path (Join-Path $versions $state.active) 'SmartCut.Desktop.exe'
        Assert-PlainPath $active
        if (-not [IO.File]::Exists($active)) { throw 'The active desktop executable is missing.' }
        if ($Action -eq 'Launch') {
            $activeFolder = [IO.Path]::GetDirectoryName($active)
            $launcher = Join-Path $activeFolder 'Start-SmartCut.ps1'
            if ([IO.File]::Exists($launcher)) { & $launcher }
            else { Start-Process -FilePath $active -WorkingDirectory $activeFolder }
        }
        [pscustomobject]@{active=$state.active; previous=$state.previous; versions=@($state.versions); executable=$active} | ConvertTo-Json -Depth 4
    }
} finally { $lock.Dispose() }
if ($Action -eq 'Uninstall') {
    if ([IO.Directory]::GetFileSystemEntries($Root).Count -eq 0) { [IO.Directory]::Delete($Root) }
    [pscustomobject]@{uninstalled=$true;dataDirectory=$dataDir} | ConvertTo-Json
}
