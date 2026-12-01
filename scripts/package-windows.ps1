#requires -Version 7.0
[CmdletBinding()]
param(
    [string]$OutputDirectory,
    [string]$Revision = 'HEAD',
    [switch]$VerifyReproducible
)
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true
$repo = (Resolve-Path -LiteralPath (Join-Path $PSScriptRoot '..')).Path
if (-not [Environment]::Is64BitOperatingSystem -or -not $IsWindows) { throw 'Requires Windows x64.' }
$commit = (git -C $repo rev-parse --verify "$Revision^{commit}").Trim()
if (-not $OutputDirectory) { $OutputDirectory = Join-Path $repo 'artifacts/packages' }
$output = [IO.Directory]::CreateDirectory([IO.Path]::GetFullPath($OutputDirectory)).FullName
$work = [IO.Directory]::CreateTempSubdirectory('smartcut-package-').FullName
$oldEncodedFlags = $env:CARGO_ENCODED_RUSTFLAGS
$oldTarget = $env:CARGO_TARGET_DIR
$oldClFlags = $env:_CL_
try {
    $snapshot = Join-Path $work 'source.zip'
    git -C $repo -c core.autocrlf=false archive --format=zip -o $snapshot $commit
    $cargoBase = if ($env:CARGO_HOME) { $env:CARGO_HOME } else { Join-Path ([Environment]::GetFolderPath('UserProfile')) '.cargo' }
    $vswhere = Join-Path ${env:ProgramFiles(x86)} 'Microsoft Visual Studio/Installer/vswhere.exe'
    $dumpbin = (Get-Command dumpbin.exe -ErrorAction SilentlyContinue).Source
    if (-not $dumpbin -and (Test-Path -LiteralPath $vswhere)) {
        $found = @(& $vswhere -latest -products '*' -requires Microsoft.VisualStudio.Component.VC.Tools.x86.x64 -find 'VC\Tools\MSVC\**\bin\Hostx64\x64\dumpbin.exe')
        $dumpbin = $found | Select-Object -First 1
    }
    if (-not $dumpbin) { throw 'MSVC x64 dumpbin.exe required for dependency audit.' }
    $privateRoots = @($cargoBase, [Environment]::GetFolderPath('UserProfile'), $repo, $work) | Select-Object -Unique
    $runs = if ($VerifyReproducible) { 2 } else { 1 }
    for ($i = 1; $i -le $runs; $i++) {
        $run = [IO.Directory]::CreateDirectory((Join-Path $work "run-$i")).FullName
        $source = Join-Path $run 'source'
        [IO.Compression.ZipFile]::ExtractToDirectory($snapshot, $source)
        Push-Location $source
        try {
            $metadataFile = Join-Path $run 'metadata.json'
            cargo metadata --locked --format-version 1 --filter-platform x86_64-pc-windows-msvc | Set-Content -Encoding utf8NoBOM -LiteralPath $metadataFile
            $metadata = Get-Content -Raw -Encoding utf8 -LiteralPath $metadataFile | ConvertFrom-Json
            $version = ($metadata.packages | Where-Object name -eq 'smartcut-cli').version
            $rustInfo = rustc -vV | Out-String
            if ($rustInfo -notmatch 'host: x86_64-pc-windows-msvc') { throw 'Select the Windows x64 MSVC Rust toolchain.' }
            $env:CARGO_TARGET_DIR = Join-Path $run 'rust'
            $env:CARGO_ENCODED_RUSTFLAGS = @("--remap-path-prefix=$source=/smartcut", "--remap-path-prefix=$cargoBase=/cargo", "--remap-path-prefix=$run=/build", '-C', 'target-feature=+crt-static', '-C', 'link-arg=/Brepro', '-C', 'link-arg=/PDBALTPATH:%_PDB%') -join [char]31
            $env:_CL_ = "$oldClFlags /Brepro /pathmap:`"$source=/smartcut`" /pathmap:`"$cargoBase=/cargo`" /pathmap:`"$run=/build`""
            cargo build --release --locked -p smartcut-cli -p smartcut-premiere
            $publish = Join-Path $run 'wpf'
            dotnet publish desktop/SmartCut.Desktop/SmartCut.Desktop.csproj -c Release -r win-x64 --self-contained false -o $publish "-p:Version=$version" "-p:PathMap=$source=/smartcut" -p:DebugType=None -p:DebugSymbols=false -p:Deterministic=true
            $zipName = "SmartCut-$version-win-x64-$($commit.Substring(0,12)).zip"
            $archive = Join-Path $run $zipName
            $helper = Join-Path $source 'scripts/package_payload.py'
            python $helper --source $source --metadata $metadataFile --rust (Join-Path $env:CARGO_TARGET_DIR 'release') --publish $publish --dumpbin $dumpbin --commit $commit --output $archive --private-root $privateRoots
            $digest = (Get-FileHash -LiteralPath $archive -Algorithm SHA256).Hash.ToLowerInvariant()
            if ($i -eq 1) { $first = $archive; $expected = $digest }
            elseif ($digest -ne $expected) {
                python $helper --compare $first $archive
                throw "Independent builds differ: $expected / $digest"
            }
        } finally { Pop-Location }
    }
    $dest = Join-Path $output $zipName
    if (Test-Path -LiteralPath $dest) {
        if ((Get-FileHash -LiteralPath $dest).Hash.ToLowerInvariant() -ne $expected) { throw "Different package already exists at $dest" }
    } else { [IO.File]::Copy($first, $dest, $false) }
    [IO.File]::WriteAllText("$dest.sha256", "$expected  $zipName`n")
    [PSCustomObject]@{ Package = $dest; SHA256 = $expected; IndependentBuilds = $runs; Commit = $commit }
} finally {
    $env:CARGO_ENCODED_RUSTFLAGS = $oldEncodedFlags
    $env:CARGO_TARGET_DIR = $oldTarget
    $env:_CL_ = $oldClFlags
    $expectedTemp = [IO.Path]::GetFullPath([IO.Path]::GetTempPath()).TrimEnd([IO.Path]::DirectorySeparatorChar)
    $actualWork = [IO.Path]::GetFullPath($work)
    if ([IO.Path]::GetDirectoryName($actualWork) -eq $expectedTemp -and [IO.Path]::GetFileName($actualWork).StartsWith('smartcut-package-')) {
        Remove-Item -LiteralPath $actualWork -Recurse -Force
    }
}
