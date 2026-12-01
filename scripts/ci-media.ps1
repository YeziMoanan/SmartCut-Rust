# Fetch an external test tool into the CI runner's temp directory.
$ErrorActionPreference = 'Stop'
$toolDir = Join-Path $env:RUNNER_TEMP 'smartcut-test-ffmpeg-8.0.1'
New-Item -ItemType Directory -Path $toolDir -Force | Out-Null
$archive = Join-Path $toolDir 'ffmpeg.7z'
Invoke-WebRequest 'https://github.com/GyanD/codexffmpeg/releases/download/8.0.1/ffmpeg-8.0.1-essentials_build.7z' -OutFile $archive
$expected = 'a0c715acca3839bfd203e600a7775b83cfe3ff928a4eceb9ca54f2982365901c'
if ((Get-FileHash -LiteralPath $archive).Hash -ne $expected) { throw 'FFmpeg archive checksum mismatch' }
$sevenZip = (Get-Command 7z.exe -ErrorAction SilentlyContinue).Source
if (!$sevenZip) { $sevenZip = Join-Path $env:ProgramFiles '7-Zip/7z.exe' }
& $sevenZip x -y "-o$toolDir" $archive | Out-Null
if ($LASTEXITCODE -ne 0) { throw 'FFmpeg archive extraction failed' }
$bin = (Get-ChildItem -LiteralPath $toolDir -Filter ffprobe.exe -Recurse -File | Select-Object -First 1).DirectoryName
if (!$bin) { throw 'Missing external ffprobe' }
Add-Content -LiteralPath $env:GITHUB_PATH -Value $bin -Encoding utf8

