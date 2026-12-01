"""Offline, CPU-only faster-whisper worker for SmartCut-Rust."""

from __future__ import annotations

import argparse
import json
import math
import os
from importlib.metadata import version
from pathlib import Path
import sys
import wave


PROTOCOL_VERSION = 1
RESULT_SCHEMA_VERSION = 1


def emit(event: str, **fields: object) -> None:
    payload = {"protocolVersion": PROTOCOL_VERSION, "event": event, **fields}
    print(json.dumps(payload, ensure_ascii=False, separators=(",", ":")), flush=True)


def timestamp_ms(value: float, duration_ms: int) -> int:
    if not math.isfinite(value) or value < 0:
        raise ValueError("模型返回了无效的时间戳")
    # Whisper timestamps can land a few milliseconds beyond the decoded end.
    return min(duration_ms, max(0, round(value * 1000)))


def wav_duration_ms(path: Path) -> int:
    with wave.open(str(path), "rb") as source:
        if source.getnchannels() != 1 or source.getframerate() != 16000 or source.getsampwidth() != 2:
            raise ValueError("预处理音频必须是 16 kHz 单声道 PCM16 WAV")
        frames = source.getnframes()
        rate = source.getframerate()
    duration = round(frames * 1000 / rate)
    if duration <= 0:
        raise ValueError("素材没有可转写的音频帧")
    return duration


def transcribe(audio_path: Path, model_dir: Path, output_path: Path, language: str | None) -> None:
    if not audio_path.is_file():
        raise FileNotFoundError(f"找不到待转写音频：{audio_path}")
    if not model_dir.is_dir():
        raise FileNotFoundError(f"本地模型目录不存在：{model_dir}")
    if not model_dir.is_absolute():
        raise ValueError("模型目录必须是绝对路径")
    if not (model_dir / "tokenizer.json").is_file():
        raise ValueError("本地模型缺少 tokenizer.json；请补齐离线模型文件。")

    duration_ms = wav_duration_ms(audio_path)
    emit("progress", stage="loading_model", progress=0.0, message="正在载入本地语音模型")

    try:
        from faster_whisper import WhisperModel
    except ImportError as error:
        raise RuntimeError(
            "当前 Python 环境没有安装 faster-whisper。请按使用指南安装 ai-worker/requirements.txt。"
        ) from error

    for package, expected in (("faster-whisper", "1.1.1"), ("ctranslate2", "4.5.0")):
        installed = version(package)
        if installed != expected:
            raise RuntimeError(f"需要 {package} {expected}，当前为 {installed}。请安装 ai-worker/requirements.txt。")

    # CTranslate2's Windows file reader expects a traditional drive or UNC path.
    native_path = str(model_dir)
    if os.name == "nt" and native_path.startswith("\\\\?\\UNC\\"):
        native_path = "\\\\" + native_path[8:]
    elif os.name == "nt" and native_path.startswith("\\\\?\\"):
        native_path = native_path[4:]
    cpu_count = os.cpu_count() or 1
    model = WhisperModel(
        native_path,
        device="cpu",
        compute_type="int8",
        cpu_threads=max(1, min(cpu_count, 8)),
        num_workers=1,
        local_files_only=True,
    )
    emit("progress", stage="transcribing", progress=0.05, message="模型已载入，正在识别音轨")

    segments, info = model.transcribe(
        str(audio_path),
        language=language,
        word_timestamps=True,
        vad_filter=True,
        condition_on_previous_text=True,
    )

    output_segments: list[dict[str, object]] = []
    last_reported = 0.0
    for segment in segments:
        start_ms = timestamp_ms(float(segment.start), duration_ms)
        end_ms = timestamp_ms(float(segment.end), duration_ms)
        if end_ms <= start_ms:
            continue

        words: list[dict[str, object]] = []
        for word in segment.words or []:
            word_start = timestamp_ms(float(word.start), duration_ms)
            word_end = timestamp_ms(float(word.end), duration_ms)
            if word_end <= word_start:
                continue
            probability = float(word.probability) if word.probability is not None else None
            if probability is not None and not math.isfinite(probability):
                probability = None
            words.append({
                "startMs": word_start,
                "endMs": word_end,
                "text": str(word.word),
                "probability": probability,
            })

        text = str(segment.text).strip()
        if not text:
            continue
        output_segments.append({
            "startMs": start_ms,
            "endMs": end_ms,
            "text": text,
            "words": words,
        })
        progress = min(0.99, max(0.05, float(segment.end) * 1000 / duration_ms))
        if progress - last_reported >= 0.01:
            last_reported = progress
            emit(
                "progress",
                stage="transcribing",
                progress=progress,
                completedMs=min(duration_ms, max(0, round(float(segment.end) * 1000))),
                durationMs=duration_ms,
                segmentCount=len(output_segments),
                message="正在生成词级时间戳",
            )

    result = {
        "schemaVersion": RESULT_SCHEMA_VERSION,
        "protocolVersion": PROTOCOL_VERSION,
        "provider": "faster-whisper",
        "providerVersion": version("faster-whisper"),
        "modelPath": str(model_dir),
        "language": getattr(info, "language", None),
        "languageProbability": getattr(info, "language_probability", None),
        "durationMs": duration_ms,
        "segments": output_segments,
    }

    output_path.parent.mkdir(parents=True, exist_ok=True)
    temporary_path = output_path.with_name(output_path.name + ".tmp")
    try:
        temporary_path.write_text(json.dumps(result, ensure_ascii=False, separators=(",", ":")), encoding="utf-8")
        os.replace(temporary_path, output_path)
    finally:
        if temporary_path.exists():
            temporary_path.unlink()

    emit(
        "complete",
        durationMs=duration_ms,
        segmentCount=len(output_segments),
        language=result["language"],
    )


def build_parser() -> argparse.ArgumentParser:
    parser = argparse.ArgumentParser()
    parser.add_argument("--audio", required=True, type=Path)
    parser.add_argument("--model-dir", required=True, type=Path)
    parser.add_argument("--output", required=True, type=Path)
    parser.add_argument("--language", default="zh", help="language code; use 'auto' for detection")
    return parser


def main() -> int:
    args = build_parser().parse_args()
    language = None if args.language.strip().lower() == "auto" else args.language.strip()
    try:
        transcribe(args.audio, args.model_dir, args.output, language)
        return 0
    except Exception as error:
        emit("error", code="asr_worker_failed", message=str(error))
        return 2


if __name__ == "__main__":
    sys.exit(main())
