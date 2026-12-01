"""Exercise editable labels, held-out evaluation, model adoption and actual CLI candidate changes."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import subprocess
import tempfile


def run(cli, root):
    env = dict(os.environ, SMARTCUT_DATABASE=str(root / "state.db"))
    request_file = root / "request.json"

    def call(*args, success=True):
        p = subprocess.run([cli, *map(str, args)], env=env, capture_output=True, timeout=20)
        result = json.loads(p.stdout.decode("utf-8").splitlines()[-1])
        assert (p.returncode == 0) == success and result["ok"] == success, result
        return result

    def action(name, *args, **kwargs):
        return call("suggest-plan", "--preference", name, *args, **kwargs)

    def mark(group, evaluation, keep, sentences, *, forget=False, success=True):
        payload = dict(source=hashlib.sha256(group.encode()).hexdigest(), stream=1, evaluation=evaluation,
                       keep=keep, rows=[dict(startMs=1000*(base+i), endMs=1000*(base+i+1), text=text)
                                      for base,items in sentences for i,text in enumerate(items)])
        request_file.write_text(json.dumps(payload), encoding="utf-8")
        return action("forget" if forget else "label", "--request", request_file, success=success)

    def suggest(provider="preference", lock=False, success=True):
        # Exactly half the time budget: the opening plus one later utterance.
        speech = [dict(startMs=i*1000,endMs=(i+1)*1000) for i in range(4)]
        rows = ["今天说接口参数","嗯呃那个","最终结果是达到九十五，关键设置为50","这台机器已经通电"]
        query = dict(durationMs=4000, targetPercent=50, speech=speech, locked=[speech[3]] if lock else [])
        if provider:
            query["ranking"] = dict(provider=provider,segments=[dict(id=i,text=s) for i,s in enumerate(rows)])
        request_file.write_text(json.dumps(query), encoding="utf-8")
        return call("suggest-plan", "--request", request_file, success=success)

    # Built from original synthetic sentences; each recording is assigned to a single split.
    training = [("source1",["总结一下最终结果是45","关键是调整参数到12"],["嗯那个","呃呃额"]),
                ("source2",["最终结果是应用在65台机器","关键步骤是设置阈值30"],["嗯嗯等下","那个呃啊这"])]
    evaluation = [("other-recording",["最终结果是每秒85","关键是设置为18"],["呃嗯啊","那个嗯嗯"])]
    file = root/"人工测试.txt"
    file.write_bytes(b"fixture")
    assert action("identify","--source",file)["source"] == hashlib.sha256(b"fixture").hexdigest()
    # Incomplete training cannot fabricate validation.
    action("train", success=False)
    previous = None
    for reverse in (False,True):
        for eval_only, groups in [(False,training),(True,evaluation)]:
            for source, factual, fillers in groups:
                mark(source,eval_only,not reverse,[(0,factual)])
                mark(source,eval_only,reverse,[(10,fillers)])
        mark("source1",True,True,[(30,["另一个句子"])],success=False)
        # A copied line in a different recording is excluded from evaluation, even on relabelling.
        mark("other-recording",True,not reverse,[(31,["总结一下最终结果是45"])])
        mark("only-copied-lines",True,not reverse,[(0,["总结一下，最终结果是45！"])])
        status = action("train")
        model = status["candidate"]
        assert model["train"] == [4,4] and model["validation"] == [2,2], model
        assert model["correct"] == [2,2] and model["balancedAccuracy"] == 1, model
        assert model["trainSources"] == 2 and model["validationSources"] == 1, model
        assert model["excludedTrainingTextMatches"] == 2, model
        if previous:
            assert status["active"]["id"] == previous["id"] != model["id"]
            assert suggest()["suggestion"]["keep"] == previous["keep"]
            action("adopt","--id",previous["id"],success=False)
        else:
            assert status["active"] is None
            suggest(success=False)
        action("adopt","--id","incorrect-id",success=False)
        action("adopt","--id",model["id"])
        got = suggest()
        assert all(r["reason"] for r in got["ranking"]["reasons"])
        assert got["ranking"]["model"].endswith(model["id"])
        keep = got["suggestion"]["keep"]
        if reverse:
            assert keep == [dict(startMs=0,endMs=2000)], got
        else:
            assert keep == [dict(startMs=0,endMs=1000),dict(startMs=2000,endMs=3000)], got
        assert suggest(lock=True)["suggestion"]["keep"][-1]["endMs"] == 4000
        previous = {"id":model["id"], "keep":keep}
    assert action("disable")["active"] is None
    suggest(success=False)
    assert suggest(None)["suggestion"]["keep"] == [dict(startMs=0,endMs=2000)]
    active = action("train")["candidate"]
    action("adopt","--id",active["id"])
    removed = mark("source1",False,True,[(0,["总结一下最终结果是45"])],forget=True)
    assert removed["active"] is None and removed["candidate"] is None
    assert removed["counts"][0] == [3,4] and action("status")["counts"] == removed["counts"]
    suggest(success=False)
    print("Two opposite models produced different final cuts; independent evaluation, opt-in, disabling, locks and withdrawal passed.")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--cli",type=Path,required=True)
    args = parser.parse_args()
    with tempfile.TemporaryDirectory(prefix="SmartCut 偏好 ") as directory:
        run(args.cli.resolve(strict=True),Path(directory))
