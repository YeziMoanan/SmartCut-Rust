"""Measure construction in five separate processes and verify the Windows desktop layout offscreen."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import platform
import shutil
import statistics
import subprocess
import sys
import tempfile


ROOT = Path(__file__).resolve().parents[1]
PROJECT = ROOT / "tests" / "desktop-layout" / "DesktopLayout.csproj"
OUTPUT = PROJECT.parent / "bin" / "Release" / "net10.0-windows"


def check_environment(cli):
    """Run real setup/FFmpeg/SQLite offscreen, injecting only the optional Python outcomes."""
    ffmpeg, ffprobe = (shutil.which(name) for name in ("ffmpeg", "ffprobe"))
    if not ffmpeg or not ffprobe:
        raise RuntimeError("The offscreen environment test requires working FFmpeg and ffprobe.")
    with tempfile.TemporaryDirectory(prefix="SmartCut Desktop 环境 ") as temp:
        payload = Path(temp) / "app"
        shutil.copytree(OUTPUT, payload)
        # Force different results for the two independent optional stages, offline.
        (payload / "Setup-SmartCutAI.ps1").write_text("""
param([string]$Root,[string]$Profile,[string]$PythonPath,[string]$ReportPath)
$ErrorActionPreference='Stop'
Add-Content -LiteralPath (Join-Path $Root 'fixture-profiles') -Value $Profile
if ($Profile -eq 'asr-cpu' -and !(Test-Path -LiteralPath (Join-Path $Root 'asr-ok'))) {
    [Console]::Error.WriteLine('simulated offline ASR wheel')
    exit 2
}
@{profile=$Profile;python=$env:SMARTCUT_TEST_PYTHON} | ConvertTo-Json | Set-Content -LiteralPath $ReportPath -Encoding UTF8
""", encoding="utf-8-sig")
        subprocess.run(["dotnet", str(payload / "DesktopLayout.dll"), "environment", str(cli.resolve()), ffmpeg, ffprobe],
                       env={**os.environ, "SMARTCUT_TEST_PYTHON": sys.executable}, check=True, timeout=180)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--report", type=Path)
    parser.add_argument("--environment-cli", type=Path, help="Run the offscreen environment workflow with this Rust CLI.")
    args = parser.parse_args()
    if sys.platform != "win32":
        parser.error("WPF requires Windows")
    subprocess.run(["dotnet", "build", str(PROJECT), "-c", "Release", "--nologo"], check=True)
    if args.environment_cli:
        check_environment(args.environment_cli)

    def run(mode):
        raw = subprocess.check_output(["dotnet", str(OUTPUT / "DesktopLayout.dll"), mode], timeout=60)
        return json.loads(raw)

    timings = [round(run("timing")["constructMs"], 2) for _ in range(5)]
    bounds = run("layout")["measurements"]
    report = {
        "system": platform.platform(),
        "desktopSha256": hashlib.sha256((OUTPUT / "SmartCut.Desktop.dll").read_bytes()).hexdigest(),
        "stage": "MainWindow constructor after App.InitializeComponent; before Measure, Arrange, Loaded and first presentation",
        "processSamplesMs": timings,
        "medianMs": statistics.median(timings),
        "checkedBounds": len(bounds),
        "measurements": bounds,
    }
    if args.report:
        args.report.parent.mkdir(parents=True, exist_ok=True)
        args.report.write_text(json.dumps(report, ensure_ascii=False, indent=2), encoding="utf-8")
    print(f"Five fresh processes (ms): {timings}; median {report['medianMs']}; {len(bounds)} bounds passed.")


if __name__ == "__main__":
    main()
