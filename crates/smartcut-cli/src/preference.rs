//! A small user-owned classifier. Training and validation recordings are kept disjoint.
use super::{Ranked, Reason, Utterance, read_bounded};
use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
};

const KEY: &str = "sentence-preference-v1";
const MAX_SAMPLES: usize = 8192;
const NAMES: &[&str] = &[
    "短句",
    "长句",
    "含数字",
    "提问",
    "解释原因",
    "总结或结论",
    "步骤或动作",
    "填充语",
    "重复字音",
    "第一人称",
];
const N: usize = 10;

#[derive(Serialize, Deserialize, Clone, PartialEq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Sample {
    source: String,
    stream: u32,
    start_ms: u64,
    end_ms: u64,
    text: String,
    keep: bool,
    evaluation: bool,
}

#[derive(Serialize, Deserialize, Clone)]
struct Model {
    id: String,
    bias: f64,
    weights: [f64; N],
    train: [usize; 2],
    validation: [usize; 2],
    correct: [usize; 2],
    train_sources: usize,
    validation_sources: usize,
    #[serde(default)]
    duplicate_validation: usize,
}
#[derive(Serialize, Deserialize, Default)]
struct State {
    samples: BTreeMap<String, Sample>,
    candidate: Option<Model>,
    active: Option<Model>,
}

fn features(text: &str) -> [bool; N] {
    let z: Vec<_> = text.chars().filter(|c| !c.is_whitespace()).collect();
    let contains = |words: &[&str]| words.iter().any(|s| text.contains(s));
    [
        z.len() <= 8,
        z.len() >= 24,
        z.iter().any(|c| c.is_numeric()),
        contains(&["?", "？", "为什么", "怎么", "如何"]),
        contains(&["因为", "由于", "原因", "意味着", "说明"]),
        contains(&["总结", "结论", "结果", "所以", "关键", "最终"]),
        contains(&[
            "首先", "然后", "接着", "第一", "第二", "步骤", "打开", "设置",
        ]),
        contains(&["嗯", "呃", "额", "那个", "就是说", "怎么说", "啊这"]),
        z.windows(2).any(|p| p[0] == p[1] && p[0].is_alphanumeric()),
        contains(&["我", "我们"]),
    ]
}
fn normalized_text(s: &str) -> String {
    s.chars()
        .filter(|c| c.is_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect()
}
fn score(model: &Model, text: &str) -> f64 {
    model.bias
        + features(text)
            .iter()
            .zip(model.weights)
            .filter_map(|(on, w)| on.then_some(w))
            .sum::<f64>()
}
fn build(samples: &BTreeMap<String, Sample>) -> Result<Model> {
    let mut train = [0; 2];
    let mut counts = [[0; N]; 2];
    let mut train_sources = BTreeSet::new();
    let mut validation_sources = BTreeSet::new();
    let mut training_text = BTreeSet::new();
    for s in samples.values() {
        let class = usize::from(s.keep);
        if s.evaluation {
            validation_sources.insert(&s.source);
        } else {
            train[class] += 1;
            train_sources.insert(&s.source);
            training_text.insert(normalized_text(&s.text));
            for (i, on) in features(&s.text).into_iter().enumerate() {
                counts[class][i] += usize::from(on);
            }
        }
    }
    ensure!(
        train_sources.is_disjoint(&validation_sources),
        "同一素材不能同时用于训练与评估"
    );
    ensure!(
        train.iter().all(|n| *n > 0),
        "训练集中需要人工保留和移除两类标注"
    );
    // Bernoulli naive Bayes with equal priors and Laplace smoothing.
    let mut weights = [0.0; N];
    let mut bias = 0.0;
    for (i, weight) in weights.iter_mut().enumerate() {
        let p = |class: usize| (counts[class][i] + 1) as f64 / (train[class] + 2) as f64;
        let absent = ((1.0 - p(1)) / (1.0 - p(0))).ln();
        bias += absent;
        *weight = (p(1) / p(0)).ln() - absent;
    }
    let id = format!("{:x}", Sha256::digest(serde_json::to_vec(samples)?))[..16].to_owned();
    let mut model = Model {
        id,
        bias,
        weights,
        train,
        validation: [0; 2],
        correct: [0; 2],
        train_sources: train_sources.len(),
        validation_sources: 0,
        duplicate_validation: 0,
    };
    validation_sources.clear();
    for s in samples.values().filter(|s| s.evaluation) {
        if training_text.contains(&normalized_text(&s.text)) {
            model.duplicate_validation += 1;
            continue;
        }
        validation_sources.insert(&s.source);
        model.validation[usize::from(s.keep)] += 1;
        if (score(&model, &s.text) > 0.0) == s.keep {
            model.correct[usize::from(s.keep)] += 1;
        }
    }
    model.validation_sources = validation_sources.len();
    ensure!(
        model.validation.iter().all(|n| *n > 0),
        "排除与训练集重复的台词后，独立评估集仍需包含保留和移除两类"
    );
    Ok(model)
}
fn quality(m: &Model) -> f64 {
    (m.correct[0] as f64 / m.validation[0] as f64 + m.correct[1] as f64 / m.validation[1] as f64)
        / 2.0
}
fn report(m: &Model) -> Value {
    json!({"id":m.id,"train":m.train,"validation":m.validation,"correct":m.correct,"balancedAccuracy":quality(m),"trainSources":m.train_sources,"validationSources":m.validation_sources,"excludedTrainingTextMatches":m.duplicate_validation})
}
fn summary(s: &State) -> Value {
    let mut counts = [[0_usize; 2]; 2];
    for sample in s.samples.values() {
        counts[usize::from(sample.evaluation)][usize::from(sample.keep)] += 1;
    }
    json!({"ok":true,"counts":counts,"candidate":s.candidate.as_ref().map(report),"active":s.active.as_ref().map(report)})
}

pub(super) fn rank(segments: &[Utterance]) -> Result<Ranked> {
    let (_, state) = load(&crate::store()?)?;
    let model = state
        .active
        .context("尚未采用偏好模型。请先训练、检查评估结果，再点采用。")?;
    let mut rows = Vec::new();
    for (i, segment) in segments.iter().enumerate() {
        ensure!(
            segment.id == i && (1..=300).contains(&segment.text.chars().count()),
            "偏好排序句段无效或超过 300 字"
        );
        let value = score(&model, &segment.text);
        let mut cues: Vec<_> = features(&segment.text)
            .into_iter()
            .enumerate()
            .filter(|(i, on)| *on && model.weights[*i].abs() > 0.01)
            .collect();
        cues.sort_by(|(a, _), (b, _)| model.weights[*b].abs().total_cmp(&model.weights[*a].abs()));
        let cues: Vec<_> = cues
            .into_iter()
            .take(2)
            .map(|(i, _)| format!("{} {:+.2}", NAMES[i], model.weights[i]))
            .collect();
        let detail = if cues.is_empty() {
            "按已学特征的缺失基线评分".to_owned()
        } else {
            cues.join("，")
        };
        rows.push((i, value, format!("偏好分 {value:+.2}，{detail}。")));
    }
    rows.sort_by(|a, b| b.1.total_cmp(&a.1).then(a.0.cmp(&b.0)));
    Ok(Ranked {
        model: format!("本地偏好 {}", model.id),
        ranked_ids: rows.iter().map(|r| r.0).collect(),
        reasons: rows
            .into_iter()
            .map(|(id, _, reason)| Reason { id, reason })
            .collect(),
    })
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Review {
    source: String,
    stream: u32,
    evaluation: bool,
    keep: bool,
    rows: Vec<Row>,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Row {
    start_ms: u64,
    end_ms: u64,
    text: String,
}
fn label(state: &mut State, input: Review, forget: bool) -> Result<()> {
    ensure!(
        input.source.len() == 64 && input.source.bytes().all(|b| b.is_ascii_hexdigit()),
        "素材标识需为 SHA-256"
    );
    ensure!(
        (1..=5000).contains(&input.rows.len()),
        "请选择 1–5000 条转写"
    );
    let source = input.source.to_ascii_lowercase();
    if !forget {
        ensure!(
            !state
                .samples
                .values()
                .any(|s| s.source == source && s.evaluation != input.evaluation),
            "本素材已用于另一分组，训练与评估请使用完全独立的素材"
        );
    }
    let mut changed = false;
    for row in input.rows {
        ensure!(
            row.end_ms > row.start_ms
                && (1..=300).contains(&row.text.chars().count())
                && !normalized_text(&row.text).is_empty(),
            "句段时间或文本无效"
        );
        let key = format!("{source}-{}-{}-{}", input.stream, row.start_ms, row.end_ms);
        if forget {
            changed |= state.samples.remove(&key).is_some();
        } else {
            let sample = Sample {
                source: source.clone(),
                stream: input.stream,
                start_ms: row.start_ms,
                end_ms: row.end_ms,
                text: row.text,
                keep: input.keep,
                evaluation: input.evaluation,
            };
            changed |= state.samples.get(&key) != Some(&sample);
            state.samples.insert(key, sample);
        }
    }
    ensure!(
        state.samples.len() <= MAX_SAMPLES,
        "已达到本地样本上限 8192"
    );
    if changed {
        state.candidate = None;
        if forget {
            state.active = None;
        }
    }
    Ok(())
}

fn load(db: &smartcut_store::Store) -> Result<(Option<String>, State)> {
    let old = db.get_setting(KEY)?;
    let state = old
        .as_deref()
        .map(serde_json::from_str)
        .transpose()?
        .unwrap_or_default();
    Ok((old, state))
}
pub(super) fn command(options: &BTreeMap<String, String>) -> Result<()> {
    let act = crate::option(options, "preference")?;
    if act == "identify" {
        let path = Path::new(crate::option(options, "source")?);
        ensure!(path.is_file(), "请选择已导入的源素材");
        let digest = crate::media::sha256_file(path, &crate::ai::cancellation_receiver(), 0, 0)?;
        println!("{}", json!({"ok":true,"source":digest}));
        return Ok(());
    }
    let mut db = crate::store()?;
    let (old, mut state) = load(&db)?;
    match act {
        "status" => {
            println!("{}", summary(&state));
            return Ok(());
        }
        "label" | "forget" => {
            let bytes = read_bounded(
                Path::new(crate::option(options, "request")?),
                8 * 1024 * 1024,
            )?;
            label(&mut state, serde_json::from_slice(&bytes)?, act == "forget")?;
        }
        "train" => state.candidate = Some(build(&state.samples)?),
        "adopt" => {
            let candidate = state.candidate.clone().context("没有可采用的已评估模型")?;
            ensure!(
                crate::option(options, "id")? == candidate.id,
                "评估模型已变更，请刷新后核对"
            );
            state.active = Some(candidate);
        }
        "disable" => state.active = None,
        _ => bail!("未知偏好操作"),
    }
    ensure!(
        db.compare_setting(KEY, old.as_deref(), &serde_json::to_string(&state)?)?,
        "标注或模型已在另一窗口修改，请刷新后重试"
    );
    println!("{}", summary(&state));
    Ok(())
}
