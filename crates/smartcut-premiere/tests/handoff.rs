use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    fs,
    path::{Path, PathBuf},
    process::{Command, Output},
    sync::atomic::{AtomicUsize, Ordering},
};

struct Fixture {
    base: PathBuf,
}
static NEXT: AtomicUsize = AtomicUsize::new(0);
const TPS: i64 = 254_016_000_000;
impl Fixture {
    fn new() -> Self {
        let base = std::env::temp_dir().join(format!(
            "smartcut-m3-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&base).unwrap();
        let f = Self { base };
        fs::write(f.p("镜头 & A.mp4"), b"fixture source").unwrap();
        fs::write(f.p("project.prproj"), b"fixture project").unwrap();
        let clip = json!({"path":f.p("镜头 & A.mp4"),"start":(5*TPS).to_string(),"end":(15*TPS).to_string(),"sourceIn":(10*TPS).to_string(),"sourceOut":(20*TPS).to_string()});
        f.put("snapshot.json",json!({"schema":1,"projectPath":f.p("project.prproj"),"width":1920,"height":1080,"ticksPerFrame":(TPS/30).to_string(),"audio":[clip],"video":[clip],"issues":[]}));
        f.put("plan.json",json!({"ok":true,"plan":{"schemaVersion":3,"sourcePath":f.p("镜头 & A.mp4"),"durationSeconds":30.0,"keep":[{"startSeconds":12,"endSeconds":14},{"startSeconds":16,"endSeconds":18}],"outputAudioStreamIndices":[1],"subtitles":[{"startSeconds":12,"endSeconds":13,"text":"台词"},{"startSeconds":13,"endSeconds":17,"text":"跨切点"}]}}));
        f.put("probe.json",json!({"ok":true,"media":{"path":f.p("镜头 & A.mp4"),"durationSeconds":30,"video":[{"width":1920,"height":1080,"avgFrameRate":30,"rFrameRate":30,"frameCount":900}],"audio":[{"index":1,"channels":2,"sampleRate":48000}]}}));
        fs::write(
            f.p("traditional.srt"),
            "1\r\n00:00:00,000 --> 00:00:01,000\r\n臺詞\r\n",
        )
        .unwrap();
        f
    }
    fn p(&self, name: &str) -> PathBuf {
        self.base.join(name)
    }
    fn put(&self, name: &str, value: Value) {
        fs::write(self.p(name), serde_json::to_vec(&value).unwrap()).unwrap();
    }
    fn get(&self, name: &str) -> Value {
        serde_json::from_slice(&fs::read(self.p(name)).unwrap()).unwrap()
    }
    fn command(&self, verb: &str, files: &[&str]) -> Output {
        Command::new(env!("CARGO_BIN_EXE_smartcut-premiere"))
            .arg(verb)
            .args(files.iter().map(|n| self.p(n)))
            .output()
            .unwrap()
    }
    fn prepare(&self) -> Output {
        self.command(
            "prepare",
            &[
                "snapshot.json",
                "plan.json",
                "probe.json",
                "delivery",
                "traditional.srt",
            ],
        )
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        // The fixture exclusively owns this directory created with create_dir, never a user-supplied path.
        let _ = fs::remove_dir_all(&self.base);
    }
}
fn success(output: Output) {
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn handoff_uses_source_in_preserves_original_and_refuses_reuse() {
    let f = Fixture::new();
    success(f.prepare());
    let h = f.get("delivery/handoff.json");
    assert_eq!(h["outputFrames"], 120);
    assert_eq!(
        h["segments"][0],
        json!({"sourceFrames":[360,420],"sequenceFrames":[210,270],"outputFrames":[0,60]})
    );
    assert_eq!(h["omittedSubtitles"], 1);
    let xml = fs::read_to_string(f.p("delivery/sequence.xml")).unwrap();
    assert!(xml.contains("file://localhost/") && xml.contains("%20%26%20A.mp4"));
    assert!(xml.contains("<in>360</in><out>420</out>"));
    assert_eq!(xml.matches("<clipitem id=").count(), 4);
    let backup = fs::read(f.p("delivery/original-backup.prproj")).unwrap();
    assert_eq!(backup, b"fixture project");
    success(f.command("verify-original", &["delivery"]));
    assert!(!f.prepare().status.success());
    fs::write(f.p("project.prproj"), b"edited independently").unwrap();
    assert!(!f.command("verify-original", &["delivery"]).status.success());
}

#[test]
fn semantic_mismatch_or_bad_layout_is_rejected_before_files_are_created() {
    let f = Fixture::new();
    let src = f.get("snapshot.json");
    let mut snap = src.clone();
    snap["issues"] = json!(["嵌套"]);
    f.put("snapshot.json", snap);
    assert!(!f.prepare().status.success());
    assert!(!f.p("delivery").exists());
    let mut snap = src.clone();
    snap["audio"][0]["start"] = json!("0");
    f.put("snapshot.json", snap);
    assert!(!f.prepare().status.success());
    assert!(!f.p("delivery").exists());
    f.put("snapshot.json", src);
    let original = f.get("plan.json");
    let mut plan = original.clone();
    plan["plan"]["keep"][0]["startSeconds"] = json!(12.013);
    f.put("plan.json", plan);
    assert!(!f.prepare().status.success());
    assert!(!f.p("delivery").exists());
    f.put("plan.json", original);
    fs::write(
        f.p("traditional.srt"),
        "1\n00:00:00,000 --> 00:00:01,100\ndifferent",
    )
    .unwrap();
    assert!(!f.prepare().status.success());
    assert!(!f.p("delivery").exists());
}

#[test]
fn legacy_import_verifies_source_and_writes_a_separate_current_plan() {
    let f = Fixture::new();
    let mut legacy: Value =
        serde_json::from_str(include_str!("../../../premiere/fixtures/legacy-v1.json")).unwrap();
    legacy["plan"]["source"]["path"] = json!(f.p("镜头 & A.mp4"));
    assert_eq!(
        legacy["plan"]["source"]["sha256"],
        format!("{:x}", Sha256::digest(b"fixture source"))
    );
    f.put("legacy.json", legacy);
    let legacy_bytes = fs::read(f.p("legacy.json")).unwrap();
    let command = || {
        f.command(
            "import-legacy",
            &["legacy.json", "probe.json", "draft.json"],
        )
    };
    success(command());
    assert_eq!(
        f.get("draft.json")["keep"][0],
        json!({"startSeconds":12.0,"endSeconds":14.0})
    );
    assert!(!command().status.success());
    assert_eq!(legacy_bytes, fs::read(f.p("legacy.json")).unwrap());
    fs::write(f.p("镜头 & A.mp4"), b"wrong content!").unwrap();
    assert!(
        !f.command(
            "import-legacy",
            &["legacy.json", "probe.json", "other.json"]
        )
        .status
        .success()
    );
    assert!(!Path::new(&f.p("other.json")).exists());
}
