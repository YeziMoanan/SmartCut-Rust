"""Check an actual pair of Windows release ZIPs in an isolated per-user directory."""
import argparse
from contextlib import closing
import hashlib
import json
import os
from pathlib import Path
import sqlite3
import subprocess
import tempfile
import zipfile


def manifest(path):
    with zipfile.ZipFile(path) as archive:
        return json.loads(archive.read("package-manifest.json"))


def digest(path):
    return hashlib.sha256(path.read_bytes()).hexdigest()


def verify(previous, update, manager, shell):
    old = manifest(previous)["commit"]
    new = manifest(update)["commit"]
    assert old != new, "Supply two different release builds."
    with tempfile.TemporaryDirectory(prefix="SmartCut-install-") as tmp:
        work = Path(tmp)
        # Redirect only child-process data. The real per-user install and DB are never opened.
        local = work / "LocalAppData"
        root = local / "Programs" / "SmartCut-Rust"
        db = local / "SmartCut-Rust" / "state.db"
        db.parent.mkdir(parents=True)
        conn = sqlite3.connect(db)
        conn.execute("CREATE TABLE drafts (name TEXT)")
        conn.execute("INSERT INTO drafts VALUES (?)", ("草稿",))
        conn.commit()
        conn.close()
        original = digest(db)
        env = dict(os.environ, LOCALAPPDATA=str(local), SMARTCUT_DATABASE=str(db))
        bootstrap = work / "SmartCut.ps1"
        with zipfile.ZipFile(update) as release:
            if "SmartCut.ps1" in release.namelist():
                content = release.read("SmartCut.ps1")
                assert hashlib.sha256(content).hexdigest() == manifest(update)["files"]["SmartCut.ps1"]
                bootstrap.write_bytes(content)
            else:
                bootstrap.write_bytes(manager.read_bytes())

        def command(script, *args, expect=None):
            # A UTF-8 pipe also preserves non-ASCII Windows usernames and installation paths.
            values = {"Action": args[0], **{str(key).lstrip("-"): str(value)
                                            for key, value in zip(args[1::2], args[2::2])}}
            invocation = dict(env, SMARTCUT_TEST_SCRIPT=str(script),
                              SMARTCUT_TEST_ARGUMENTS=json.dumps(values, ensure_ascii=False))
            wrapper = ("[Console]::OutputEncoding=[Text.UTF8Encoding]::new($false); "
                       "$params = @{}; ($env:SMARTCUT_TEST_ARGUMENTS | ConvertFrom-Json).PSObject.Properties "
                       "| ForEach-Object { $params[$_.Name] = $_.Value }; "
                       "try { & $env:SMARTCUT_TEST_SCRIPT @params } catch { "
                       "[Console]::Error.WriteLine($_.Exception.Message); exit 1 }")
            result = subprocess.run([shell, "-NoProfile", "-NonInteractive", "-Command", wrapper],
                                    cwd=work, env=invocation, capture_output=True, timeout=120)
            if expect:
                assert result.returncode != 0 and expect.encode() in result.stderr, result.stderr
                return
            assert result.returncode == 0, result.stderr
            return json.loads(result.stdout.decode("utf-8"))

        assert command(bootstrap, "Install", "-Archive", previous)["active"] == old
        installed = root / "SmartCut.ps1"
        first = command(installed, "Status")
        assert Path(first["executable"]).is_file() and len(first["versions"]) == 1
        command(installed, "Rollback", expect="No previous release")
        command(installed, "Install", "-Archive", previous, expect="already exists")
        command(installed, "Install", "-Archive", update, "-Sha256", "0"*64, expect="ZIP checksum mismatch")
        for missing in (True, False):
            broken = work / "modified.zip"
            with zipfile.ZipFile(update) as src, zipfile.ZipFile(broken, "w") as dst:
                for info in src.infolist():
                    if info.filename == "README.md" and missing:
                        continue
                    value = b"changed" if info.filename == "README.md" else src.read(info)
                    dst.writestr(info, value)
            command(installed, "Install", "-Archive", broken, "-Sha256", digest(broken),
                    expect="file sets differ" if missing else "File checksum mismatch")
        assert command(installed, "Status") == first
        latest = command(installed, "Install", "-Archive", update)
        assert (latest["active"], latest["previous"], len(latest["versions"])) == (new, old, 2)
        assert Path(first["executable"]).exists() and Path(latest["executable"]).exists()
        for status, version in [(first, previous), (latest, update)]:
            folder = Path(status["executable"]).parent
            assert digest(folder / "SmartCut.Desktop.exe") == manifest(version)["files"]["SmartCut.Desktop.exe"]
            # A read-only command of the actual installed CLI checks its executable loader.
            help_run = subprocess.run([str(folder / "smartcut-cli.exe"), "--help"], env=env,
                                      capture_output=True, timeout=10)
            assert help_run.returncode == 0 and help_run.stdout
        assert command(installed, "Rollback")["active"] == old
        current = command(installed, "Status")
        assert current["executable"] == first["executable"] and current["previous"] == new
        assert command(installed, "Rollback")["active"] == new
        # An unfamiliar file is retained and an interrupted uninstall can safely resume.
        note = Path(first["executable"]).parent / "my-note.txt"
        note.write_text("preserve my work", encoding="utf-8")
        command(installed, "Uninstall", expect="Unrecognized files retained")
        assert note.read_text(encoding="utf-8") == "preserve my work"
        note.rename(work / "my-note.txt")
        assert command(installed, "Uninstall")["uninstalled"]
        assert not root.exists() and digest(db) == original
        with closing(sqlite3.connect(db)) as check:
            assert check.execute("SELECT name FROM drafts").fetchone() == ("草稿",)
    print(f"Verified installs {old[:12]} -> {new[:12]}, checksums, two-way rollback, "
          "both installed CLI binaries, resumable uninstall, unchanged draft DB.")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--previous", required=True, type=Path)
    parser.add_argument("--update", required=True, type=Path)
    parser.add_argument("--manager", type=Path, default=Path(__file__).resolve().parents[1] / "installer" / "SmartCut.ps1")
    parser.add_argument("--shell", default="powershell.exe")
    args = parser.parse_args()
    verify(args.previous.resolve(strict=True), args.update.resolve(strict=True), args.manager, args.shell)
