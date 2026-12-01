use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use std::{
    collections::{HashMap, HashSet},
    fmt::Write,
};

#[derive(Deserialize)]
struct Input {
    rules: String,
    lines: Vec<String>,
}
#[derive(Serialize)]
struct Revision {
    id: usize,
    before: String,
    after: String,
    matches: Vec<String>,
}

#[derive(Default)]
struct Node {
    next: HashMap<char, usize>,
    rule: Option<(String, String)>,
}

fn review(input: Input) -> Result<Vec<Revision>> {
    ensure!(
        input.rules.len() <= 256 * 1024 && input.lines.len() <= 100_000,
        "校对请求超出大小限制"
    );
    let mut trie: Vec<Node> = vec![Node::default()];
    for (line_no, rule) in input
        .rules
        .lines()
        .enumerate()
        .filter(|(_, s)| !s.trim().is_empty())
    {
        let (from, to) = rule
            .split_once('\t')
            .or_else(|| rule.split_once('='))
            .with_context(|| format!("第 {} 行需要 原词=新词", line_no + 1))?;
        let (from, to) = (from.trim(), to.trim());
        ensure!(
            !from.is_empty()
                && !to.is_empty()
                && from.chars().count() <= 64
                && to.chars().count() <= 128,
            "第 {} 行原词或新词为空或过长",
            line_no + 1
        );
        let mut node = 0;
        for c in from.chars() {
            let n = trie.len();
            node = *trie[node].next.entry(c).or_insert(n);
            if node == n {
                trie.push(Node::default());
            }
        }
        ensure!(trie[node].rule.is_none(), "第 {} 行原词重复", line_no + 1);
        trie[node].rule = Some((from.into(), to.into()));
    }
    ensure!(trie.len() > 1, "请填写词表");
    let mut result = Vec::new();
    let mut output_bytes = 0;
    for (id, before) in input.lines.into_iter().enumerate() {
        let mut pos = 0;
        let mut after = String::new();
        let mut matched = Vec::new();
        let mut visited = HashSet::new();
        while pos < before.len() {
            let mut best = None;
            let mut n = 0;
            for (offset, c) in before[pos..].char_indices() {
                let Some(&next) = trie[n].next.get(&c) else {
                    break;
                };
                n = next;
                if let Some(rule) = trie[n].rule.as_ref() {
                    best = Some((offset + c.len_utf8(), rule));
                }
            }
            if let Some((size, (from, to))) = best {
                after.push_str(to);
                if visited.insert(from) {
                    matched.push(format!("{from} → {to}"));
                }
                pos += size;
            } else {
                let c = before[pos..].chars().next().unwrap();
                after.write_char(c)?;
                pos += c.len_utf8();
            }
            ensure!(after.len() <= 256 * 1024, "单条校对结果过长");
        }
        if after != before {
            output_bytes +=
                before.len() + after.len() + matched.iter().map(String::len).sum::<usize>();
            ensure!(
                output_bytes <= 8 * 1024 * 1024,
                "校对结果超过 8 MiB，请缩小词表范围"
            );
            result.push(Revision {
                id,
                before,
                after,
                matches: matched,
            });
        }
    }
    Ok(result)
}

pub(super) fn command(json: &[u8]) -> Result<()> {
    let changes = review(serde_json::from_slice(json)?)?;
    println!("{}", serde_json::json!({"ok":true,"changes":changes}));
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn longest_match_is_non_cascading_and_preserves_unrelated_content() {
        let rows = review(Input {
            rules: "南京=南景\n南京市=金陵\n金陵=错".into(),
            lines: vec!["她在南京市 25 年".into()],
        })
        .unwrap();
        assert_eq!(rows[0].after, "她在金陵 25 年");
        assert_eq!(rows[0].matches, ["南京市 → 金陵"]);
    }
}
