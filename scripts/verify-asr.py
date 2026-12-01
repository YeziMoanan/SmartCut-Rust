"""Windows ASR smoke test using two locally synthesized Chinese speech tracks.

Build smartcut-cli, install ai-worker/requirements.txt in a Python environment,
then run with that Python: python scripts/verify-asr.py --model-dir C:\\models\\large-v3
Requires Windows PowerShell with a zh-CN desktop voice, ffmpeg and ffprobe.
Each run uses a new temporary SQLite database. No weights are downloaded.
"""

import argparse
import base64
from contextlib import closing
import json
import os
from pathlib import Path
import shutil
import sqlite3
import subprocess
import sys
import tempfile
import threading
import time


SPEECH = """
$ErrorActionPreference = 'Stop'
$ProgressPreference = 'SilentlyContinue'
Add-Type -AssemblyName System.Speech
$speaker = New-Object System.Speech.Synthesis.SpeechSynthesizer
try {
    $voice = $speaker.GetInstalledVoices() | Where-Object { $_.Enabled -and $_.VoiceInfo.Culture.Name -eq 'zh-CN' } | Select-Object -First 1
    if (!$voice) { throw 'Install a zh-CN Windows desktop voice to generate the test audio.' }
    $speaker.SelectVoice($voice.VoiceInfo.Name)
    $speaker.Rate = -1
    $speaker.SetOutputToWaveFile((Join-Path $env:SMARTCUT_FIXTURE 'a1.wav'))
    $speaker.Speak('这是一段声音测试。今天我们去公园看花。')
    $speaker.SetOutputToNull()
    $speaker.SetOutputToWaveFile((Join-Path $env:SMARTCUT_FIXTURE 'a2.wav'))
    $speaker.Speak('这是一段语音测试。明天我们要坐火车去北京。')
} finally { $speaker.Dispose() }
"""


def require(condition, reason):
    if not condition:
        raise RuntimeError(reason)


def create_fixture(directory, ffmpeg):
    encoded = base64.b64encode(SPEECH.encode("utf-16-le")).decode("ascii")
    subprocess.run(
        ["powershell.exe", "-NoProfile", "-NonInteractive", "-EncodedCommand", encoded],
        env={**os.environ, "SMARTCUT_FIXTURE": str(directory)}, check=True, timeout=60,
    )
    media = directory / "双轨 口播.mkv"
    subprocess.run([
        ffmpeg, "-nostdin", "-v", "error", "-f", "lavfi", "-i", "color=s=160x90:r=10:d=12",
        "-i", directory / "a1.wav", "-itsoffset", "2", "-i", directory / "a2.wav",
        "-map", "0:v", "-map", "1:a", "-map", "2:a", "-c:v", "ffv1", "-c:a", "pcm_s16le",
        "-ar", "16000", "-ac", "1", media,
    ], check=True, timeout=60)
    return media


def run_cli(args, db_path, source, stream, *, language="zh", model=None, cancel=False, cache_only=False):
    command = [args.cli, "transcribe", "--input", source, "--stream-index", str(stream),
               "--model-dir", model or args.model_dir, "--python",
               (db_path.parent / "nonexistent-python.exe") if cache_only else args.python,
               "--ffmpeg", args.ffmpeg, "--ffprobe", args.ffprobe, "--language", language, "--json"]
    if cache_only:
        command.append("--cache-only")
    environment = {**os.environ, "SMARTCUT_DATABASE": str(db_path), "HF_HUB_OFFLINE": "1"}
    # Stderr is diagnostic output; don't leave a pipe undrained during inference.
    start = time.monotonic()
    with subprocess.Popen(command, env=environment, stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                          encoding="utf-8") as proc:
        deadline = threading.Timer(600, proc.kill)
        deadline.start()
        final = None
        sent = None
        try:
            for line in proc.stdout:
                event = json.loads(line)
                if event.get("event") == "progress":
                    require(not cache_only, f"cache-only attempted to process media: {event}")
                    if cancel and sent is None and event["stage"] == "transcribing":
                        sent = time.monotonic()
                        proc.stdin.write("cancel\n")
                        proc.stdin.flush()
                else:
                    final = event
            code = proc.wait(timeout=15)
        finally:
            deadline.cancel()
    require(final is not None, "CLI exited without a final JSON result")
    stop = time.monotonic()
    print(f"stream={stream} language={language} exit={code} elapsed={stop-start:.2f}s", flush=True)
    if cancel:
        require(sent is not None, "worker did not reach inference before exit")
        print(f"cancel-to-exit={stop-sent:.3f}s", flush=True)
    require((code == 0) == (final.get("ok") is True), f"unexpected exit status: {final}")
    return final


def check_transcript(reply, phrase, min_start):
    require(reply.get("ok") and reply.get("cached") is False, f"expected new evidence: {reply}")
    doc = json.loads(Path(reply["transcriptPath"]).read_text(encoding="utf-8"))
    segments = doc["segments"]
    text = "".join(segment["text"] for segment in segments)
    words = [word for segment in segments for word in segment["words"]]
    require(phrase in text, f"expected '{phrase}' on this track, got '{text}'")
    require(words and segments[0]["startMs"] >= min_start, f"incorrect source timing: {segments}")
    require(all(0 <= word["startMs"] < word["endMs"] <= doc["durationMs"] for word in words),
            "word outside the selected audio timeline")
    print(f"text={text} first={segments[0]['startMs']}ms words={len(words)}", flush=True)


def verify(args, directory):
    db_path = directory / "state.db"
    media = create_fixture(directory, args.ffmpeg)
    invalid = run_cli(args, db_path, media, 0)
    require(invalid.get("ok") is False and "音轨" in invalid["error"]["message"], f"unexpected invalid stream response: {invalid}")
    broken = directory / "incomplete-model"
    broken.mkdir()
    (broken / "config.json").write_text("{}", encoding="utf-8")
    miss = run_cli(args, db_path, media, 2, cache_only=True)
    require(miss.get("ok") and miss.get("cached") is False and "transcriptPath" not in miss, f"unexpected cache miss: {miss}")
    a2 = run_cli(args, db_path, media, 2)
    check_transcript(a2, "北京", 1500)
    require(a2["sourceDecodes"] == 1 and not a2["pcmReused"], "cold track did not decode once")
    hot = run_cli(args, db_path, media, 2)
    require(hot.get("cached") is True and hot["cacheKey"] == a2["cacheKey"], "repeated evidence missed cache")
    cached = run_cli(args, db_path, media, 2, cache_only=True)
    require(cached.get("cached") and cached.get("transcriptPath") == hot["transcriptPath"], "cache-only lookup did not return evidence")
    a1 = run_cli(args, db_path, media, 1)
    check_transcript(a1, "看花", 0)
    require(a1["sourceDecodes"] == 1, "new track reused another track's PCM")
    require(run_cli(args, db_path, media, 1, model=broken).get("ok") is False, "accepted incomplete model")
    auto = run_cli(args, db_path, media, 2, language="auto")
    check_transcript(auto, "北京", 1500)
    require(auto["pcmReused"] and auto["sourceDecodes"] == 0, "language change decoded cached PCM")
    require(auto["language"] == "zh", f"unexpected detected language: {auto['language']}")
    require(len({a1["cacheKey"], a2["cacheKey"], auto["cacheKey"]}) == 3, "wrong cache identity")
    copy = directory / "cancel.mkv"
    shutil.copyfile(media, copy)
    cancelled = run_cli(args, db_path, copy, 1, cancel=True)
    require(cancelled.get("error", {}).get("code") == "cancelled", f"unexpected cancellation: {cancelled}")
    with closing(sqlite3.connect(db_path)) as db:
        state = db.execute("SELECT status, result_path FROM transcripts WHERE source_path LIKE ?",
                           ("%cancel.mkv",)).fetchall()
        require(state == [("cancelled", None)], f"unexpected cancelled state: {state}")
    cache = db_path.parent / "cache/transcripts"
    leftovers = [item.name for item in cache.iterdir() if item.name.startswith(".")]
    require(not leftovers, f"temporary ASR files remain: {leftovers}")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--model-dir", required=True, type=Path, help="installed multilingual CT2 model directory")
    parser.add_argument("--cli", type=Path, default=Path(__file__).resolve().parents[1] / "target/debug/smartcut-cli.exe")
    parser.add_argument("--python", default=sys.executable, help="Python with ai-worker/requirements.txt installed")
    parser.add_argument("--ffmpeg", default="ffmpeg")
    parser.add_argument("--ffprobe", default="ffprobe")
    args = parser.parse_args()
    require(os.name == "nt", "this fixture generator uses Windows desktop speech synthesis")
    require(args.model_dir.is_dir(), "supply an existing local CTranslate2 model with --model-dir")
    args.model_dir = args.model_dir.resolve()
    for tool in ("ffmpeg", "ffprobe"):
        resolved = shutil.which(getattr(args, tool))
        require(resolved, f"could not find {tool}")
        setattr(args, tool, resolved)
    with tempfile.TemporaryDirectory(prefix="smartcut-asr-smoke-") as directory:
        verify(args, Path(directory))
    print("ASR smoke passed.")


if __name__ == "__main__":
    main()
