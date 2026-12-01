"""Verify SmartCut's Windows CPU environments in user folders without downloading model weights."""
import argparse
import json
from pathlib import Path
import subprocess
import tempfile
import zipfile

ROOT = Path(__file__).resolve().parents[1]
MISSING = "smartcut-test-no-python-on-path.exe"


def run(setup, root, profile, candidate, *, offline=True, succeeds=True, report=None):
    args = ["powershell.exe", "-NoProfile", "-ExecutionPolicy", "Bypass", "-File", str(setup),
            "-Root", str(root), "-Profile", profile, "-PythonPath", str(candidate)]
    if offline:
        args += ["-Offline"]
    if report:
        args += ["-ReportPath", str(report)]
    result = subprocess.run(args, capture_output=True, encoding="utf-8", errors="replace", timeout=900)
    if (result.returncode == 0) != succeeds:
        raise AssertionError(f"unexpected exit {result.returncode}\n{result.stdout}\n{result.stderr}")
    if succeeds:
        component = profile.removesuffix("-cpu")
        data = json.loads((report or root / f"{component}-ready.json").read_text("utf-8-sig"))
        assert data["profile"] == profile and Path(data["python"]).is_file()
        return data
    return result.stderr


def verify(args, temp, component, requirements, existing):
    setup = ROOT / "installer/Setup-SmartCutAI.ps1"
    manifest_file = ROOT / "installer" / f"smartcut-{component}-win-x64.json"
    if args.package:
        with zipfile.ZipFile(args.package) as archive:
            for name in [setup.name, manifest_file.name]:
                archive.extract(name, temp)
        setup, manifest_file = temp / setup.name, temp / manifest_file.name
    manifest = json.loads(manifest_file.read_text("utf-8"))
    profile = component + "-cpu"
    assert manifest["profile"] == profile
    pins = {line.lower() for line in (ROOT / "ai-worker" / requirements).read_text().splitlines()
            if line.strip() and not line.startswith(("#","--"))}
    assert {f"{row['name']}=={row['version']}".lower() for row in manifest["wheels"]} == pins
    assert all(row["url"].startswith(("https://files.pythonhosted.org/",
               "https://github.com/abetlen/llama-cpp-python/releases/download/")) for row in manifest["wheels"])
    broken = temp / "离线 损坏"
    downloads = broken / component / "downloads"
    downloads.mkdir(parents=True)
    fake = downloads / manifest["python"]["filename"]
    fake.write_bytes(b"bad ZIP")
    assert "离线缓存缺失或校验失败" in run(setup, broken, profile, MISSING, succeeds=False)
    assert not (broken / f"{component}-ready.json").exists() and fake.read_bytes() == b"bad ZIP"
    if existing:
        existing = existing.resolve(strict=True)
        custom = temp / f"custom-{component}-ready.json"
        data = run(setup, temp / "已配置", profile, existing, report=custom)
        assert data["source"] == "existing" and Path(data["python"]).samefile(existing)
        assert not (temp / "已配置" / component / "downloads").exists()
    if args.install:
        prepared = temp / "首次 安装"
        installed = run(setup, prepared, profile, MISSING, offline=False)
        assert installed["source"] == "managed", installed
        python = Path(installed["python"]).resolve(strict=True)
        # PowerShell can return the long spelling of a Windows 8.3 temp path.
        assert python.is_relative_to(prepared.resolve(strict=True)), (python, prepared)
        repeated = run(setup, prepared, profile, MISSING)
        assert installed == repeated
        print(f"{profile}: cold portable install and offline repeat passed.")
    print(f"{profile}: verified {len(pins)} package pins, cache rejection and requested environment paths.")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--package", type=Path, help="run directly from a preview ZIP")
    parser.add_argument("--existing", type=Path, help="test an existing ASR-ready Python")
    parser.add_argument("--existing-rank", type=Path, help="test an existing ranking Python")
    parser.add_argument("--install", action="store_true", help="exercise a clean download and offline repeat")
    args = parser.parse_args()
    with tempfile.TemporaryDirectory(prefix="smartcut-ai-env-") as directory:
        verify(args, Path(directory), "asr", "requirements.txt", args.existing)
        verify(args, Path(directory), "rank", "llm-requirements.txt", args.existing_rank)
