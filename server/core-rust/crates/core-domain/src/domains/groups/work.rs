//! Local retrieval for owner messages. Only the store can resolve a decision to a board.
use crate::domains::memory::query_terms;
use std::collections::HashSet;

pub const MAX_CANDIDATES: usize = 8;
const HOUR_MS: i64 = 3_600_000;
const GENERIC_TERMS: &[&str] = &[
    "继续", "之前", "上次", "那个", "这个", "帮我", "看看", "一下", "工作", "任务", "方案", "the",
    "please", "continue",
];

#[derive(Clone, Debug, PartialEq)]
pub struct WorkCandidate {
    pub id: String,
    pub title: String,
    pub goal: String,
    pub status: String,
    pub updated_at: i64,
}

/// Text has been redacted in the workspace. The snapshot sequence and routing
/// thresholds are for local use only.
#[derive(Clone, Debug, PartialEq)]
pub struct WorkInput {
    pub message: String,
    pub recent: Vec<String>,
    pub candidates: Vec<WorkCandidate>,
    pub through_seq: i64,
    pub privacy_epoch: i64,
    pub minimum: f64,
    pub margin: f64,
}

#[derive(Clone, Debug, PartialEq)]
pub enum WorkDecision {
    None,
    Attach(String),
    Create,
    Ambiguous(Vec<String>),
}

/// A topic mentioned by name can bring back old work. For implicit follow-ups
/// keep only the last day of activity or two hours after completion.
pub fn shortlist(message: &str, candidates: Vec<WorkCandidate>, now: i64) -> Vec<WorkCandidate> {
    let message = message.trim().to_lowercase();
    if message.is_empty() {
        return Vec::new();
    }
    // Use the shared Han bigrams and case-folded identifiers. Generic requests
    // to continue aren't by themselves evidence for resurfacing older work.
    let terms: HashSet<_> = query_terms(&message)
        .bigrams
        .into_iter()
        .filter(|s| s.chars().count() >= 2 && !GENERIC_TERMS.contains(&s.as_str()))
        .collect();
    let hits = |text: &str| {
        query_terms(text)
            .bigrams
            .iter()
            .filter(|term| terms.contains(*term))
            .count()
    };
    let mut ranked = Vec::new();
    for work in candidates {
        let age = now.saturating_sub(work.updated_at);
        let recent = match work.status.as_str() {
            "active" | "waiting" => age <= 24 * HOUR_MS,
            "completed" => age <= 2 * HOUR_MS,
            "idle" | "archived" => false,
            _ => continue,
        };
        let title = work.title.trim().to_lowercase();
        let score = 2 * hits(&title) + hits(&work.goal);
        if !recent && score == 0 {
            continue;
        }
        // Completed work can be auto-archived. Require a direct phrase match
        // to retrieve archives and avoid incidental shared bigrams.
        let named = score > 0 && title.chars().count() >= 2 && message.contains(&title);
        if work.status == "archived" && !named {
            let goal = work.goal.trim().to_lowercase();
            let direct = title.contains(&message)
                || goal.contains(&message)
                || (goal.chars().count() >= 2 && message.contains(&goal));
            if !direct {
                continue;
            }
        }
        ranked.push(((named, score, recent, work.updated_at), work));
    }
    ranked.sort_by(|a, b| b.0.cmp(&a.0));
    ranked
        .into_iter()
        .take(MAX_CANDIDATES)
        .map(|(_, work)| work)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: i64 = 100 * HOUR_MS;

    fn candidate(title: &str, status: &str, age: i64) -> WorkCandidate {
        WorkCandidate {
            id: title.into(),
            title: title.into(),
            goal: String::new(),
            status: status.into(),
            updated_at: NOW - age * HOUR_MS,
        }
    }

    #[test]
    fn implicit_follow_up_has_shorter_window_for_completed_work() {
        let pool = vec![
            candidate("之前的方案", "active", 25),
            candidate("接口", "waiting", 24),
            candidate("文档", "completed", 2),
            candidate("发布", "completed", 3),
            candidate("登录", "archived", 0),
        ];
        let result = shortlist("继续之前那个", pool, NOW);
        assert_eq!(
            result.iter().map(|c| c.id.as_str()).collect::<Vec<_>>(),
            ["文档", "接口"]
        );
    }

    #[test]
    fn matching_historical_titles_and_goals_outrank_recent_noise() {
        let mut pool: Vec<_> = (0..12)
            .map(|n| candidate(&format!("消息 {n}"), "active", n))
            .collect();
        let mut older = candidate("移动端", "idle", 30);
        older.goal = "修复 Android 崩溃".into();
        pool.push(older);
        pool.push(candidate("登录超时", "completed", 60));
        pool.push(candidate("登录失败", "archived", 0));
        let result = shortlist("再处理一下登录超时和 android 兼容性", pool, NOW);
        assert_eq!(result.len(), 8);
        assert_eq!(result[0].id, "登录超时");
        assert_eq!(result[0].status, "completed");
        assert_eq!(result[1].id, "移动端");
        assert_eq!(result[2].id, "消息 0");
    }

    #[test]
    fn historical_work_needs_a_topic_and_archives_need_a_direct_match() {
        let pool = vec![
            candidate("支付迁移", "archived", 90),
            candidate("支付渠道", "archived", 70),
            candidate("退款慢", "idle", 60),
        ];
        assert!(shortlist("继续", pool.clone(), NOW).is_empty());
        let result = shortlist("上次的支付迁移怎么样了", pool, NOW);
        assert_eq!(result.len(), 1);
        assert_eq!(result[0].id, "支付迁移");
    }
}
