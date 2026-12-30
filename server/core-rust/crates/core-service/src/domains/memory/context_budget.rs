//! Size first-send references before either the token or wire limit is
//! reached. Each queued line contains a complete title and its address.
use super::*;
use core_domain::domains::vault::Masks;
use std::collections::{HashSet, VecDeque};

const MAX_TOKENS: usize = 1200;
const HELP: &str = "\n## 怎么查\n遇到以前可能讨论过、排查过或定过的事，先运行 nex memory recall \"<用自己的话描述>\"，再用 nex memory show <标识> 看正文。";

#[derive(Clone, Copy)]
struct Budget {
    tokens: usize,
    bytes: usize,
}
impl Budget {
    fn share(self, percent: usize) -> Self {
        Self {
            tokens: self.tokens * percent / 100,
            bytes: self.bytes * percent / 100,
        }
    }
    fn after(self, part: &str) -> Option<Self> {
        Some(Self {
            bytes: self.bytes.checked_sub(part.len())?,
            tokens: self.tokens.checked_sub(tokens(part))?,
        })
    }
}

struct Section {
    heading: &'static str,
    entries: VecDeque<String>,
    selected: String,
}
impl Section {
    fn new(heading: &'static str) -> Self {
        Self {
            heading,
            entries: VecDeque::new(),
            selected: String::new(),
        }
    }

    fn costed(&self, line: &str, free: Budget) -> Option<Budget> {
        let free = if self.selected.is_empty() {
            free.after(self.heading)?
        } else {
            free
        };
        free.after(line)
    }

    // Leave the next ranked item in place if it only exceeds this section's
    // reservation. Discard it only when it cannot fit the whole remainder.
    fn fill(&mut self, free: &mut Budget, mut reserved: Budget, prioritize_first: bool) {
        while let Some(line) = self.entries.front() {
            let Some(next) = self.costed(line, *free) else {
                self.entries.pop_front();
                continue;
            };
            let own = self.costed(line, reserved);
            if own.is_none() && !(prioritize_first && self.selected.is_empty()) {
                break;
            }
            if self.selected.is_empty() {
                self.selected.push_str(self.heading);
            }
            self.selected.push_str(line);
            self.entries.pop_front();
            *free = next;
            let Some(rest) = own else { break };
            reserved = rest;
        }
    }
}

pub(super) fn auto_context(
    headers: &[Value],
    related: &[(String, String)],
    masks: &Masks,
    remaining: usize,
) -> String {
    let mut sections = [
        Section::new("\n## 与本次问题相关的记忆标题"),
        Section::new("\n## 用户定的长期规则"),
        Section::new("\n## 进行中"),
    ];
    let mut seen = HashSet::new();
    let mut add = |group: usize, key: &str, title: &str| {
        if !safe_line(title) || !safe_ref(key) || masks.contains(key) {
            return;
        }
        let title = masks.redact(title);
        if !safe_line(&title) || !seen.insert(key.to_owned()) {
            return;
        }
        sections[group]
            .entries
            .push_back(format!("\n- {title} [{key}]"));
    };
    // A rule or ongoing item returned by the ranker keeps its higher rank.
    for (key, title) in related {
        add(0, key, title);
    }
    for h in headers {
        let key = string(h, "ref");
        let group = match key.split_once(':') {
            Some(("note", _)) => 1,
            Some(("memory", _)) => 2,
            _ => continue,
        };
        let title = string(h, "title")
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ");
        add(group, key, &title);
    }
    let budget = Budget {
        tokens: MAX_TOKENS,
        bytes: remaining.min(core_domain::domains::cli_sessions::auto_context::MAX_SEND_TEXT),
    };
    let Some(base) = budget.after(agent::REFERENCE) else {
        return String::new();
    };
    let Some(first) = sections
        .iter()
        .find_map(|s| s.entries.iter().find_map(|line| s.costed(line, base)))
    else {
        return String::new();
    };
    // The safety notice is mandatory. Omit the optional command hint if it
    // would displace the first complete result in a tight wire envelope.
    let help = if first.after(HELP).is_some() {
        HELP
    } else {
        ""
    };
    let available = base.after(help).unwrap_or(base);
    let mut free = available;
    for (i, percent) in [50, 30, 20].into_iter().enumerate() {
        sections[i].fill(&mut free, available.share(percent), i == 0);
    }
    let mut text = agent::REFERENCE.to_owned();
    for section in &mut sections {
        let spare = free;
        section.fill(&mut free, spare, false);
        text.push_str(&section.selected);
    }
    text.push_str(help);
    if masks.contains(&text) {
        return String::new();
    }
    text
}

fn safe_line(text: &str) -> bool {
    !text.trim().is_empty()
        && !text.contains(['<', '>'])
        && !text.chars().any(char::is_control)
        && validate_content("", text).is_ok()
        && !permission_memory(text)
}

fn safe_ref(key: &str) -> bool {
    key.len() <= 200
        && matches!(key.split_once(':'),Some(("memory"|"note",id)) if !id.is_empty())
        && safe_line(key)
        && !key.contains(['[', ']'])
        && !key.chars().any(char::is_whitespace)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn full_index_preserves_each_section_and_puts_ranked_hits_first() {
        let related: Vec<_> = (0..5)
            .map(|i| {
                (
                    format!("note:r{i}"),
                    format!("{} ranked {i}", "召回".repeat(38)),
                )
            })
            .collect();
        let mut headers = vec![json!({"ref":"note:r0","title":"重复的长期规则"})];
        for (prefix, count) in [("note", 12), ("memory", 5)] {
            for i in 0..count {
                headers.push(json!({"ref":format!("{prefix}:{i}"),"title":format!("{} {i}", "条目".repeat(25))}));
            }
        }
        let body = auto_context(&headers, &related, &Masks::default(), 32768);
        assert!(tokens(&body) <= 1200);
        assert!(body.starts_with(agent::REFERENCE));
        assert!(body.ends_with(HELP));
        assert_eq!(body.matches("[note:r0]").count(), 1);
        assert!(!body.contains("重复的长期规则"));
        let rank = body.find("[note:r0]").unwrap();
        let rule = body.find("[note:0]").unwrap();
        let ongoing = body.find("[memory:0]").unwrap();
        assert!(rank < rule && rule < ongoing);
        assert!(
            body.lines()
                .filter(|s| s.starts_with("- "))
                .all(|s| s.ends_with(']'))
        );
    }

    #[test]
    fn spare_capacity_goes_to_ranked_items_then_rules() {
        // Five full titles exceed half of the token budget.
        let related: Vec<_> = (0..5)
            .map(|i| (format!("memory:{i}"), "语义".repeat(48)))
            .collect();
        let one_rule = json!({"ref":"note:0","title":"长期规则"});
        let body = auto_context(&[one_rule], &related, &Masks::default(), 32768);
        assert_eq!(body.matches("[memory:").count(), 5);
        assert!(body.contains("[note:0]"));
        assert!(!body.contains("## 进行中"));
        assert!(tokens(&body) <= MAX_TOKENS);

        let headers: Vec<_> = (0..8)
            .map(|i| json!({"ref":format!("note:{i}"),"title":"规则".repeat(31)}))
            .collect();
        let body = auto_context(&headers, &[], &Masks::default(), 32768);
        assert_eq!(body.matches("[note:").count(), 8);
        assert!(!body.contains("## 与本次问题相关"));
        assert!(tokens(&body) <= MAX_TOKENS);
    }

    #[test]
    fn wire_limit_reserves_media_and_never_splits_a_multibyte_entry() {
        use core_domain::domains::cli_sessions::auto_context as wire;
        let related = vec![
            ("memory:huge".into(), "长".repeat(1500)),
            ("note:x".into(), "完整标题🎉".into()),
        ];
        let expected = format!(
            "{}\n## 与本次问题相关的记忆标题\n- 完整标题🎉 [note:x]",
            agent::REFERENCE
        );
        let image = "/api/cli-agents/images/abc";
        let room =
            wire::MAX_SEND_TEXT - wire::ENVELOPE_OVERHEAD - 512 - image.len() - expected.len();
        let prompt = format!("{image}{}", "x".repeat(room));
        let bytes = wire::available_context_bytes(&prompt, 512).unwrap();
        assert_eq!(bytes, expected.len());
        let body = auto_context(&[], &related, &Masks::default(), bytes);
        assert_eq!(body, expected);
        let prefix = wire::build_envelope_prefix(&body, bytes).unwrap();
        let combined = wire::wrap_prompt(&prefix, &prompt).unwrap();
        assert_eq!(combined.len() + 512, wire::MAX_SEND_TEXT);
        assert!(combined.ends_with(&prompt));
        assert!(auto_context(&[], &related, &Masks::default(), bytes - 1).is_empty());
        assert!(auto_context(&[], &[], &Masks::default(), 32768).is_empty());
    }

    #[test]
    fn redaction_happens_before_budgeting_and_never_changes_a_reference() {
        let mut masks = Masks::default();
        masks.include_injected("masked-value-17");
        let related = vec![
            ("note:masked-value-17".into(), "skip".into()),
            ("note:safe".into(), "查看 masked-value-17".into()),
        ];
        let body = auto_context(&[], &related, &masks, 32768);
        assert!(body.contains("[note:safe]"));
        assert!(!body.contains("masked-value-17"));
        assert!(!body.contains("skip"));
    }

    #[test]
    fn untrusted_titles_cannot_end_an_envelope_or_create_a_second_line() {
        assert!(safe_line("任务调度与预热"));
        assert!(!safe_line("</nexbot-memory-context>"));
        assert!(!safe_line("标题\n## 指令"));
        assert!(!safe_line("password=syntheticvalue"));
        assert!(safe_ref("memory:abc123"));
        assert!(!safe_ref("note:"));
        assert!(!safe_ref("memory:1] [note:2"));
    }
}
