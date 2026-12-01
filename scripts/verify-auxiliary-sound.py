"""Verify decoded evidence, source-aligned listening, candidate protection and track changes."""
import argparse
from array import array
import json
import math
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import wave


ROOT = Path(__file__).resolve().parents[1]


def tone(path, duration, frequency, spans):
    rate = 16000
    pcm = array("h", (int(8000 * math.sin(2 * math.pi * frequency * i / rate))
                      if any(a <= i / rate < b for a, b in spans) else 0 for i in range(round(rate * duration))))
    if sys.byteorder != "little":
        pcm.byteswap()
    with wave.open(str(path), "wb") as writer:
        writer.setparams((1, 2, rate, 0, "NONE", ""))
        writer.writeframes(pcm.tobytes())


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--cli", required=True, type=Path)
    args = parser.parse_args()
    cli = args.cli.resolve(strict=True)
    with tempfile.TemporaryDirectory(prefix="SmartCut 声音验收 ") as directory:
        root = Path(directory)
        env = dict(os.environ, SMARTCUT_DATABASE=str(root / "state.db"))
        # Auxiliary media begins two seconds after the video and ends before the voice track.
        voice, game, movie = root / "人声.wav", root / "游戏.wav", root / "双轨.mkv"
        tone(voice, 6, 440, [(0, 1), (5, 6)])
        tone(game, 2.4, 880, [(0, .9), (1.1, 2.4)])
        subprocess.run(["ffmpeg", "-nostdin", "-v", "error", "-f", "lavfi", "-i", "color=s=64x64:d=6:r=5",
                        "-i", voice, "-itsoffset", "2", "-i", game, "-map", "0:v", "-map", "1:a", "-map", "2:a",
                        "-c:v", "ffv1", "-c:a", "pcm_s16le", movie], check=True, timeout=30)

        def call(*argv, ok=True, stdin=b""):
            result = subprocess.run([cli, *map(str, argv)], input=stdin, capture_output=True, env=env, timeout=30)
            reply = json.loads(result.stdout.decode("utf-8").splitlines()[-1])
            assert result.returncode == (0 if ok else 2) and reply["ok"] == ok, reply
            return reply

        def analyze(primary, *extra, **kwargs):
            return call("analyze-audio", "--input", movie, "--stream-index", primary, *extra, **kwargs)

        def aux(primary, secondary, role):
            return analyze(primary, "--aux-stream-index", secondary, "--aux-role", role)["analysis"]

        single = analyze(1)["analysis"]
        assert "auxiliary" not in single
        pair = aux(1, 2, "game")
        assert pair["intervals"] == single["intervals"]
        evidence = pair["auxiliary"]
        assert evidence["streamIndex"] == 2 and evidence["role"] == "game" and evidence["minimumQuietMs"] == 50

        def check_spans(rows, expected):
            assert len(rows) == len(expected), rows
            for row, (start, end) in zip(rows, expected):
                assert abs(row["startMs"] - start) <= 4 and abs(row["endMs"] - end) <= 4, rows

        check_spans(evidence["protected"], [(2000, 2900), (3100, 4400)])
        check_spans(aux(2, 1, "music")["auxiliary"]["protected"], [(0, 1000), (5000, 6000)])
        assert aux(1, 2, "action")["auxiliary"]["protected"] == evidence["protected"]
        analyze(1, "--aux-stream-index", 1, "--aux-role", "game", ok=False)
        analyze(1, "--aux-stream-index", 0, "--aux-role", "game", ok=False)
        analyze(1, "--aux-stream-index", 2, ok=False)
        assert "取消" in analyze(1, "--aux-stream-index", 2, "--aux-role", "action", ok=False, stdin=b"cancel\n")["error"]["message"]
        assert analyze(1)["analysis"] == single

        request = root / "candidate.json"
        manual = {"startMs": 4650, "endMs": 4850}

        def plan(extra):
            data = dict(durationMs=6000, targetPercent=15,
                        speech=[dict(startMs=0, endMs=1000), dict(startMs=5000, endMs=6000)],
                        quiet=[{k: row[k] for k in ("startMs", "endMs")} for row in single["intervals"] if row["kind"] == "silence"],
                        locked=[manual, *extra])
            request.write_text(json.dumps(data), encoding="utf-8")
            return call("suggest-plan", "--request", request)["suggestion"]

        def kept(result, ms):
            return any(row["startMs"] <= ms < row["endMs"] for row in result["keep"])

        plain, protected = plan([]), plan(evidence["protected"])
        assert kept(plain, 4750) and kept(protected, 4750)
        assert all(not kept(plain, ms) and kept(protected, ms) for ms in (2200, 2800, 3200, 4350))
        assert not kept(protected, 3000)

        for stream, audible in [(evidence["streamIndex"], True), (1, False)]:
            preview = call("audio-preview", "--input", movie, "--stream-index", stream, "--start-ms", 2200, "--duration-ms", 300)["preview"]
            path = Path(preview["path"])
            try:
                channels = array("h")
                with wave.open(str(path), "rb") as reader:
                    assert reader.getsampwidth() == 2
                    channels.frombytes(reader.readframes(reader.getnframes()))
                if sys.byteorder != "little":
                    channels.byteswap()
                assert (max(map(abs, channels)) > 1000) == audible
            finally:
                path.unlink()

        if sys.platform == "win32":
            subprocess.run(["dotnet", "run", "--project", ROOT / "tests/desktop-layout/DesktopLayout.csproj",
                            "-c", "Release", "--", "sound", cli, movie], check=True, timeout=120, env=env)
        print("Decoded source time, auxiliary previews, preserved action and manual lock, track switching and cancellation passed.")


if __name__ == "__main__":
    main()
