"""Measure five paired cold/hot CLI runs for two explicitly selected recordings."""
import argparse
from collections import defaultdict
from contextlib import suppress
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
import threading
import time

import psutil


def digest(path):
    with path.open("rb") as source:
        return hashlib.file_digest(source, "sha256").hexdigest()


def write_json(path, data):
    path.write_text(json.dumps(data, ensure_ascii=False, indent=2) + "\n", encoding="utf-8")


def disk_bytes(folder):
    total = 0
    for base, _, files in os.walk(folder):
        for name in files:
            with suppress(FileNotFoundError):
                total += (Path(base) / name).stat().st_size
    return total


def timed_call(cmd, env, folder):
    """Only count the invoked process and descendants. Record stage changes on receipt."""
    metrics = dict(rssPeakBytes=0, processPeakCount=0, workDirPeakBytes=disk_bytes(folder))
    start = time.perf_counter()
    stages = []
    stopped = threading.Event()
    with subprocess.Popen(list(map(str, cmd)), env=env, stdin=subprocess.DEVNULL,
                          stdout=subprocess.PIPE, encoding="utf-8") as proc:
        def sample():
            last_disk = 0
            while not stopped.is_set():
                with suppress(psutil.NoSuchProcess):
                    root = psutil.Process(proc.pid)
                    members = [root, *root.children(recursive=True)]
                    rss = 0
                    for member in members:
                        with suppress(psutil.NoSuchProcess):
                            rss += member.memory_info().rss
                    metrics["rssPeakBytes"] = max(metrics["rssPeakBytes"], rss)
                    metrics["processPeakCount"] = max(metrics["processPeakCount"], len(members))
                now = time.monotonic()
                if now - last_disk >= 1:
                    metrics["workDirPeakBytes"] = max(metrics["workDirPeakBytes"], disk_bytes(folder))
                    last_disk = now
                stopped.wait(.25)

        watcher = threading.Thread(target=sample, daemon=True)
        watcher.start()
        final = None
        try:
            for line in proc.stdout:
                event = json.loads(line)
                if event.get("event") == "progress":
                    stage = event.get("stage")
                    if not stages or stages[-1][0] != stage:
                        stages.append((stage, time.perf_counter() - start))
                elif "ok" in event:
                    final = event
            code = proc.wait()
            if code or not final or not final.get("ok"):
                # The public report deliberately omits diagnostic strings containing user paths.
                raise RuntimeError(f"{cmd[1]} failed (exit {code}): {final}")
        finally:
            stopped.set()
            watcher.join()
    elapsed = time.perf_counter() - start
    if metrics["rssPeakBytes"] == 0:
        metrics["rssPeakBytes"] = None
    if metrics["processPeakCount"] == 0:
        metrics["processPeakCount"] = None
    metrics["wallSeconds"] = round(elapsed, 4)
    metrics["workDirPeakBytes"] = max(metrics["workDirPeakBytes"], disk_bytes(folder))
    stages.insert(0, ("startup", 0.0))
    metrics["progressStageSeconds"] = {name: round(sum(
        (stages[i + 1][1] if i + 1 < len(stages) else elapsed) - begin
        for i, (other, begin) in enumerate(stages) if other == name), 4) for name, _ in stages}
    return final, metrics


def check_source(args, path, stream, minutes):
    command = [args.ffprobe, "-v", "error", "-show_format", "-show_streams", "-of", "json", path]
    data = json.loads(subprocess.check_output(command))
    duration = float(data["format"]["duration"])
    if abs(duration - minutes * 60) > 60:
        raise ValueError(f"{minutes}min slot received {duration:.2f}s (tolerance ±60s)")
    tracks = [t["index"] for t in data["streams"] if t["codec_type"] == "audio"]
    if stream not in tracks or not any(t["codec_type"] == "video" for t in data["streams"]):
        raise ValueError(f"{minutes}min slot requires video and selected audio stream {stream}")
    return dict(sha256=digest(path), bytes=path.stat().st_size, durationSeconds=duration,
                audioStreamIndices=tracks, selectedStream=stream)


def round_pair(args, source, stream, minutes, number, folder, results, retain):
    env = dict(os.environ, SMARTCUT_DATABASE=str(folder / "state.db"), HF_HUB_OFFLINE="1",
               TEMP=str(folder), TMP=str(folder), TMPDIR=str(folder))
    media_tools = ["--ffmpeg", args.ffmpeg, "--ffprobe", args.ffprobe]
    row_header = dict(sampleMinutes=minutes, round=number)
    for phase in ("cold", "hot"):
        print(f"{minutes}min round {number} {phase}", flush=True)
        def measure(op, *cmd):
            value, metrics = timed_call([args.cli, *cmd, "--json"], env, folder)
            row = {**row_header, "phase": phase, "operation": op, **metrics}
            results.append(row)
            return value, row

        probe, _ = measure("probe", "probe", "--input", source, "--ffprobe", args.ffprobe)
        duration = probe["media"]["durationSeconds"]
        asr, row = measure("asr", "transcribe", "--input", source, "--stream-index", stream,
                           "--model-dir", args.model_dir, "--python", args.asr_python,
                           "--language", "zh", *media_tools)
        row.update(cached=asr["cached"], sourceDecodes=asr["sourceDecodes"], segments=asr["segmentCount"])
        if asr["cached"] != (phase == "hot") or asr["sourceDecodes"] != (phase == "cold"):
            raise RuntimeError("ASR cache/decode contract failed")
        doc = json.loads(Path(asr["transcriptPath"]).read_text(encoding="utf-8"))
        speech = [{k: seg[k] for k in ("startMs", "endMs")} for seg in doc["segments"]]
        if not speech:
            raise ValueError("no transcribed speech on the selected track")
        request = folder / "request.json"
        for percent in ([45, 60] if phase == "hot" else [60]):
            write_json(request, dict(durationMs=round(duration * 1000), speech=speech, targetPercent=percent))
            plan, stat = measure(f"plan{percent}", "suggest-plan", "--request", request)
            stat["actualMs"] = plan["suggestion"]["actualMs"]
        keep = [dict(startSeconds=r["startMs"] / 1000, endSeconds=r["endMs"] / 1000)
                for r in plan["suggestion"]["keep"]]
        output = folder / f"{phase}.mp4"
        subtitle = output.with_suffix(".srt")
        edit = dict(schemaVersion=3, jobId=f"{phase}-{number}", sourcePath=str(source),
                    durationSeconds=duration, outputPath=str(output), srtPath=str(subtitle),
                    keep=keep, analysisAudioStreamIndex=stream,
                    subtitles=[dict(startSeconds=s["startMs"]/1000, endSeconds=s["endMs"]/1000,
                                    text=s["text"]) for s in doc["segments"]])
        plan_file = folder / "export.json"
        write_json(plan_file, edit)
        exported, stat = measure("export", "export", "--plan", plan_file, *media_tools)
        if not exported["validated"]:
            raise ValueError("export failed verification")
        stat.update(outputSeconds=exported["durationSeconds"], outputBytes=output.stat().st_size,
                    video=[{k: v for k, v in t.items() if k != "title"} for t in exported["videoStreams"]],
                    audio=[{k: v for k, v in t.items() if k != "title"} for t in exported["audioStreams"]])
        if retain and phase == "hot":
            # Keep one deliverable per recording for blind review. Omit source paths and transcript from the manifest.
            review = args.output / f"review-{minutes}min"
            review.mkdir()
            write_json(review / "keep.json", keep)
            output.replace(review / "review.mp4")
            subtitle.replace(review / "review.srt")
        else:
            output.unlink()
            subtitle.unlink()


def main():
    ap = argparse.ArgumentParser(description=__doc__)
    ap.add_argument("--sample30", required=True, type=Path)
    ap.add_argument("--sample120", required=True, type=Path)
    ap.add_argument("--track30", required=True, type=int, help="global ffprobe audio stream index")
    ap.add_argument("--track120", required=True, type=int)
    ap.add_argument("--model-dir", required=True, type=Path)
    ap.add_argument("--asr-python", default=sys.executable)
    ap.add_argument("--cli", required=True, type=Path)
    ap.add_argument("--ffmpeg", default="ffmpeg")
    ap.add_argument("--ffprobe", default="ffprobe")
    ap.add_argument("--output", required=True, type=Path, help="new folder on test volume")
    ap.add_argument("--machine", required=True, help="machine/CPU/disk/power-profile label without personal data")
    args = ap.parse_args()
    args.cli = args.cli.resolve(strict=True)
    args.model_dir = args.model_dir.resolve(strict=True)
    for name in ("asr_python", "ffmpeg", "ffprobe"):
        resolved = shutil.which(getattr(args, name))
        if not resolved:
            ap.error(f"missing executable for {name}")
        setattr(args, name, resolved)
    samples = [(30, args.sample30.resolve(strict=True), args.track30),
               (120, args.sample120.resolve(strict=True), args.track120)]
    args.output = args.output.resolve()
    if args.output.exists():
        ap.error("--output must be new")
    sources = {n: check_source(args, path, track, n) for n, path, track in samples}
    model_files = [p for p in args.model_dir.iterdir() if p.is_file()
                   and p.name in {"model.bin", "config.json", "tokenizer.json", "vocabulary.json",
                                  "vocabulary.txt", "preprocessor_config.json"}]
    def version(tool):
        return subprocess.check_output([tool, "-version"], text=True, encoding="utf-8").splitlines()[0]
    metadata = dict(schema=1, machine=args.machine, os=platform.platform(), cpu=platform.processor(),
                    logicalCpus=psutil.cpu_count(), ramBytes=psutil.virtual_memory().total,
                    python=platform.python_version(), psutil=psutil.__version__, cliHash=digest(args.cli),
                    ffmpeg=version(args.ffmpeg), ffprobe=version(args.ffprobe),
                    asrPackages=subprocess.check_output([args.asr_python, "-c",
                        "import importlib.metadata as m; print(m.version('faster-whisper'),m.version('ctranslate2'))"],
                        text=True).strip(), sources=sources, models={p.name:digest(p) for p in sorted(model_files)},
                    coldDefinition="fresh SmartCut database and evidence cache each pair, OS file cache uncontrolled",
                    targetPercent=60, wallClock="progress event receipt", rssSampleMs=250, diskSampleMs=1000)
    args.output.mkdir(parents=True)
    rows = []
    write_json(args.output / "environment.json", metadata)
    for minutes, source, stream in samples:
        for index in range(1, 6):
            try:
                with tempfile.TemporaryDirectory(prefix=f"work-{minutes}-{index}-", dir=args.output) as temp:
                    round_pair(args, source, stream, minutes, index, Path(temp), rows, index == 5)
            finally:
                write_json(args.output / "runs.json", rows)
    groups = defaultdict(list)
    for row in rows:
        groups[(row["sampleMinutes"], row["phase"], row["operation"])].append(row["wallSeconds"])
    write_json(args.output / "medians.json", [
        dict(sampleMinutes=n, phase=p, operation=op, runs=len(vals), medianWallSeconds=statistics.median(vals))
        for (n, p, op), vals in groups.items()])
    print(f"10 cold/hot pairs complete. Reports: {args.output}")


if __name__ == "__main__":
    main()
