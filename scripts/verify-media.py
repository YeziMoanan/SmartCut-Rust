"""Exercise the public CLI with real, generated video and two distinguishable audio tracks."""

import argparse
from array import array
import hashlib
import json
import math
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile
import time


def run(*args, env=None):
    proc = subprocess.run(args, capture_output=True, env=env, timeout=240)
    if proc.returncode:
        raise RuntimeError((proc.stderr + proc.stdout)[-5000:].decode("utf-8", "replace"))
    return proc.stdout


def fixture(ffmpeg, path, duration, rate, vfr=False):
    # Lossless PCM leaves source samples at the exact declared timeline origin.
    args = [ffmpeg, "-hide_banner", "-loglevel", "error", "-f", "lavfi", "-i",
            f"testsrc2=size=160x90:rate={rate}:duration={duration}"]
    for frequency in (440, 880):
        args += ["-f", "lavfi", "-i", f"sine=f={frequency}:r=48000:d={duration}"]
    args += ["-map", "0:v", "-map", "1:a", "-map", "2:a"]
    if vfr:
        args += ["-vf", r"select='not(mod(n,2))+lt(mod(n,9),3)'", "-fps_mode", "vfr"]
    run(*args, "-c:v", "libx264", "-bf", "0", "-c:a", "pcm_s16le", path)


def frame_times(probe, path):
    data = json.loads(run(probe, "-v", "error", "-select_streams", "v:0",
                          "-show_frames", "-show_entries", "frame=best_effort_timestamp_time",
                          "-of", "json", path))
    return [float(frame["best_effort_timestamp_time"]) for frame in data["frames"]]


def verify_audio(ffmpeg, video, track, frequency, seams):
    rate = 48000
    data = array("h")
    data.frombytes(run(ffmpeg, "-v", "error", "-i", video, "-map", f"0:a:{track}",
                       "-ar", str(rate), "-ac", "1", "-f", "s16le", "-"))
    if sys.byteorder != "little":
        data.byteswap()
    # Each 25 ms window holds exactly 11 or 22 cycles. Test both sides of every join
    # independently, including the middle of short retained ranges and the file ends.
    size = rate // 40
    cos = [math.cos(2 * math.pi * frequency * i / rate) for i in range(size)]
    sin = [math.sin(2 * math.pi * frequency * i / rate) for i in range(size)]
    for t in sorted(set(seams)):
        start = round(t * rate)
        samples = data[start:start + size]
        if len(samples) != size:
            raise AssertionError(f"missing audio near {t:.3f}s on A{track + 1}")
        energy = sum(v * v for v in samples)
        tone = sum(v * c for v, c in zip(samples, cos)) ** 2
        tone += sum(v * s for v, s in zip(samples, sin)) ** 2
        if energy < size * 100**2 or 2 * tone / (size * energy) < 0.78:
            raise AssertionError(f"A{track + 1}: lost {frequency} Hz near {t:.3f}s")


def verify_cancel(args, root, plan_path):
    plan = json.loads(plan_path.read_text(encoding="utf-8"))
    output, subtitle = root / "cancel.mp4", root / "cancel.srt"
    plan.update(jobId="media-cancellation", outputPath=str(output), srtPath=str(subtitle))
    request = root / "cancel.json"
    request.write_text(json.dumps(plan), encoding="utf-8")
    env = {**os.environ, "SMARTCUT_DATABASE": str(root / "state.db")}
    # Wait for the child to create its MP4 container before requesting cancellation.
    command = [args.cli, "export", "--plan", request, "--ffmpeg", args.ffmpeg,
               "--ffprobe", args.ffprobe, "--json"]
    with subprocess.Popen(command, stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                          stderr=subprocess.PIPE, env=env) as proc:
        start = time.monotonic()
        while not any(root.glob(".cancel.*.part.mp4")):
            if proc.poll() is not None:
                raise AssertionError("render ended before cancellation probe")
            if time.monotonic() - start > 30:
                proc.kill()
                raise AssertionError("render did not start within 30 seconds")
            time.sleep(0.01)
        began = time.monotonic()
        stdout, _ = proc.communicate(input=b"cancel\n", timeout=5)
        elapsed = time.monotonic() - began
        if proc.returncode == 0 or json.loads(stdout.splitlines()[-1]).get("ok") is not False:
            raise AssertionError("cancelled export did not return a terminal error")
    if output.exists() or subtitle.exists() or list(root.glob(".cancel.*.part.*")):
        raise AssertionError("cancelled export left a delivery or a partial artifact")
    result = json.loads(run(args.cli, "list-jobs", "--json", env=env))
    if not any(j["jobId"] == plan["jobId"] and j["status"] == "cancelled" for j in result["jobs"]):
        raise AssertionError("cancelled job not persisted")
    row = dict(case="cancel-render", seconds=round(elapsed, 3), cleaned=True)
    print(json.dumps(row), flush=True)
    return row


def verify_delivery(args, root):
    source = root / "two-cuts.mp4"
    original_hash = hashlib.sha256(source.read_bytes()).digest()
    music = root / "配乐.wav"
    run(args.ffmpeg, "-v", "error", "-f", "lavfi", "-i", "sine=f=660:r=48000:d=1", music)
    folder = root / "交付包"
    env = {**os.environ, "SMARTCUT_DATABASE": str(root / "state.db")}
    command = [args.cli, "delivery", "--id", "two-cuts", "--directory", folder, "--stems", "true",
               "--bgm", music, "--bgm-db", "-6", "--normalize", "true", "--burn", "true",
               "--ffmpeg", args.ffmpeg, "--ffprobe", args.ffprobe]
    result = json.loads(run(*command, env=env).splitlines()[-1])
    for track, frequency in enumerate((440, 880)):
        verify_audio(args.ffmpeg, folder / f"A{track + 1}.wav", 0, frequency, [0.1, 3.8])
    video = folder / "delivery.mp4"
    if len(frame_times(args.ffprobe, video)) != 120 or len(result["delivery"]["files"]) != 3:
        raise AssertionError("invalid delivery layout")
    data = array("h")
    data.frombytes(run(args.ffmpeg, "-v", "error", "-ss", "3", "-i", video, "-map", "0:a:0",
                       "-t", "0.1", "-ar", "48000", "-ac", "1", "-f", "s16le", "-"))
    if sys.byteorder != "little":
        data.byteswap()
    for frequency in (440, 660, 880):
        projection = sum(v * math.cos(2 * math.pi * frequency * i / 48000) for i, v in enumerate(data)) ** 2
        projection += sum(v * math.sin(2 * math.pi * frequency * i / 48000) for i, v in enumerate(data)) ** 2
        if 2 * projection / (len(data) * sum(v*v for v in data)) < 0.05:
            raise AssertionError(f"mixed audio missing {frequency} Hz at 3 seconds")
    if hashlib.sha256(source.read_bytes()).digest() != original_hash:
        raise AssertionError("delivery modified original")
    repeat = subprocess.run(command, capture_output=True, env=env, timeout=15)
    if repeat.returncode == 0:
        raise AssertionError("delivery accepted an existing directory")
    # Change the editable draft after export. The derived version must still
    # fade at the seam in the committed video, with identical frame timestamps.
    modified = json.loads((root / "two-cuts.json").read_text(encoding="utf-8"))
    modified["keep"] = [{"startSeconds": 0, "endSeconds": 5}]
    modified["subtitles"] = []
    new_plan = root / "later-draft.json"
    new_plan.write_text(json.dumps(modified), encoding="utf-8")
    run(args.cli, "save-plan", "--plan", new_plan, "--json", env=env)
    fade_dir = root / "淡黑"
    fade = json.loads(run(args.cli, "delivery", "--id", "two-cuts", "--fade", "true",
                          "--directory", fade_dir, "--ffmpeg", args.ffmpeg, "--ffprobe",
                          args.ffprobe, env=env).splitlines()[-1])
    faded = fade_dir / "delivery.mp4"
    if fade["delivery"]["fadeSeamsSeconds"] != [2.0] or frame_times(args.ffprobe, source) != frame_times(args.ffprobe, faded):
        raise AssertionError("transition did not preserve the frozen timeline")
    def brightness(path, time):
        pixels = run(args.ffmpeg, "-v", "error", "-ss", str(time), "-i", path, "-frames:v",
                     "1", "-vf", "format=gray", "-f", "rawvideo", "-")
        return sum(pixels) / len(pixels)
    for t in (1.5, 2.5):
        if abs(brightness(source, t) - brightness(faded, t)) > 2:
            raise AssertionError("transition modified frames outside the seam window")
    dark = brightness(faded, 2.0)
    shoulder = brightness(faded, 1.9)
    if not (dark < 4 and 15 < shoulder < 0.75 * brightness(source, 1.9)):
        raise AssertionError(f"transition luminance curve incorrect: center={dark:.1f}, shoulder={shoulder:.1f}")
    for track, freq in enumerate((440, 880)):
        verify_audio(args.ffmpeg, faded, track, freq, [1.975, 2.0])
    if "00:00:02,000 --> 00:00:02,100" not in (root / "two-cuts.srt").read_text(encoding="utf-8-sig"):
        raise AssertionError("frozen subtitle clock lost")
    row = dict(case="delivery", stems=2, mixedAudioTracks=1, frames=120)
    print(json.dumps(row), flush=True)
    return row


def verify_case(args, root, source, name, keep, expect_frames, expected_duration=None, delayed=False):
    output = root / f"{name}.mp4"
    srt = root / f"{name}.srt"
    plan = root / f"{name}.json"
    env = {**os.environ, "SMARTCUT_DATABASE": str(root / "state.db")}
    probed = json.loads(run(args.cli, "probe", "--input", source, "--ffprobe", args.ffprobe, "--json", env=env))
    duration = probed["media"]["durationSeconds"]
    times = [0.0]
    for start, end in keep:
        times.append(times[-1] + end - start)
    cue_start = keep[-1][0]
    cue_end = min(keep[-1][1], cue_start + 0.1)
    plan.write_text(json.dumps({
        "schemaVersion": 3, "jobId": name, "sourcePath": str(source), "durationSeconds": duration,
        "outputPath": str(output), "srtPath": str(srt), "outputAudioStreamIndices": [1, 2],
        "analysisAudioStreamIndex": 2,
        "keep": [{"startSeconds": a, "endSeconds": b} for a, b in keep],
        "subtitles": [{"startSeconds": cue_start, "endSeconds": cue_end, "text": "同步"}]
    }), encoding="utf-8")
    start = time.perf_counter()
    events = run(args.cli, "export", "--plan", plan, "--ffmpeg", args.ffmpeg,
                 "--ffprobe", args.ffprobe, "--json", env=env).splitlines()
    elapsed = time.perf_counter() - start
    result = json.loads(events[-1])
    if result.get("status") != "completed" or len(result["audioStreams"]) != 2:
        raise AssertionError(result)
    pts = frame_times(args.ffprobe, output)
    if len(pts) != expect_frames:
        raise AssertionError(f"{name}: expected {expect_frames} frames, decoded {len(pts)}")
    if abs(result["durationSeconds"] - (expected_duration or times[-1])) > 0.075:
        raise AssertionError(f"{name}: unexpected duration {result['durationSeconds']}")
    windows = [0.025, times[-1] - 0.05]
    for seam in times[1:-1]:
        windows.extend((seam - 0.025, seam))
    for track, freq in enumerate((440, 880)):
        if delayed and track == 1:
            # The second track starts at source second 2. In [1,3)+[8,10)
            # its first second is absent and belongs to the silence on the output clock.
            silence = array("h")
            silence.frombytes(run(args.ffmpeg, "-v", "error", "-ss", "0.1", "-i", output,
                                  "-t", "0.65", "-map", "0:a:1", "-f", "s16le", "-"))
            if not silence or max(abs(v) for v in silence) > 20:
                raise AssertionError("delayed track started too early")
            verify_audio(args.ffmpeg, output, track, freq, [1.05, 1.975, 2.0, 3.95])
        else:
            verify_audio(args.ffmpeg, output, track, freq, windows)
    cue_ms = round(times[-2] * 1000)
    stamp = f"00:00:{cue_ms // 1000:02d},{cue_ms % 1000:03d}"
    if stamp not in srt.read_text(encoding="utf-8-sig"):
        raise AssertionError(f"{name}: missing mapped subtitle {stamp}")
    row = dict(case=name, frames=len(pts), duration=result["durationSeconds"],
               seconds=round(elapsed, 3), toneWindowsPerTrack=len(set(windows)))
    print(json.dumps(row), flush=True)
    return row


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--cli", required=True)
    parser.add_argument("--ffmpeg", default="ffmpeg")
    parser.add_argument("--ffprobe", default="ffprobe")
    parser.add_argument("--report", type=Path)
    args = parser.parse_args()
    args.ffmpeg = shutil.which(args.ffmpeg) or args.ffmpeg
    args.ffprobe = shutil.which(args.ffprobe) or args.ffprobe
    results = []
    with tempfile.TemporaryDirectory(prefix="SmartCut 中文 media ") as temp:
        root = Path(temp)
        short = root / "双轨 12s.mov"
        fixture(args.ffmpeg, short, 12, "30")
        keep = [(1, 3), (8, 10)]
        results.append(verify_case(args, root, short, "two-cuts", keep, 120))
        results.append(verify_delivery(args, root))
        long = root / "双轨 40s.mov"
        fixture(args.ffmpeg, long, 40, "30")
        for count in (10, 50, 100, 200):
            keep = [(i * 40 / count, (i * 40 + 20) / count) for i in range(count)]
            results.append(verify_case(args, root, long, f"cuts-{count}", keep, 600))
        results.append(verify_cancel(args, root, root / "cuts-200.json"))
        for name, rate, vfr in (("ntsc", "30000/1001", False), ("vfr", "30", True)):
            path = root / f"{name}.mov"
            fixture(args.ffmpeg, path, 12, rate, vfr)
            keep = [(1, 3), (8, 10)]
            expected = sum(any(a <= t < b for a, b in keep) for t in frame_times(args.ffprobe, path))
            results.append(verify_case(args, root, path, name, keep, expected))
        shifted = root / "shifted.mov"
        run(args.ffmpeg, "-v", "error", "-i", short, "-map", "0", "-c", "copy",
            "-output_ts_offset", "5", shifted)
        results.append(verify_case(args, root, shifted, "shifted-pts", [(1, 3), (8, 10)], 120))
        delayed = root / "delayed-a2.mov"
        run(args.ffmpeg, "-v", "error", "-i", short, "-itsoffset", "2", "-i", short,
            "-map", "0:v", "-map", "0:a:0", "-map", "1:a:1", "-c", "copy", "-t", "12", delayed)
        results.append(verify_case(args, root, delayed, "delayed-a2", [(1, 3), (8, 10)], 120, delayed=True))
    if args.report:
        args.report.write_text(json.dumps(results, indent=2) + "\n", encoding="utf-8")


if __name__ == "__main__":
    main()
