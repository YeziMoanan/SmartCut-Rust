"""Measure construction in five separate processes and verify the Windows desktop layout offscreen."""
import argparse
import hashlib
import json
from pathlib import Path
import platform
import statistics
import subprocess
import sys


ROOT = Path(__file__).resolve().parents[1]
PROJECT = ROOT / "tests" / "desktop-layout" / "DesktopLayout.csproj"
OUTPUT = PROJECT.parent / "bin" / "Release" / "net10.0-windows"


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--report", type=Path)
    args = parser.parse_args()
    if sys.platform != "win32":
        parser.error("WPF requires Windows")
    subprocess.run(["dotnet", "build", str(PROJECT), "-c", "Release", "--nologo"], check=True)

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
