//! Evidence-based, deterministic proposal. No I/O or mutation of an edit plan.
use serde::{Deserialize, Serialize};

#[derive(Debug, Copy, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Span {
    pub start_ms: u64,
    pub end_ms: u64,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Request {
    pub duration_ms: u64,
    pub target_percent: u8,
    pub speech: Vec<Span>,
    #[serde(default)]
    pub quiet: Vec<Span>,
    #[serde(default)]
    pub locked: Vec<Span>,
    #[serde(default)]
    pub game_mode: bool,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Suggestion {
    pub keep: Vec<Span>,
    pub effective_ms: u64,
    pub target_ms: u64,
    pub actual_ms: u64,
    pub protected_ms: u64,
    pub source_ms: u64,
    pub target_percent: u8,
    pub reason: &'static str,
}

fn normalized(mut spans: Vec<Span>, join_touching: bool) -> Vec<Span> {
    spans.sort_unstable_by_key(|s| (s.start_ms, s.end_ms));
    let mut result = Vec::<Span>::new();
    for s in spans {
        if let Some(last) = result.last_mut()
            && (s.start_ms < last.end_ms || (join_touching && s.start_ms == last.end_ms))
        {
            last.end_ms = last.end_ms.max(s.end_ms);
            continue;
        }
        result.push(s);
    }
    result
}

fn gaps(spans: &[Span], duration: u64) -> Vec<Span> {
    let mut output = Vec::new();
    let mut cursor = 0;
    for s in spans {
        if cursor < s.start_ms {
            output.push(Span {
                start_ms: cursor,
                end_ms: s.start_ms,
            });
        }
        cursor = s.end_ms;
    }
    if cursor < duration {
        output.push(Span {
            start_ms: cursor,
            end_ms: duration,
        });
    }
    output
}

fn total(spans: &[Span]) -> u64 {
    spans.iter().map(|s| s.end_ms - s.start_ms).sum()
}

pub fn suggest(request: Request) -> Result<Suggestion, &'static str> {
    suggest_ranked(request, None)
}

/// The worker can rank sentence IDs. Only this function decides time boundaries.
pub fn suggest_ranked(
    request: Request,
    order: Option<&[usize]>,
) -> Result<Suggestion, &'static str> {
    let Request {
        duration_ms: duration,
        target_percent,
        speech,
        quiet,
        locked,
        game_mode,
    } = request;
    if duration == 0 || duration > i64::MAX as u64 || !(15..=100).contains(&target_percent) {
        return Err("时长或保留比例无效（需要 15–100%）");
    }
    if speech.is_empty() && !game_mode {
        return Err("没有可复核的语句，请先转写或手工设置保留段");
    }
    if [speech.len(), quiet.len(), locked.len()]
        .iter()
        .any(|&n| n > 200_000)
        || speech
            .iter()
            .chain(&quiet)
            .chain(&locked)
            .any(|s| s.start_ms >= s.end_ms || s.end_ms > duration)
    {
        return Err("证据区间数量或时间越界，请重新分析");
    }
    let mut priority: Vec<_> = (0..speech.len()).collect();
    if let Some(ids) = order {
        if ids.len() != speech.len() {
            return Err("句段排序缺少句段");
        }
        priority.fill(usize::MAX);
        for (rank, &id) in ids.iter().enumerate() {
            if id >= priority.len() || priority[id] != usize::MAX {
                return Err("句段排序有重复或越界的 ID");
            }
            priority[id] = rank;
        }
    }
    let mut indexed: Vec<_> = speech.into_iter().zip(priority).collect();
    indexed.sort_unstable_by_key(|(s, _)| (s.start_ms, s.end_ms));
    // Overlapping sentences are inseparable. Give the combined span its best member's priority.
    let mut groups: Vec<(Span, usize)> = Vec::new();
    for (span, priority) in indexed {
        if let Some((prev, best)) = groups.last_mut()
            && span.start_ms < prev.end_ms
        {
            prev.end_ms = prev.end_ms.max(span.end_ms);
            *best = (*best).min(priority);
        } else {
            groups.push((span, priority));
        }
    }
    let quiet = normalized(quiet, true);
    let locked = normalized(locked, true);
    let known = normalized(groups.iter().map(|(s, _)| *s).chain(quiet).collect(), true);
    let mut protected = gaps(&known, duration); // unclassified frames survive regardless of ratio
    protected.extend_from_slice(&locked);
    if game_mode && groups.is_empty() {
        protected.push(Span {
            start_ms: 0,
            end_ms: duration.min(1000),
        });
    }
    let mut candidates = Vec::new();
    let mut lock_index = 0;
    for (index, (s, rank)) in groups.iter().enumerate() {
        while lock_index < locked.len() && locked[lock_index].end_ms <= s.start_ms {
            lock_index += 1;
        }
        if index == 0
            || locked
                .get(lock_index)
                .is_some_and(|l| l.start_ms < s.end_ms)
        {
            protected.push(*s);
        } else {
            candidates.push((*s, *rank));
        }
    }
    let mut keep = normalized(protected, true);
    let protected_ms = total(&keep);
    if order.is_some() {
        candidates.sort_unstable_by_key(|(_, rank)| *rank);
    }
    let effective_ms = protected_ms
        + candidates
            .iter()
            .map(|(s, _)| s.end_ms - s.start_ms)
            .sum::<u64>();
    let target_ms = ((u128::from(effective_ms) * u128::from(target_percent) + 50) / 100) as u64;
    let mut actual_ms = protected_ms;
    for (s, _) in candidates {
        let next = actual_ms + s.end_ms - s.start_ms;
        // Keep a chronological prefix nearest to the requested budget. Do not cut inside a sentence.
        if actual_ms >= target_ms || next.abs_diff(target_ms) > actual_ms.abs_diff(target_ms) {
            break;
        }
        actual_ms = next;
        keep.push(s);
    }
    let reason = if game_mode && protected_ms > target_ms {
        "开头、镜头变化、未知内容或人工保护超过目标，已保留这些区间。"
    } else if protected_ms > target_ms {
        "首句、未判明内容或人工锁定区间超过目标，已优先保留。"
    } else if order.is_some() {
        "按模型优先级选取整句，再按源时间排列；首句、未知区间和人工锁定优先。"
    } else if actual_ms != target_ms {
        "按源时间保留整句；为避免截句，实际时长与目标略有差异。"
    } else {
        "达到目标；保留首句、未判明内容和人工锁定区间。"
    };
    Ok(Suggestion {
        keep: normalized(keep, true),
        effective_ms,
        target_ms,
        actual_ms,
        protected_ms,
        source_ms: duration,
        target_percent,
        reason,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    fn s(a: u64, b: u64) -> Span {
        Span {
            start_ms: a,
            end_ms: b,
        }
    }
    fn sample(percent: u8) -> Request {
        Request {
            duration_ms: 11000,
            target_percent: percent,
            speech: vec![
                s(0, 2000),
                s(3000, 5000),
                s(5000, 7000),
                s(8000, 9100),
                s(8800, 10000),
            ],
            quiet: vec![s(1900, 3100), s(7000, 8000)],
            locked: vec![],
            game_mode: false,
        }
    }
    #[test]
    fn protects_unknown_and_opening_without_cutting_overlapping_speech() {
        let x = suggest(sample(15)).unwrap();
        assert_eq!(x.keep, vec![s(0, 2000), s(10000, 11000)]);
        assert_eq!(
            (x.effective_ms, x.protected_ms, x.target_ms, x.actual_ms),
            (9000, 3000, 1350, 3000)
        );
        let x = suggest(sample(100)).unwrap();
        assert_eq!(x.keep, vec![s(0, 2000), s(3000, 7000), s(8000, 11000)]);
    }
    #[test]
    fn protects_entire_locked_utterance_and_locked_quiet() {
        let mut r = sample(15);
        r.locked = vec![s(2500, 2700), s(9050, 9100)];
        let x = suggest(r).unwrap();
        assert_eq!(x.keep, vec![s(0, 2000), s(2500, 2700), s(8000, 11000)]);
    }
    #[test]
    fn lower_targets_never_increase_effective_keep_and_unknown_is_protected() {
        let mut previous = 0;
        for n in 15..=100 {
            let mut r = sample(n);
            r.quiet.clear();
            let x = suggest(r).unwrap();
            assert!(x.actual_ms >= previous);
            assert_eq!(x.effective_ms, 11000);
            assert_eq!(total(&x.keep), x.actual_ms);
            previous = x.actual_ms;
        }
    }
    #[test]
    fn refuses_empty_speech_and_invalid_bounds() {
        let mut r = sample(15);
        r.speech.clear();
        assert!(suggest(r).is_err());
        let mut r = sample(60);
        r.locked = vec![s(99, 20000)];
        assert!(suggest(r).is_err());
    }

    #[test]
    fn ranked_overlap_is_atomic_and_unknown_and_first_survive() {
        // IDs 3 and 4 overlap. ID 4 ranks first and promotes the entire group.
        let ranked = suggest_ranked(sample(55), Some(&[4, 1, 0, 2, 3])).unwrap();
        assert_eq!(ranked.keep, vec![s(0, 2000), s(8000, 11000)]);
        for bad in [&[0, 1, 2, 3, 3][..], &[0, 1], &[0, 1, 2, 3, 5]] {
            assert!(suggest_ranked(sample(55), Some(bad)).is_err());
        }
    }

    #[test]
    fn silent_game_protects_visual_event_and_intro() {
        let mut r = sample(15);
        r.game_mode = true;
        r.speech.clear();
        r.quiet = vec![s(0, 11000)];
        r.locked = vec![s(6000, 8000)];
        let result = suggest(r).unwrap();
        assert_eq!(result.keep, vec![s(0, 1000), s(6000, 8000)]);
    }
}
