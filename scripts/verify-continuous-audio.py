"""Exercise an independently timed source track through export, stems and mix."""
import argparse
from array import array
import json
import math
import os
import shutil
from pathlib import Path
import subprocess
import tempfile


def fractions(samples, rate=48000):
    energy = sum(s * s for s in samples)
    assert energy
    return {f: 2 * abs(sum(value * complex(math.cos(2*math.pi*f*i/rate), math.sin(2*math.pi*f*i/rate))
                           for i, value in enumerate(samples)))**2 / len(samples) / energy
            for f in [440, 880, 1200, 1600]}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--cli", type=Path, required=True)
    parser.add_argument("--ffmpeg", default="ffmpeg")
    parser.add_argument("--ffprobe", default="ffprobe")
    args = parser.parse_args()
    args.ffmpeg = shutil.which(args.ffmpeg) or args.ffmpeg
    args.ffprobe = shutil.which(args.ffprobe) or args.ffprobe
    with tempfile.TemporaryDirectory(prefix="SmartCut 连续声轨 ") as directory:
        root = Path(directory)
        env = dict(os.environ, SMARTCUT_DATABASE=str(root/"db.sqlite"))
        def run(*argv, ok=True):
            result = subprocess.run(argv, env=env, capture_output=True, timeout=45)
            assert (result.returncode == 0) == ok, (result.stderr+result.stdout)[-2000:]
            return result.stdout
        def cli(*argv, ok=True):
            return json.loads(run(args.cli.resolve(), *argv, "--ffmpeg", args.ffmpeg, "--ffprobe", args.ffprobe,
                                  ok=ok).splitlines()[-1])
        raw = root/"source.mov"
        run(args.ffmpeg, "-loglevel", "error", "-f", "lavfi", "-i", "testsrc2=size=160x90:r=30:d=12",
            "-f", "lavfi", "-i", "sine=f=440:r=48000:d=12", "-itsoffset", "2", "-f", "lavfi", "-i",
            "aevalsrc='0.15*sin(2*PI*if(lt(t,2),880,if(lt(t,5),1200,1600))*t)':s=48000:d=8",
            "-map", "0:v", "-map", "1:a", "-map", "2:a", "-c:v", "libx264", "-bf", "0",
            "-output_ts_offset", "5", "-c:a", "pcm_s16le", raw)
        duration = cli("probe", "--input", raw)["media"]["durationSeconds"]
        plan_file = root/"plan.json"
        plan = dict(schemaVersion=4, jobId="continuous", sourcePath=str(raw), durationSeconds=duration,
                    outputPath=str(root/"out.mp4"), srtPath=str(root/"out.srt"), outputAudioStreamIndices=[2,1],
                    continuousAudio=dict(streamIndex=2,sourceStartMs=1000),
                    keep=[dict(startSeconds=a,endSeconds=b) for a,b in [(1,3),(8,10)]],
                    subtitles=[dict(startSeconds=8,endSeconds=8.5,text="接缝")])
        def save(): plan_file.write_text(json.dumps(plan), encoding="utf-8")
        def audio(path, index):
            values = array("h")
            values.frombytes(run(args.ffmpeg,"-v","error","-i",path,"-map",f"0:a:{index}","-ar","48000","-ac","1","-f","s16le","-"))
            return values
        def window(values, time):
            start=round(time*48000)
            return values[start:start+2400]
        def check_a2(data):
            assert max(map(abs,window(data,0.2))) < 20
            for at, tone in [(1.1,880),(2.1,880),(3.2,1200)]:
                assert fractions(window(data,at))[tone] > 0.9
        save()
        cli("export","--plan",plan_file)
        check_a2(audio(root/"out.mp4",0))
        assert fractions(window(audio(root/"out.mp4",1),2.1))[440] > 0.9
        assert "00:00:02,000 --> 00:00:02,500" in (root/"out.srt").read_text(encoding="utf-8-sig")
        plan["continuousAudio"]["sourceStartMs"]=9000
        save()
        cli("save-plan","--plan",plan_file)
        dest = root/"delivery"
        info=cli("delivery","--id","continuous","--directory",dest,"--stems","true","--normalize","true")["delivery"]
        assert info["planRevision"] == 1 and info["continuousAudio"] == dict(streamIndex=2,sourceStartMs=1000)
        stem = audio(dest/"A1.wav",0)
        assert len(stem) == 192000
        check_a2(stem)
        mix=fractions(window(audio(dest/"delivery.mp4",0),2.1))
        assert mix[440] > 0.15 and mix[880] > 0.15 and mix[1600] < 0.01, mix
        plan.update(jobId="tail",outputPath=str(root/"tail.mp4"),srtPath=str(root/"tail.srt"),outputAudioStreamIndices=[2])
        save()
        cli("export","--plan",plan_file)
        tail=audio(root/"tail.mp4",0)
        assert fractions(window(tail,0.1))[1600] > 0.9 and max(map(abs,window(tail,3.8))) < 20
        assert abs(len(tail) / 48000 - 4.0) < 0.025
        plan.update(schemaVersion=3)
        save()
        assert not cli("save-plan","--plan",plan_file,ok=False)["ok"]
        plan.update(schemaVersion=4,outputAudioStreamIndices=[1])
        save()
        assert not cli("save-plan","--plan",plan_file,ok=False)["ok"]
    print("Verified independent A2 timing, source offsets and silence, ordered tracks, WAV, mix and frozen revision.")


if __name__ == "__main__":
    main()
