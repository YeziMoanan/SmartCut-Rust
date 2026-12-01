use super::*;
use smartcut_store::Store;

const SETTING: &str = "legacy_edit_preferences_v1";

pub(super) fn current() -> Result<Value> {
    from_store(&store()?)
}

pub(crate) fn from_store(database: &Store) -> Result<Value> {
    Ok(serde_json::from_str(
        &database
            .get_setting(SETTING)?
            .unwrap_or_else(|| "{}".into()),
    )?)
}

pub(super) fn process(data: &Value, apply: bool) -> Result<Value> {
    let obj = data.as_object().context("旧设置应是一个 JSON 对象")?;
    let mut mapped = json!({});
    let mut notes = Vec::new();
    let mut recognized = 0;
    for (name, value) in obj {
        match name.as_str() {
            "keep_ratio" => {
                let n = value
                    .as_f64()
                    .or_else(|| value.as_str()?.parse::<f64>().ok())
                    .context("保留比例无效")?;
                let percent = if n <= 1.0 { n * 100.0 } else { n };
                ensure!((15.0..=100.0).contains(&percent), "保留比例超出 15–100%");
                mapped["keepPercent"] = json!(percent.round() as u8);
            }
            "cut_level" if !obj.contains_key("keep_ratio") => {
                mapped["keepPercent"] = json!(match value.as_str() {
                    Some("light") => 90,
                    Some("medium") => 75,
                    Some("heavy") => 45,
                    _ => bail!("旧剪辑力度无效"),
                });
            }
            "cut_level" => {}
            "edit_mode" => {
                mapped["gameMode"] = match value.as_str() {
                    Some("gameplay" | "game" | "游戏实况" | "游戏") => true,
                    Some("general" | "off" | "generic" | "通用" | "通用视频") => false,
                    _ => bail!("不支持的旧剪辑模式"),
                }
                .into();
            }
            "model" => match value.as_str() {
                Some(
                    "large-v3" | "medium" | "small" | "base" | "tiny" | "large-v2"
                    | "large-v3-turbo",
                ) => {
                    mapped["asrModelHint"] = value.clone();
                    notes.push("model 仅保留档位提示，请在本地语音模型区选择或准备文件。");
                }
                _ => notes.push("旧模型名称无法识别，请重新选择模型。"),
            },
            "media_tools_dir" => {
                notes.push("media_tools_dir 需在媒体工具区重新选取并检测。");
            }
            "llm_provider" | "llm_api_base_url" | "llm_api_key" | "llm_api_model"
            | "llm_api_timeout" => notes.push("云服务地址、凭据和启用状态需重新配置。"),
            _ => continue,
        }
        recognized += 1;
    }
    ensure!(recognized > 0, "没有识别到旧版设置字段");
    notes.sort();
    notes.dedup();
    if apply {
        ensure!(
            mapped.as_object().is_some_and(|v| !v.is_empty()),
            "没有可导入的剪辑或模型偏好"
        );
        let mut db = store()?;
        let previous = db.get_setting(SETTING)?;
        let mut merged: Value = serde_json::from_str(previous.as_deref().unwrap_or("{}"))?;
        for (key, value) in mapped.as_object().unwrap() {
            merged[key] = value.clone();
        }
        ensure!(
            db.compare_setting(SETTING, previous.as_deref(), &merged.to_string())?,
            "偏好已被另一个窗口修改，请重试"
        );
        mapped = merged;
    }
    Ok(json!({"preferences":mapped, "notes":notes, "unrecognizedFields":obj.len()-recognized}))
}
