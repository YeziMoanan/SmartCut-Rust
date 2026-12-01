use crate::{option, parse_plan_file};
use anyhow::{Context, Result, ensure};
use std::{collections::BTreeMap, fs, path::Path};
mod legacy;

pub(crate) fn styles(options: &BTreeMap<String, String>) -> Result<()> {
    let styles = legacy::read(Path::new(option(options, "style-file")?))?;
    println!("{}", serde_json::json!({"ok": true, "styles": styles}));
    Ok(())
}

#[cfg(windows)]
pub(crate) fn convert(text: &str, traditional: bool) -> Result<String> {
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn LCMapStringEx(
            locale: *const u16,
            flags: u32,
            source: *const u16,
            length: i32,
            dest: *mut u16,
            capacity: i32,
            version: *const (),
            reserved: *const (),
            handle: isize,
        ) -> i32;
    }
    if text.is_empty() {
        return Ok(String::new());
    }
    let input: Vec<u16> = text.encode_utf16().collect();
    let locale: Vec<u16> = "zh-CN\0".encode_utf16().collect();
    let length = i32::try_from(input.len())?;
    let flags = if traditional { 0x04000000 } else { 0x02000000 };
    // Source and destination lengths are explicit UTF-16 unit counts. Pointers
    // remain valid through both synchronous calls. The API does not retain them.
    let map = |dest, capacity| unsafe {
        LCMapStringEx(
            locale.as_ptr(),
            flags,
            input.as_ptr(),
            length,
            dest,
            capacity,
            std::ptr::null(),
            std::ptr::null(),
            0,
        )
    };
    let capacity = map(std::ptr::null_mut(), 0);
    if capacity == 0 {
        return Err(std::io::Error::last_os_error()).context("无法转换字幕字形");
    }
    let mut output = vec![0u16; capacity as usize];
    let count = map(output.as_mut_ptr(), capacity);
    if count == 0 {
        return Err(std::io::Error::last_os_error()).context("无法转换字幕字形");
    }
    Ok(String::from_utf16(&output[..count as usize])?)
}

#[cfg(not(windows))]
pub(crate) fn convert(_: &str, _: bool) -> Result<String> {
    anyhow::bail!("简繁转换需要 Windows 字形映射服务")
}

fn ass_time(milliseconds: u64) -> String {
    let cs = (milliseconds + 5) / 10;
    format!(
        "{}:{:02}:{:02}.{:02}",
        cs / 360000,
        (cs / 6000) % 60,
        (cs / 100) % 60,
        cs % 100
    )
}

fn ass_text(text: &str) -> String {
    text.trim()
        .replace('\\', "＼")
        .replace('{', "｛")
        .replace('}', "｝")
        .replace('\r', "")
        .replace('\n', "\\N")
}

pub(crate) fn bundle(options: &BTreeMap<String, String>) -> Result<()> {
    let (_, plan) = parse_plan_file(Path::new(option(options, "plan")?))?;
    let directory = Path::new(option(options, "directory")?);
    ensure!(!directory.exists(), "请选择尚不存在的字幕目录");
    let style_path = options.get("style-file");
    ensure!(
        style_path.is_some() || !options.contains_key("style-name"),
        "--style-name 需要 --style-file"
    );
    ensure!(
        style_path.is_none() || !options.contains_key("font-size"),
        "旧样式已含字号，请单独使用 --style-file 或 --font-size"
    );
    let imported = style_path
        .map(|path| legacy::select(Path::new(path), options.get("style-name")))
        .transpose()?;
    let font_size = options
        .get("font-size")
        .map(|v| v.parse::<u16>())
        .transpose()?
        .unwrap_or(48);
    ensure!((12..=120).contains(&font_size), "字幕字号范围为 12–120");
    let mut simplified = String::new();
    let mut traditional = String::new();
    let default_row = format!(
        "Style: Default,Microsoft YaHei UI,{font_size},&H00FFFFFF,&H00FFFFFF,&H00202020,&H80000000,0,0,0,0,100,100,0,0,1,2,1,2,60,60,50,1"
    );
    let (row, wrap) = imported
        .as_ref()
        .map_or((default_row.as_str(), "WrapStyle: 0"), |s| {
            (s.row.as_str(), "WrapStyle: 2\nScaledBorderAndShadow: yes")
        });
    let mut ass = format!(
        "[Script Info]\nScriptType: v4.00+\nPlayResX: 1920\nPlayResY: 1080\n{wrap}\n\n[V4+ Styles]\nFormat: Name, Fontname, Fontsize, PrimaryColour, SecondaryColour, OutlineColour, BackColour, Bold, Italic, Underline, StrikeOut, ScaleX, ScaleY, Spacing, Angle, BorderStyle, Outline, Shadow, Alignment, MarginL, MarginR, MarginV, Encoding\n{row}\n\n[Events]\nFormat: Layer, Start, End, Style, Name, MarginL, MarginR, MarginV, Effect, Text\n"
    );
    let mut count = 0;
    for cue in &plan.subtitles {
        let i = plan.keep.partition_point(|r| r.end <= cue.start);
        if !plan
            .keep
            .get(i)
            .is_some_and(|r| r.start <= cue.start && cue.end <= r.end)
        {
            continue;
        }
        let start = plan
            .output_position(cue.start)
            .context("无法映射字幕起点")?;
        let end = start + cue.end - cue.start;
        let seconds = |ts| plan.time_base.ticks_to_seconds(ts);
        let interval = format!(
            "{} --> {}",
            smartcut_core::format_srt_timestamp(seconds(start)),
            smartcut_core::format_srt_timestamp(seconds(end))
        );
        let cn = convert(cue.text.trim(), false)?;
        let tw = convert(cue.text.trim(), true)?;
        count += 1;
        simplified.push_str(&format!("{count}\n{interval}\n{cn}\n\n"));
        traditional.push_str(&format!("{count}\n{interval}\n{tw}\n\n"));
        let centis = |ts| (seconds(ts) * 1000.0).round() as u64;
        ass.push_str(&format!(
            "Dialogue: 0,{},{},Default,,0,0,0,,{}\n",
            ass_time(centis(start)),
            ass_time(centis(end)),
            ass_text(&cn)
        ));
    }
    ensure!(count > 0, "保留区间内没有完整的字幕，请先校对字幕时间");
    let mut files = vec![
        ("simplified.srt", simplified),
        ("traditional.srt", traditional),
        ("styled.ass", ass),
    ];
    if let Some(style) = &imported {
        files.push(("style-report.json", serde_json::to_string_pretty(style)?));
    }
    fs::create_dir(directory).context("无法创建新字幕目录")?;
    let mut created = Vec::new();
    for (name, data) in files {
        let path = directory.join(name);
        let result = (|| -> std::io::Result<()> {
            use std::io::Write;
            let mut file = fs::File::create_new(&path)?;
            created.push(path.clone());
            file.write_all(data.as_bytes())?;
            file.sync_all()
        })();
        if let Err(error) = result {
            for own in created {
                let _ = fs::remove_file(own);
            }
            let _ = fs::remove_dir(directory);
            return Err(error).context("字幕交付失败");
        }
    }
    println!(
        "{}",
        serde_json::json!({"ok":true,"directory":directory,"included":count,"omitted":plan.subtitles.len()-count,"style":imported})
    );
    Ok(())
}
