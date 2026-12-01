"""Black-box tests for versioned legacy imports and a source file replaced in-place."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import subprocess
import tempfile


FIXTURES = Path(__file__).resolve().parents[1] / "tests" / "legacy"


def sampled(source):
    size = source.stat().st_size
    count = 65536
    hashed = hashlib.sha256(str(size).encode("ascii"))
    with source.open("rb") as handle:
        for offset in sorted({0, max(0, size//2-count//2), max(0, size-count)}):
            handle.seek(offset)
            hashed.update(str(offset).encode("ascii") + bytes([0]) + handle.read(count))
    return hashed.hexdigest()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--cli", type=Path, required=True)
    parser.add_argument("--actual-index", type=Path, help="Optional unchanged index from the upstream writer")
    parser.add_argument("--actual-source", type=Path)
    options = parser.parse_args()
    cli = options.cli.resolve(strict=True)
    with tempfile.TemporaryDirectory(prefix="SmartCut 旧索引 ") as workspace:
        root = Path(workspace)
        env = dict(os.environ, SMARTCUT_DATABASE=str(root/"state.db"))

        def call(*argv, ok=True):
            proc = subprocess.run([cli, *map(str,argv)], capture_output=True, stdin=subprocess.DEVNULL, env=env, timeout=30)
            reply = json.loads(proc.stdout.decode("utf-8").splitlines()[-1])
            assert proc.returncode == (0 if ok else 2) and reply["ok"] == ok, reply
            return reply

        def inspect(kind, file, *args, ok=True):
            return call("legacy-migrate","--action","inspect","--kind",kind,"--file",file,*args,ok=ok)

        def apply(kind, file, sha, *args, ok=True):
            return call("legacy-migrate","--action","import","--kind",kind,"--file",file,"--sha256",sha,*args,ok=ok)

        if options.actual_index:
            index = options.actual_index.resolve(strict=True)
            source = options.actual_source.resolve(strict=True)
            before = [hashlib.sha256(p.read_bytes()).digest() for p in (index,source)]
            result = inspect("index",index,"--source",source)
            apply("index",index,result["sha256"],"--source",source)
            assert before == [hashlib.sha256(p.read_bytes()).digest() for p in (index,source)]
            print("Unchanged upstream writer output accepted",result["subtitles"],"cues",result["cardsReported"],"cards")

        idx = root/"索引.json"
        source = root/"双轨.mp4"
        subprocess.run(["ffmpeg","-nostdin","-v","error","-f","lavfi","-i","testsrc2=size=160x90:rate=25:duration=4",
                        "-f","lavfi","-i","sine=frequency=400:duration=4","-f","lavfi","-i","sine=frequency=840:duration=4",
                        "-map","0:v","-map","1:a","-map","2:a","-c:v","libx264","-c:a","aac",source],check=True,timeout=30)
        shape = json.loads((FIXTURES/"upstream-index-v2.json").read_bytes())
        ident = shape["source_identity"]
        ident.update(source_size=source.stat().st_size,source_mtime_ns=source.stat().st_mtime_ns,source_fingerprint=sampled(source))
        shape.update(source=str(root/"旧地址.mp4"), segments=[[1.25,2.75,"旧索引台词"]],audio_stream_used=1)
        shape["audio_streams"].append(dict(ordinal=1,index=2))
        idx.write_text(json.dumps(shape),encoding="utf-8")
        original = idx.read_bytes()
        result = inspect("index",idx,"--source",source)
        assert result["subtitles"] == 1 and result["analysisAudioStreamIndex"] == 2
        assert result["sha256"] == hashlib.sha256(original).hexdigest()
        assert not any(job["jobId"] == result["jobId"] for job in call("list-jobs")["jobs"])
        apply("index",idx,"incorrect","--source",source,ok=False)
        apply("index",idx,result["sha256"],"--source",source)
        saved = call("load-plan","--id",result["jobId"])["plan"]
        assert saved["keep"] == [dict(startSeconds=0.0,endSeconds=4.0)]
        assert saved["subtitles"][0]["text"] == "旧索引台词" and saved["analysisAudioStreamIndex"] == 2
        apply("index",idx,result["sha256"],"--source",source,ok=False)
        assert idx.read_bytes() == original
        old = source.stat()
        with source.open("r+b") as f:
            f.seek(30)
            original_byte = f.read(1)[0]
            f.seek(30)
            f.write(bytes([original_byte ^ 1]))
        os.utime(source, ns=(old.st_atime_ns,old.st_mtime_ns))
        assert "指纹" in inspect("index",idx,"--source",source,ok=False)["error"]["message"]

        settings = FIXTURES/"upstream-settings.json"
        original = settings.read_bytes()
        res = inspect("settings", settings)
        assert res["preferences"] == {"asrModelHint":"large-v3"}
        apply("settings",settings,res["sha256"])
        assert settings.read_bytes() == original
        extra = root/"设置.json"
        confidential = "fixture-secret-do-not-return"
        extra.write_text(json.dumps(dict(keep_ratio=0.52,cut_level="light",edit_mode="general",llm_api_key=confidential,trailing="value")),encoding="utf-8")
        res = inspect("settings",extra)
        assert res["unrecognizedFields"] == 1 and confidential not in json.dumps(res)
        assert res["preferences"] == dict(keepPercent=52,gameMode=False)
        imported = apply("settings",extra,res["sha256"])
        prefs = call("legacy-migrate","--action","preferences")["preferences"]
        assert prefs == dict(asrModelHint="large-v3",keepPercent=52,gameMode=False)
        assert imported["preferences"] == prefs and confidential not in json.dumps(imported)
        assert call("diagnostics")["legacyEditPreferences"] == prefs
        assert confidential.encode() not in (root/"state.db").read_bytes()
        extra.write_text('{"cut_level":"heavy"}',encoding="utf-8")
        apply("settings",extra,res["sha256"],ok=False)
        print("Material identity, source track mapping, editable draft, duplicate handling and allowlisted preferences passed.")


if __name__ == "__main__":
    main()
