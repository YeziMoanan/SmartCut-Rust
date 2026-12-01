"""Exercise recovery from each side of the two-file publication boundary."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import sqlite3
import subprocess
import tempfile

def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--cli", type=Path, required=True)
    cli = parser.parse_args().cli.resolve(strict=True)
    with tempfile.TemporaryDirectory(prefix="SmartCut 恢复 ") as tmp:
        root = Path(tmp)
        db = root / "state.db"
        env = dict(os.environ, SMARTCUT_DATABASE=str(db))

        def call(*args, success=True):
            result = subprocess.run([cli, *args], stdin=subprocess.DEVNULL, capture_output=True, env=env, timeout=15)
            payload = json.loads(result.stdout.decode("utf-8").splitlines()[-1])
            assert (result.returncode == 0) == success and payload["ok"] == success, payload
            return payload

        from concurrent.futures import ThreadPoolExecutor
        with ThreadPoolExecutor(max_workers=6) as pool:
            results = list(pool.map(lambda _: call("list-jobs"), range(6)))
            assert all(result["jobs"] == [] for result in results)

        hist = root / "history.json"
        for rev in range(1, 53):
            hist.write_text(json.dumps(dict(schemaVersion=3,jobId="history",sourcePath="sample.mp4",durationSeconds=60,
                keep=[dict(startSeconds=0,endSeconds=rev)],subtitles=[])), encoding="utf-8")
            call("save-plan","--plan",hist,"--expected-revision",str(rev-1))
        page = call("plan-history","--id","history")["revisions"]
        assert page == list(range(52,2,-1))
        assert call("plan-history","--id","history","--before",str(page[-1]))["revisions"] == [2,1]
        stale = call("restore-revision","--id","history","--revision","2","--expected-revision","51",success=False)
        assert stale["error"]["code"] == "revision_conflict"
        restored = call("restore-revision","--id","history","--revision","2","--expected-revision","52")
        assert restored["revision"] == 53
        for rev, seconds in [(2,2),(52,52),(53,2)]:
            old = call("load-plan","--id","history","--revision",str(rev))["plan"]
            assert old["keep"][0]["endSeconds"] == seconds

        for case, existing in [("before",0), ("between",1), ("after",2), ("collision",0), ("same",0)]:
            directory = root / case
            directory.mkdir()
            source = directory / "source.mp4"
            source.write_bytes(b"source")
            outputs = [directory / "out.mp4", directory / "out.srt"]
            draft = dict(schemaVersion=3, jobId=case, sourcePath=str(source), durationSeconds=1,
                         outputPath=str(outputs[0]), srtPath=str(outputs[1]),
                         keep=[dict(startSeconds=0,endSeconds=1)], subtitles=[])
            p = directory / "plan.json"
            p.write_text(json.dumps(draft), encoding="utf-8")
            if case == "between":
                # Reopen a real v5 layout from the preceding preview.
                from contextlib import closing
                with closing(sqlite3.connect(db)) as conn, conn:
                    conn.execute("DROP TABLE pending_exports")
                    conn.execute("DELETE FROM schema_migrations WHERE version=6")
                    conn.execute("PRAGMA user_version=5")
            initial = call("save-plan","--plan",p,"--expected-revision","0")["plan"]
            assert initial["revision"] == call("save-plan","--plan",p,"--expected-revision","1")["plan"]["revision"] == 1
            assert call("save-plan","--plan",p,"--expected-revision","0",success=False)["error"]["code"] == "revision_conflict"
            staged = [directory / ".video.part.mp4", directory / ".caption.part.srt"]
            contents = [b"verified video", b"verified title"]
            metadata = []
            for i, (stage, target, data) in enumerate(zip(staged, outputs, contents)):
                stage.write_bytes(data)
                if i < existing:
                    stage.rename(target)
                metadata.append(dict(kind=["video","subtitle"][i],path=str(target),sizeBytes=len(data),
                                     sha256=hashlib.sha256(data).hexdigest(),verified=True))
            entry = dict(revision=1, staged=list(map(str, staged)),outputs=metadata,status="completed")
            from contextlib import closing
            with closing(sqlite3.connect(db)) as conn, conn:
                conn.execute("UPDATE jobs SET status='running' WHERE job_id=?", (case,))
                conn.execute("INSERT INTO pending_exports VALUES (?,?)", (case,json.dumps(entry)))
            if case in ("collision","same"):
                foreign = contents[1] if case == "same" else b"foreign bytes!"
                outputs[1].write_bytes(foreign)
                call("recover-outputs","--id",case,success=False)
                assert not outputs[0].exists() and outputs[1].read_bytes() == foreign
                call("recover-outputs","--id",case,"--action","discard")
                assert outputs[1].read_bytes() == foreign
                continue
            if case == "after":
                with closing(sqlite3.connect(db)) as conn, conn:
                    conn.execute("INSERT INTO export_queue(id,position,source,output,payload,fingerprint,status) VALUES(?,1,?,?,?,?,'interrupted')",
                                 (case,str(source),str(outputs[0]),"{}","test"))
                call("queue","--action","retry","--id",case,success=False)
            call("recover-outputs","--id",case)
            call("recover-outputs","--id",case)
            if case == "after":
                assert call("queue","--action","list")["items"][0]["status"] == "completed"
            assert [p.read_bytes() for p in outputs] == contents
            with closing(sqlite3.connect(db)) as conn:
                assert conn.execute("SELECT COUNT(*) FROM artifacts WHERE job_id=?", (case,)).fetchone()[0] == 2
            events = call("events-after","--id",case,"--sequence","1")["events"]
            assert events[-1][1] == "completed" and events[-1][0] > 1
            assert call("load-plan","--id",case,"--revision","1")["plan"] == initial
    print("Recovered before, between and after renames; preserved a foreign destination; retries and history verified.")

if __name__ == "__main__":
    main()
