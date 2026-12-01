use anyhow::{Context, Result, bail, ensure};
use serde::Serialize;
use serde_json::{Map, Value};
use std::{collections::BTreeMap, fs::File, io::Read, path::Path};

const FIELDS: [&str; 9] = [
    "font",
    "size",
    "color",
    "outline",
    "outline_color",
    "shadow",
    "shadow_color",
    "align",
    "margin_v",
];
const LIMIT: u64 = 1_048_576;

#[derive(Serialize)]
pub(super) struct ImportedStyle {
    pub(super) name: String,
    format: &'static str,
    mapped: BTreeMap<String, String>,
    defaulted: Vec<&'static str>,
    ignored: BTreeMap<String, &'static str>,
    color_note: &'static str,
    #[serde(skip)]
    pub(super) row: String,
}

fn rgb(value: &Value) -> Result<String> {
    let value = value.as_str().context("需要 #RGB 或 #RRGGBB 颜色")?;
    let hex = value.strip_prefix('#').unwrap_or(value);
    ensure!(
        matches!(hex.len(), 3 | 6) && hex.bytes().all(|b| b.is_ascii_hexdigit()),
        "需要 #RGB 或 #RRGGBB 颜色"
    );
    let full = if hex.len() == 3 {
        hex.chars().flat_map(|c| [c, c]).collect::<String>()
    } else {
        hex.to_owned()
    }
    .to_ascii_uppercase();
    Ok(format!("&H00{}{}{}", &full[4..], &full[2..4], &full[..2]))
}

fn number(value: &Value, min: f64, max: f64, integer: bool) -> Result<String> {
    let n = value.as_f64().context("需要数值")?;
    ensure!(
        (min..=max).contains(&n) && (!integer || n.fract() == 0.0),
        "数值超出支持范围 {min}–{max} 或格式不符"
    );
    Ok(n.to_string())
}

fn import(name: &str, format: &'static str, fields: &Map<String, Value>) -> Result<ImportedStyle> {
    let mut mapped = BTreeMap::new();
    let mut ignored = BTreeMap::new();
    for (key, value) in fields {
        let item = match key.as_str() {
            "font" => {
                let font = value.as_str().context("font 需要字体名称")?;
                ensure!(
                    !font.trim().is_empty()
                        && !font.contains(',')
                        && !font.chars().any(char::is_control),
                    "font 需要无逗号和控制符的字体名称"
                );
                Ok(font.trim().to_string())
            }
            "size" => number(value, 1.0, 1080.0, true),
            "color" | "outline_color" | "shadow_color" => rgb(value),
            "outline" | "shadow" => number(value, 0.0, 1080.0, false),
            "align" => number(value, 1.0, 9.0, true),
            "margin_v" => number(value, 0.0, 1080.0, true),
            other => {
                let reason = match other {
                    "max_chars" | "max_lines" | "semantic_target_chars" | "semantic_max_chars" => {
                        "旧版分页参数；采用当前计划中已校对的字幕和时间"
                    }
                    "outline_alpha" => "旧版 ASS 写出器未读取此字段",
                    _ => "未识别的旧版字段",
                };
                ignored.insert(key.clone(), reason);
                continue;
            }
        }
        .with_context(|| format!("样式“{name}”的 {key} 无效"))?;
        mapped.insert(key.clone(), item);
    }
    ensure!(!mapped.is_empty(), "样式“{name}”没有可映射的外观字段");
    let defaulted = FIELDS
        .into_iter()
        .filter(|key| !mapped.contains_key(*key))
        .collect();
    let get =
        |key: &str, fallback: &'static str| mapped.get(key).map(String::as_str).unwrap_or(fallback);
    let row = format!(
        "Style: Default,{},{},{},&H00FFFFFF,{},{},0,0,0,0,100,100,0,0,1,{},{},{},40,40,{},1",
        get("font", "思源黑体 CN Medium"),
        get("size", "54"),
        get("color", "&H00FFFFFF"),
        get("outline_color", "&H00101010"),
        get("shadow_color", "&H00000000"),
        get("outline", "3"),
        get("shadow", "2"),
        get("align", "2"),
        get("margin_v", "46")
    );
    Ok(ImportedStyle {
        name: name.to_owned(),
        format,
        mapped,
        defaulted,
        ignored,
        row,
        color_note: "RGB 按样式配置生成不透明 ASS 颜色。旧版 ASS 写出器可能把主色与描边写成全透明。",
    })
}

pub(super) fn read(path: &Path) -> Result<Vec<ImportedStyle>> {
    let mut data = Vec::new();
    File::open(path)
        .context("无法打开旧字幕样式")?
        .take(LIMIT + 1)
        .read_to_end(&mut data)?;
    ensure!(data.len() as u64 <= LIMIT, "旧字幕样式文件超过 1 MiB");
    let root: Value =
        serde_json::from_slice(data.strip_prefix(&[0xef, 0xbb, 0xbf]).unwrap_or(&data))
            .context("字幕样式不是 UTF-8 JSON")?;
    let object = root.as_object().context("需要字幕样式对象或命名样式库")?;
    ensure!(!object.is_empty(), "字幕样式文件为空");
    if object.values().all(Value::is_object) {
        object
            .iter()
            .map(|(name, v)| {
                ensure!(!name.trim().is_empty(), "样式名称为空");
                import(name, "collection", v.as_object().unwrap())
            })
            .collect()
    } else {
        Ok(vec![import("当前样式", "single", object)?])
    }
}

pub(super) fn select(path: &Path, name: Option<&String>) -> Result<ImportedStyle> {
    let mut styles = read(path)?;
    if let Some(name) = name {
        return styles
            .into_iter()
            .find(|s| s.name == *name)
            .context("没有这个字幕样式");
    }
    if styles.len() == 1 {
        return Ok(styles.remove(0));
    }
    bail!("样式库包含多项，请使用 --style-name 选择一个样式")
}
