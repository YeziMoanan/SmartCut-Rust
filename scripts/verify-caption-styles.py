"""Compare the two legacy JSON style formats with the resulting ASS and timed SRT."""
import argparse
import hashlib
import json
from pathlib import Path
import subprocess
import tempfile


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--cli", type=Path, required=True)
    parser.add_argument("--legacy-conf", type=Path, help="Check the original application's conf folder")
    args = parser.parse_args()
    cli = args.cli.resolve(strict=True)

    def run(*opts, ok=True):
        result = subprocess.run([cli, *map(str, opts)], capture_output=True, timeout=20)
        reply = json.loads(result.stdout.decode("utf-8").splitlines()[-1])
        assert (result.returncode == 0) == ok and reply["ok"] == ok, reply
        return reply

    with tempfile.TemporaryDirectory(prefix="SmartCut 字幕样式 ") as folder:
        root = Path(folder)
        conf = args.legacy_conf or root
        single = conf / "subtitle_style.json"
        collection = conf / "subtitle_styles.json"
        if not args.legacy_conf:
            sample = dict(font="Source Han Sans SC Medium", size=20, color="#FFFFFF", outline=4,
                          outline_color="#101010", shadow=2, shadow_color="#000000", align=2,
                          margin_v=190, max_chars=15, max_lines=1, outline_alpha=0.0)
            single.write_text(json.dumps(sample), encoding="utf-8")
            collection.write_text(json.dumps({"思源白色20号": dict(sample, outline=5, margin_v=46, max_chars=11)}), encoding="utf-8")
        plan = root / "plan.json"
        plan.write_text(json.dumps(dict(schemaVersion=3, jobId="style", sourcePath=str(root / "sample.mp4"),
                          durationSeconds=2, keep=[dict(startSeconds=0.5, endSeconds=2)],
                          subtitles=[dict(startSeconds=0.75, endSeconds=1.25, text="學習软件")])) , encoding="utf-8")
        baseline = root / "default"
        run("subtitle-bundle", "--plan", plan, "--directory", baseline)
        for style_file, kind, name, outline, margin in [
                (single, "single", "当前样式", 4, 190), (collection, "collection", "思源白色20号", 5, 46)]:
            before = hashlib.sha256(style_file.read_bytes()).hexdigest()
            style, = run("subtitle-styles", "--style-file", style_file)["styles"]
            assert (style["format"], style["name"]) == (kind, name)
            assert set(style["ignored"]) == {"outline_alpha", "max_chars", "max_lines"}
            assert len(style["mapped"]) == 9 and style["defaulted"] == []
            dest = root / kind
            cmd = ["subtitle-bundle", "--plan", plan, "--directory", dest, "--style-file", style_file, "--style-name", name]
            assert run(*cmd)["style"] == style
            assert json.loads((dest / "style-report.json").read_text(encoding="utf-8")) == style
            row = f"Style: Default,Source Han Sans SC Medium,20,&H00FFFFFF,&H00FFFFFF,&H00101010,&H00000000,0,0,0,0,100,100,0,0,1,{outline},2,2,40,40,{margin},1"
            assert row in (dest / "styled.ass").read_text(encoding="utf-8").splitlines()
            for srt in ["simplified.srt", "traditional.srt"]:
                assert (dest / srt).read_bytes() == (baseline / srt).read_bytes()
                assert b"00:00:00,250 --> 00:00:00,750" in (dest / srt).read_bytes()
            (dest / "styled.ass").write_text("existing output", encoding="utf-8")
            run(*cmd, ok=False)
            assert (dest / "styled.ass").read_text(encoding="utf-8") == "existing output"
            assert hashlib.sha256(style_file.read_bytes()).hexdigest() == before

        multiple = root / "palette.json"
        multiple.write_text(json.dumps({"blue": {"color": "#369"}, "amber": {"color": "#FA3209"}}), encoding="utf-8")
        new_dest = root / "color"
        cmd = ["subtitle-bundle", "--plan", plan, "--directory", new_dest, "--style-file", multiple]
        run(*cmd, ok=False)
        run(*cmd, "--style-name", "missing", ok=False)
        assert not new_dest.exists()
        colors = {s["name"]: s["mapped"]["color"] for s in run("subtitle-styles", "--style-file", multiple)["styles"]}
        assert colors == {"blue": "&H00996633", "amber": "&H000932FA"}
        run(*cmd, "--style-name", "amber")
        assert "&H000932FA" in (new_dest / "styled.ass").read_text(encoding="utf-8")
        malformed = root / "invalid.json"
        malformed.write_text(json.dumps({"font": "A,broken", "size": 20}), encoding="utf-8")
        run("subtitle-styles", "--style-file", malformed, ok=False)
    print("Verified both legacy style formats, RGB channel order, blank-safe ASS export, timing, input hashes and no overwrite.")


if __name__ == "__main__":
    main()
