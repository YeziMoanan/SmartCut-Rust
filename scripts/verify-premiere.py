"""Exercise the desktop Premiere command against actual video and a fixture project."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import subprocess
import tempfile
from xml.etree import ElementTree


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--cli", type=Path, required=True)
    cli = parser.parse_args().cli.resolve(strict=True)
    with tempfile.TemporaryDirectory(prefix="SmartCut Premiere 检查 ") as root:
        root = Path(root)
        source = root / "媒体.mp4"
        project = root / "原工程.prproj"
        project.write_bytes(b"opaque fixture project")
        original = hashlib.sha256(project.read_bytes()).hexdigest()
        subprocess.run(["ffmpeg", "-nostdin", "-v", "error", "-f", "lavfi", "-i",
                        "color=s=96x64:r=30:d=4", "-c:v", "libx264", source], check=True, timeout=30)
        env = dict(os.environ, SMARTCUT_DATABASE=str(root / "state.db"))

        def call(*args, ok=True):
            process = subprocess.run([cli, *map(str, args)], stdin=subprocess.DEVNULL, capture_output=True,
                                     env=env, timeout=30)
            response = json.loads(process.stdout.decode().splitlines()[-1])
            assert response["ok"] == ok and (process.returncode == 0) == ok, response
            return response

        tps = 254016000000
        clip = dict(path=str(source), start="0", end=str(4*tps), sourceIn="0", sourceOut=str(4*tps))
        snapshot = dict(schema=1, projectPath=str(project), width=96, height=64, ticksPerFrame=str(tps//30),
                        video=[clip], audio=[], issues=[])
        snap_file = root / "snapshot.json"
        snap_file.write_text(json.dumps(snapshot), encoding="utf-8")
        plan_file = root / "plan.json"
        draft = dict(jobId="premiere-review", schemaVersion=3, sourcePath=str(source), durationSeconds=4,
                     keep=[dict(startSeconds=1, endSeconds=3)], subtitles=[
                     dict(startSeconds=1.25, endSeconds=1.75, text="學習软件"),
                     dict(startSeconds=2.9, endSeconds=3.1, text="跨切点")])

        def save():
            plan_file.write_text(json.dumps(draft), encoding="utf-8")
            return call("save-plan", "--plan", plan_file)["plan"]["revision"]

        revision = save()
        draft["keep"] = [dict(startSeconds=2, endSeconds=3)]
        later = save()

        def prepare(rev, folder, ok=True):
            return call("premiere-prepare", "--id", draft["jobId"], "--revision", rev, "--snapshot", snap_file,
                        "--directory", folder, ok=ok)

        folder = root / "交付"
        prepare(revision, folder)
        handoff = json.loads((folder/"handoff.json").read_bytes())
        assert handoff["planRevision"] == revision and handoff["outputFrames"] == 60
        assert handoff["segments"][0]["sourceFrames"] == [30, 90] and handoff["omittedSubtitles"] == 1
        assert handoff["originalSha256"] == original == hashlib.sha256((folder/"original-backup.prproj").read_bytes()).hexdigest()
        assert hashlib.sha256(project.read_bytes()).hexdigest() == original
        assert ElementTree.parse(folder/"sequence.xml").findtext(".//sequence/duration") == "60"
        cn = (folder/"simplified.srt").read_text(encoding="utf-8").splitlines()
        tw = (folder/"traditional.srt").read_text(encoding="utf-8").splitlines()
        assert cn[:2] == tw[:2] == ["1", "00:00:00,250 --> 00:00:00,750"]
        assert "学习" in cn[2] and "學習" in tw[2]
        prepare(revision, folder, ok=False)
        next_folder = root / "更新后的交付"
        prepare(later, next_folder)
        assert not (next_folder/"simplified.srt").exists() and not (next_folder/"traditional.srt").exists()
        assert json.loads((next_folder/"handoff.json").read_bytes())["omittedSubtitles"] == 2
        # A subsequent edit removes the middle word of a previously reviewed cue.
        draft["keep"] = [dict(startSeconds=0, endSeconds=1), dict(startSeconds=2, endSeconds=3)]
        draft["outputPath"] = str(root/"字幕验证.mp4")
        draft["srtPath"] = str(root/"原字形.srt")
        draft["subtitles"] = [dict(startSeconds=0, endSeconds=3, text="开头删掉结尾", words=[
            dict(startMs=250,endMs=750,text="开头"), dict(startMs=1200,endMs=1500,text="删掉"),
            dict(startMs=2250,endMs=2750,text="结尾")])]
        words_revision = save()
        words_dir = root/"带词证据"
        prepare(words_revision, words_dir)
        details = json.loads((words_dir/"handoff.json").read_bytes())
        assert (details["omittedSubtitles"], details["remappedSubtitles"], details["outputCues"]) == (0,1,2)
        expected = ["1","00:00:00,250 --> 00:00:00,750","开头","","2","00:00:01,250 --> 00:00:01,750","结尾"]
        def lines(path):
            return path.read_text(encoding="utf-8-sig").strip().splitlines()
        assert lines(words_dir/"simplified.srt") == expected
        bundle = root/"独立字幕"
        report = call("subtitle-bundle","--plan",plan_file,"--directory",bundle)
        assert report["remapped"] == 1 and report["omitted"] == 0 and report["included"] == 2
        for name in ["simplified.srt", "traditional.srt"]:
            assert lines(words_dir/name) == lines(bundle/name)
        assert lines(bundle/"simplified.srt") == expected
        call("export","--plan",plan_file)
        assert lines(Path(draft["srtPath"])) == expected
        # Invalid timings or edited text must never restore a deleted word.
        for n, change in enumerate(("within-word", "corrected")):
            if change == "within-word":
                draft["keep"][0]["endSeconds"] = .5
            else:
                draft["keep"][0]["endSeconds"] = 1
                draft["subtitles"][0]["text"] = "已复核的新原文"
            check_revision = save()
            manual = root/("待复核" + str(n))
            prepare(check_revision, manual)
            details = json.loads((manual/"handoff.json").read_bytes())
            assert details["omittedSubtitles"] == 1 and details["outputCues"] == 0
        snapshot["issues"] = ["源序列存在变速"]
        snap_file.write_text(json.dumps(snapshot), encoding="utf-8")
        refused = root / "不支持"
        prepare(revision, refused, ok=False)
        assert not refused.exists()
        print("Premiere desktop command: frozen revision, 60-frame edit, original backup, bilingual captions and safe refusal passed.")


if __name__ == "__main__":
    main()
