"""Verify a measurable cross-dissolve, sample clocks, subtitles and refusal of an ambiguous timeline."""
import argparse
from array import array
import hashlib
import json
import math
import os
from pathlib import Path
import shutil
import subprocess
import tempfile
import time


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--cli", type=Path, required=True)
    parser.add_argument("--ffmpeg", default="ffmpeg")
    parser.add_argument("--ffprobe", default="ffprobe")
    args = parser.parse_args()
    ff = shutil.which(args.ffmpeg) or args.ffmpeg
    probe = shutil.which(args.ffprobe) or args.ffprobe
    with tempfile.TemporaryDirectory(prefix="SmartCut 叠化 ") as tmp:
        root = Path(tmp)
        env = dict(os.environ, SMARTCUT_DATABASE=str(root/"db"))
        def run(*argv, ok=True):
            p = subprocess.run(argv, env=env, capture_output=True, timeout=60)
            assert (p.returncode == 0) == ok, (p.stdout+p.stderr)[-1500:].decode("utf-8","replace")
            return p.stdout
        def cli(*argv,ok=True):
            return json.loads(run(args.cli.resolve(),*argv,"--ffmpeg",ff,"--ffprobe",probe,ok=ok).splitlines()[-1])
        source = root/"source.mov"
        run(ff,"-v","error","-f","lavfi","-i","color=c=red:s=160x90:r=30:d=3",
            "-f","lavfi","-i","color=c=blue:s=160x90:r=30:d=3",
            "-f","lavfi","-i","aevalsrc='0.15*sin(2*PI*if(lt(t,3),440,880)*t)':s=48000:d=6",
            "-f","lavfi","-i","aevalsrc='0.15*sin(2*PI*if(lt(t,2),660,1000)*t)':s=48000:d=6",
            "-filter_complex","[0:v][1:v]concat=n=2:v=1:a=0[v]","-map","[v]","-map","2:a","-map","3:a",
            "-c:v","libx264","-bf","0","-c:a","pcm_s16le",source)
        plan = dict(schemaVersion=4,jobId="overlap",sourcePath=str(source),durationSeconds=6,
                    outputPath=str(root/"hard.mp4"),srtPath=str(root/"hard.srt"),outputAudioStreamIndices=[2,1],
                    continuousAudio=dict(streamIndex=2,sourceStartMs=0),
                    keep=[dict(startSeconds=0,endSeconds=2),dict(startSeconds=4,endSeconds=6)],
                    subtitles=[dict(startSeconds=4.5,endSeconds=5,text="同步")])
        plan_file = root/"plan.json"
        def save(): plan_file.write_text(json.dumps(plan),encoding="utf-8")
        save()
        cli("export","--plan",plan_file)
        original = (root/"hard.mp4").read_bytes()
        dest=root/"new"
        result=cli("delivery","--id","overlap","--directory",dest,"--overlap-ms","400","--stems","true","--burn","true")["delivery"]
        assert result["planRevision"]==1 and result["overlap"]["frames"]==108 and abs(result["durationSeconds"]-3.6)<1e-8
        assert result["overlap"]["seams"] == [dict(originalSeamSeconds=2,outputStartSeconds=1.6,overlapFrames=12)]
        assert "00:00:02,100 --> 00:00:02,600" in (dest/"delivery.srt").read_text(encoding="utf-8")
        def pixel(time):
            data=run(ff,"-v","error","-ss",str(time),"-i",dest/"delivery.mp4","-frames:v","1","-vf","crop=2:2:2:2,format=rgb24","-f","rawvideo","-")
            return data[0],data[2]
        assert pixel(1.5)[0]>225 and pixel(2.05)[1]>225
        r,b=pixel(1.8)
        assert 80 < r < 175 and 80 < b < 175,(r,b)
        def audio(path,track=0):
            data=array("h")
            data.frombytes(run(ff,"-v","error","-i",path,"-map",f"0:a:{track}","-f","s16le","-ar","48000","-ac","1","-"))
            return data
        def share(values,at,f):
            window=values[round(48000*at):round(48000*at)+1200]
            mag=abs(sum(v*complex(math.cos(2*math.pi*f*i/48000),math.sin(2*math.pi*f*i/48000)) for i,v in enumerate(window)))
            return 2*mag**2/(len(window)*sum(v*v for v in window))
        voice=audio(dest/"A2.wav")
        assert share(voice,1.5,440)>.9 and share(voice,2.1,880)>.9
        assert share(voice,1.8,440)>.25 and share(voice,1.8,880)>.25
        bed=audio(dest/"A1.wav")
        assert share(bed,1.8,660)>.9 and share(bed,2.1,1000)>.9
        assert len(voice) == len(bed) == 172800
        assert hashlib.sha256((root/"hard.mp4").read_bytes()).digest()==hashlib.sha256(original).digest()
        plan.update(jobId="three",outputPath=str(root/"three.mp4"),srtPath=str(root/"three.srt"),
                    keep=[dict(startSeconds=a,endSeconds=b) for a,b in [(0,1),(2,3),(4,5)]])
        save()
        cli("export","--plan",plan_file)
        three=root/"three-result"
        mixed=cli("delivery","--id","three","--directory",three,"--overlap-ms","200","--normalize","true")["delivery"]
        assert mixed["overlap"]["frames"]==78 and len(mixed["overlap"]["seams"])==2 and mixed["normalized"]
        assert "00:00:02,100 --> 00:00:02,600" in (three/"delivery.srt").read_text(encoding="utf-8")
        assert not (three/"overlap.mp4").exists()
        plan.update(jobId="conflict",outputPath=str(root/"conflict.mp4"),srtPath=str(root/"conflict.srt"),
                    keep=[dict(startSeconds=0,endSeconds=2),dict(startSeconds=4,endSeconds=6)],
                    subtitles=[dict(startSeconds=1.8,endSeconds=2,text="旧镜头"),dict(startSeconds=4,endSeconds=4.25,text="新镜头")])
        save()
        cli("export","--plan",plan_file)
        refuse=root/"blocked"
        failure=cli("delivery","--id","conflict","--directory",refuse,"--overlap-ms","400",ok=False)
        assert "字幕" in failure["error"]["message"] and not refuse.exists()
        plan.update(jobId="silent",outputPath=str(root/"silent.mp4"),srtPath=str(root/"silent.srt"),
                    subtitles=[],continuousAudio=None,outputAudioStreamIndices=[])
        save()
        cli("export","--plan",plan_file)
        # The derivative uses the committed artifact even if the camera original has moved.
        offline=root/"offline.mov"
        source.rename(offline)
        silent=root/"silent-result"
        assert cli("delivery","--id","silent","--directory",silent,"--overlap-ms","400")["delivery"]["overlap"]["frames"]==108
        assert json.loads(run(probe,"-v","error","-select_streams","a","-show_streams","-of","json",
                              silent/"delivery.mp4"))["streams"]==[]
        restored=root/"restored-source.mov"
        run(ff,"-v","error","-i",offline,"-map","0:v:0","-vf","select='not(mod(n,2))+lt(mod(n,9),3)'",
            "-fps_mode","vfr","-c:v","libx264",restored)
        plan.update(jobId="vfr",sourcePath=str(restored),durationSeconds=cli("probe","--input",restored)["media"]["durationSeconds"],
                    outputPath=str(root/"vfr.mp4"),srtPath=str(root/"vfr.srt"),
                    keep=[dict(startSeconds=0,endSeconds=2),dict(startSeconds=3,endSeconds=5)])
        save()
        cli("export","--plan",plan_file)
        failed=root/"bad-vfr"
        assert not cli("delivery","--id","vfr","--directory",failed,"--overlap-ms","200",ok=False)["ok"] and not failed.exists()
        assert not list(root.glob(".smartcut-delivery-*"))
        cancel_dir=root/"cancel"
        command=[args.cli.resolve(),"delivery","--id","overlap","--directory",cancel_dir,
                 "--overlap-ms","400","--ffmpeg",ff,"--ffprobe",probe]
        with subprocess.Popen(command,stdin=subprocess.PIPE,stdout=subprocess.PIPE,stderr=subprocess.PIPE,env=env) as proc:
            timeout=time.monotonic()+12
            while not list(root.glob(".smartcut-delivery-*/overlap.ffgraph")) and proc.poll() is None and time.monotonic()<timeout:
                time.sleep(.002)
            assert proc.poll() is None and time.monotonic()<timeout, "did not observe staged FFmpeg graph"
            stdout,_=proc.communicate(b"cancel\n",timeout=5)
            reply=json.loads(stdout.splitlines()[-1])
            assert proc.returncode and not reply["ok"] and "取消" in reply["error"]["message"],reply
        assert not cancel_dir.exists() and not list(root.glob(".smartcut-delivery-*"))
    print("Validated 108 frames, overlapping picture and sound, uninterrupted bed, retimed SRT and conflict refusal.")


if __name__ == "__main__":
    main()
