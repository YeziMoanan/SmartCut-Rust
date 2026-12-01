"""Black-box Windows acceptance for queue isolation, recovery and standalone captions."""
from contextlib import closing
import argparse
import json
import os
from pathlib import Path
import shutil
import sqlite3
import subprocess
import tempfile


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--cli", required=True, type=Path)
    args = parser.parse_args()
    cli = args.cli.resolve(strict=True)
    with tempfile.TemporaryDirectory(prefix="SmartCut 队列 ") as tmp:
        directory = Path(tmp)
        database = directory / "state.db"
        env = dict(os.environ, SMARTCUT_DATABASE=str(database))

        def call(*args, ok=True):
            proc = subprocess.run([cli, *map(str, args)], capture_output=True, env=env,
                                  stdin=subprocess.DEVNULL, timeout=45)
            reply = json.loads(proc.stdout.decode("utf-8").splitlines()[-1])
            assert reply["ok"] == ok and (proc.returncode == 0) == ok, reply
            return reply

        def queue(action, *args):
            return call("queue", "--action", action, *args)

        src = directory / "甲.mp4"
        subprocess.run(["ffmpeg", "-nostdin", "-v", "error", "-f", "lavfi", "-i",
                        "color=s=96x64:r=30:d=4", "-c:v", "libx264", src], check=True, timeout=20)
        bad = directory / "乙.mp4"
        shutil.copyfile(src, bad)
        broken = queue("add-source","--input",bad,"--output",directory / "乙完成.mp4")["id"]
        out = directory / "甲完成.mp4"
        plan = directory / "剪辑.json"
        draft = dict(schemaVersion=3, jobId="editable", sourcePath=str(src), durationSeconds=4,
                     outputPath=str(out), srtPath=str(out.with_suffix(".srt")),
                     keep=[dict(startSeconds=1, endSeconds=3)], subtitles=[
                         dict(startSeconds=1.25, endSeconds=1.8,text="學習软件"),
                         dict(startSeconds=2.5,endSeconds=3.1,text="跨切点")])
        plan.write_text(json.dumps(draft), encoding="utf-8")
        good = queue("add","--plan",plan)["id"]
        unused = queue("add-source","--input",src,"--output",directory/"取消.mp4")["id"]
        queue("up","--id",good)
        assert [r["id"] for r in queue("list")["items"]] == [good,broken,unused]
        queue("down","--id",good)
        queue("cancel","--id",unused)
        # An unexpected exit AFTER claiming, BEFORE publishing is replayed only on user request.
        with closing(sqlite3.connect(database)) as db, db:
            db.execute("UPDATE export_queue SET status='running' WHERE id=?", (good,))
        with bad.open("ab") as f:
            f.write(b"changed")
        assert queue("run")["unsuccessful"] == 1
        status = {r["id"]:r["status"] for r in queue("list")["items"]}
        assert status == {unused:"cancelled",good:"interrupted",broken:"failed"}, status
        queue("retry","--id",good)
        queue("retry","--id",broken)
        assert queue("run") == {"ok":True,"processed":2,"unsuccessful":1}
        assert [r["status"] for r in queue("list")["items"]] == ["failed","completed_with_warnings","cancelled"]
        assert out.stat().st_size > 0 and not (directory/"取消.mp4").exists()
        bundle = directory / "字幕包"
        report = call("subtitle-bundle","--plan",plan,"--directory",bundle)
        assert (report["included"],report["omitted"]) == (1,1)
        simplified = (bundle/"simplified.srt").read_text(encoding="utf-8")
        traditional = (bundle/"traditional.srt").read_text(encoding="utf-8")
        assert simplified.splitlines()[:2] == traditional.splitlines()[:2] == ["1","00:00:00,250 --> 00:00:00,800"]
        assert "学习" in simplified and "學習" in traditional
        assert "Dialogue: 0,0:00:00.25,0:00:00.80" in (bundle/"styled.ass").read_text(encoding="utf-8")
        call("subtitle-bundle","--plan",plan,"--directory",bundle,ok=False)
        assert queue("run")["processed"] == 0
        print("Queue reorder/cancel/recovery, failure isolation, immutable output, timed dual SRT and ASS passed.")


if __name__ == "__main__":
    main()

