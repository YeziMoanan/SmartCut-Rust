"""Exercise the packaged Windows setup through the double-click entry point without opening a window."""
import argparse
import json
import os
from pathlib import Path
import subprocess
import tempfile
import zipfile


def verify(package, private):
    with tempfile.TemporaryDirectory(prefix="SmartCut-setup-") as temp:
        work = Path(temp)
        app = work / "剪辑工具 & media"
        app.mkdir()
        with zipfile.ZipFile(package) as release:
            release.extractall(app)
        local = work / "用户数据"
        env_root = local / "SmartCut-Rust" / "environment"
        env = dict(os.environ, LOCALAPPDATA=str(local), SMARTCUT_ENVIRONMENT_ROOT=str(env_root),
                   SMARTCUT_DATABASE=str(local / "SmartCut-Rust" / "state.db"))
        system = Path(os.environ["SystemRoot"]) / "System32"

        def run(*args, timeout=900):
            p = subprocess.run(args, cwd=app, env=env, capture_output=True, timeout=timeout,
                               stdin=subprocess.DEVNULL)
            if p.returncode:
                raise RuntimeError((p.stdout + p.stderr).decode("utf-8", errors="replace")[-3500:])
            return p.stdout

        def report():
            return json.loads((env_root / "ready.json").read_text("utf-8-sig"))

        if private:
            run(system / "WindowsPowerShell/v1.0/powershell.exe", "-NoLogo", "-NoProfile",
                "-NonInteractive", "-ExecutionPolicy", "Bypass", "-File", app / "Setup-SmartCut.ps1",
                "-PrivateTools", "-Root", env_root)
            tools = report()
            for key in ("ffmpeg", "ffprobe", "dotnet"):
                assert Path(tools[key]).resolve(strict=True).is_relative_to(env_root.resolve()), (key, tools[key])
            run(app / "smartcut-cli.exe", "set-tools", "--ffmpeg", tools["ffmpeg"], "--ffprobe", tools["ffprobe"])
        for attempt in range(2):
            run(system / "cmd.exe", "/d", "/c", "一键补齐环境并启动.cmd", "--prepare-only")
            tools = report()
            for key in ("ffmpeg", "ffprobe", "dotnet"):
                assert Path(tools[key]).is_absolute() and Path(tools[key]).is_file(), (key, tools[key])
            if attempt:
                assert original == {k: tools[k] for k in original}, tools
            else:
                original = {k: tools[k] for k in ("ffmpeg", "ffprobe", "dotnet")}
        runtime = run(tools["dotnet"], "--list-runtimes")
        assert b"Microsoft.WindowsDesktop.App 10." in runtime and b"Microsoft.NETCore.App 10." in runtime
        capabilities = json.loads(run(app / "smartcut-cli.exe", "diagnostics", "--ffmpeg", tools["ffmpeg"],
                                      "--ffprobe", tools["ffprobe"], "--json"))["capabilities"]
        assert capabilities["outputEncoders"]["ready"] and capabilities["ffprobe"]["version"], capabilities
        movie = work / "环境测试.mp4"
        run(tools["ffmpeg"], "-v", "error", "-f", "lavfi", "-i", "color=size=64x64:rate=10",
            "-f", "lavfi", "-i", "sine=frequency=440", "-t", "0.4", "-c:v", "libx264",
            "-c:a", "aac", movie)
        streams = json.loads(run(tools["ffprobe"], "-v", "error", "-show_streams", "-of", "json", movie))["streams"]
        assert [s["codec_name"] for s in streams] == ["h264", "aac"]
        print("Verified the packaged launcher twice, .NET Desktop 10, and real H.264/AAC output.")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--package", required=True, type=Path)
    parser.add_argument("--private", action="store_true", help="Also provision an empty private environment.")
    options = parser.parse_args()
    verify(options.package.resolve(strict=True), options.private)
