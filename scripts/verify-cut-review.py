"""Exercise review binding, revision restore and write conflicts from a real CLI process."""
import argparse
import copy
import json
import os
from pathlib import Path
import subprocess
import tempfile


def verify(cli, root):
    env = dict(os.environ, SMARTCUT_DATABASE=str(root / "tasks.db"))
    path = root / "plan.json"

    def call(*args, valid=True):
        proc = subprocess.run([cli, *map(str, args)], env=env, capture_output=True, timeout=20)
        value = json.loads(proc.stdout.decode("utf-8").splitlines()[-1])
        assert (proc.returncode == 0) == valid and value["ok"] == valid, value
        return value

    def save(plan, revision, valid=True):
        path.write_text(json.dumps(plan), encoding="utf-8")
        return call("save-plan", "--plan", path, "--expected-revision", revision, valid=valid)

    def row(start, end, kept, kind, reason):
        return dict(startMs=start, endMs=end, kept=kept, kind=kind, reason=reason)

    source = str(root / "录播.mp4")
    speech = [dict(startMs=i*1000, endMs=(i+1)*1000) for i in range(4)]
    path.write_text(json.dumps(dict(durationMs=4000, targetPercent=50, speech=speech,
                                    locked=[speech[2]], gameMode=True)), encoding="utf-8")
    candidate = call("suggest-plan", "--request", path)["suggestion"]
    assert candidate["keep"] == [speech[0], speech[2]]
    plan = dict(schemaVersion=3, jobId="work", sourcePath=source, durationSeconds=4,
                keep=[dict(startSeconds=s["startMs"]/1000, endSeconds=s["endMs"]/1000) for s in candidate["keep"]],
                analysisAudioStreamIndex=1, subtitles=[])
    assert "cutReview" not in save(plan, 0)["plan"]
    review = dict(jobId="work", sourcePath=source, analysisTrack=1, provider="rule", gameMode=True,
                  note="转场后保留第一次动作", rows=[
                      row(i*1000, (i+1)*1000, i%2 == 0, "range", "保留" if i%2 == 0 else "超过目标时长")
                      for i in range(4)] + [row(2000, 3000, True, "scene", "镜头变化 82%"),
                                            row(3000, 4000, False, "sentence", "第 4 句不进入预算")],
                  **{name:candidate[name] for name in ("sourceMs","targetPercent","targetMs","actualMs","effectiveMs","protectedMs")})
    plan["cutReview"] = review
    applied = save(plan, 1)["plan"]
    assert applied["revision"] == 2 and applied["cutReview"] == review
    assert save(plan, 2)["plan"]["revision"] == 2
    # A separate process reopens the historical payload.
    assert call("load-plan", "--id", "work", "--revision", 2)["plan"]["cutReview"] == review
    for key, value in [("jobId", "other"), ("analysisTrack", 2), ("sourcePath", "different"),
                       ("sourceMs", 6000), ("actualMs", 1200), ("apiKey", "must-be-rejected")]:
        bad = copy.deepcopy(plan)
        bad["cutReview"][key] = value
        save(bad, 2, valid=False)
    wrong = copy.deepcopy(plan)
    wrong["cutReview"]["rows"][-1]["kept"] = True
    save(wrong, 2, valid=False)
    wrong["cutReview"]["rows"] = review["rows"][1:]
    save(wrong, 2, valid=False)
    manual = copy.deepcopy(plan)
    manual["keep"] = [dict(startSeconds=0, endSeconds=2)]
    save(manual, 2, valid=False)  # same total duration, completely different cut
    del manual["cutReview"]
    assert "cutReview" not in save(manual, 2)["plan"]
    plan["cutReview"]["note"] = "陈旧窗口的意见"
    assert save(plan, 2, valid=False)["error"]["code"] == "revision_conflict"
    assert call("load-plan", "--id", "work")["plan"]["revision"] == 3
    assert call("restore-revision", "--id", "work", "--revision", 2, "--expected-revision", 3)["revision"] == 4
    restored = call("load-plan", "--id", "work")["plan"]
    assert restored["cutReview"] == applied["cutReview"] and restored["keep"] == applied["keep"]
    print("Verified applied evidence, retained and removed spans, revision restore, manual changes, and rejected stale writes.")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--cli", type=Path, required=True)
    args = parser.parse_args()
    with tempfile.TemporaryDirectory(prefix="SmartCut-review-") as temporary:
        verify(args.cli.resolve(strict=True), Path(temporary))
