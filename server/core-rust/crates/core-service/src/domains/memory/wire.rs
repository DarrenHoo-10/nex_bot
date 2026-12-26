//! Legacy cli.memory.result formatting. These messages are computed from
//! authorized live values. No title, snippet or body goes into a receipt.
use super::*;

pub(super) const RELEASE_NOTE: &str = "是否已发布请用 git 实时核对";

pub(super) fn timestamp(at: i64, clock: bool) -> String {
    if at == 0 && clock {
        return String::new();
    }
    // shared/cli-timeline.ts and memory-kb.ts both use a fixed +08 offset.
    let Ok(dt) = time::OffsetDateTime::from_unix_timestamp(at.div_euclid(1000) + 28800) else {
        return String::new();
    };
    let date = dt.date().to_string();
    if clock {
        format!("{date} {:02}:{:02}", dt.hour(), dt.minute())
    } else {
        date
    }
}
pub(super) fn output(text: String, data: Value) -> Value {
    json!({"ok":true,"text":text,"data":data})
}
fn project(v: &Value) -> &str {
    v["projectKey"].as_str().unwrap_or("workspace")
}
pub(super) fn write_answer(command: &str, data: Value) -> Result<Value> {
    let item = &data["item"];
    let id = string(item, "id");
    let title = string(item, "title");
    let suffix = if data["stale"] == true {
        "（同步嵌入期间该记录已变更或已清理）".to_string()
    } else if title.is_empty() {
        String::new()
    } else if command == "create" {
        format!("  {title}")
    } else {
        format!("（{title}）")
    };
    let text = match command {
        "create" => {
            let verb = if data["deduplicated"] == true {
                "已存在相同记忆（自动去重）"
            } else {
                "已写入记忆"
            };
            format!(
                "{verb}: {id}  v{}  [{}]  {}{suffix}",
                item["version"],
                string(item, "kind"),
                project(item)
            )
        }
        "update" => match data["supersededId"].as_str() {
            Some(prev) => format!("已用新记忆 {id} 取代旧记忆 {prev}{suffix}"),
            None => format!("已更新记忆 {id} 至 v{}{suffix}", item["version"]),
        },
        "delete" | "forget" => {
            let id = string(&data, "id");
            let title = string(&data, "title");
            if command == "forget" {
                let label = if title.is_empty() {
                    String::new()
                } else {
                    format!("{title}，")
                };
                format!(
                    "已彻底遗忘记忆 {id}（{label}共清理 {} 条记录）",
                    data["count"]
                )
            } else if title.is_empty() {
                format!("已删除记忆 {id}")
            } else {
                format!("已删除记忆 {id}（{title}）")
            }
        }
        "embed" if data["embeddingEnabled"] == true => format!(
            "向量化完成：本次嵌入 {} 条，剩余待嵌入 {} 条。",
            data["embedded"], data["pending"]
        ),
        "embed" if data["embedded"].as_i64().unwrap_or_default() > 0 => format!(
            "向量化已中断：本次已嵌入 {} 条，随后 Embedding 服务被关闭。",
            data["embedded"]
        ),
        "embed" => "未启用 Embedding 服务，未执行向量化（可在设置中启用后重试）。".into(),
        _ => return Err(CoreError::Invalid),
    };
    Ok(output(text, data))
}
pub(super) fn status(summary: Value) -> Value {
    let count = &summary["totalActive"];
    let embedding = summary["embeddingEnabled"] == true;
    let model = |key: &str, enabled: bool| {
        if enabled {
            string(&summary, key)
        } else {
            "未启用"
        }
    };
    let mut lines = vec![
        format!(
            "活跃记忆: {count} 条（历史取代 {} 条）",
            summary["totalSuperseded"]
        ),
        if embedding {
            format!(
                "向量覆盖: {}/{count}（待嵌入 {} 条）",
                summary["embeddedCount"], summary["pendingEmbedCount"]
            )
        } else {
            format!("向量覆盖: 未启用 Embedding（活跃 {count} 条）")
        },
        format!(
            "Embedding: {} · Rerank: {}",
            model("embeddingModel", embedding),
            model("rerankModel", summary["rerankEnabled"] == true)
        ),
    ];
    for p in summary["projects"]
        .as_array()
        .into_iter()
        .flatten()
        .take(12)
    {
        lines.push(format!(
            "  - {}: {} 条（已向量化 {}）",
            string(p, "projectKey"),
            p["active"],
            p["embedded"]
        ));
    }
    output(lines.join("\n"), json!({"status":summary}))
}
pub(super) fn list(rows: Vec<Value>, total: i64, key: Option<&str>) -> Value {
    let mut items = Vec::new();
    let mut lines = Vec::new();
    let mut bytes = 0;
    for mut v in rows {
        let body = string(&v, "content");
        let chars = body.encode_utf16().count();
        let snippet = clip(&body.split_whitespace().collect::<Vec<_>>().join(" "), 200);
        let Some(obj) = v.as_object_mut() else {
            continue;
        };
        obj.remove("content");
        v["snippet"] = json!(snippet);
        v["chars"] = json!(chars);
        bytes += v.to_string().len();
        if !items.is_empty() && bytes > 256 * 1024 {
            break;
        }
        lines.push(format!(
            "{}  v{}  [{}]  {}  {} ({})",
            string(&v, "id"),
            v["version"],
            string(&v, "kind"),
            project(&v),
            string(&v, "title"),
            timestamp(v["updatedAt"].as_i64().unwrap_or_default(), true)
        ));
        items.push(v);
    }
    let truncated = total > items.len() as i64;
    if items.is_empty() {
        lines.push("暂无匹配的记忆。".into());
    } else if truncated {
        lines.push(format!(
            "... 共 {total} 条，已截断显示前 {} 条",
            items.len()
        ));
    }
    output(
        lines.join("\n"),
        json!({"items":items,"total":total,"truncated":truncated,"projectKey":key}),
    )
}
pub(super) fn show(detail: Value) -> Value {
    let v = &detail["item"];
    let optional = |key: &str| {
        v[key]
            .as_str()
            .filter(|s| !s.is_empty())
            .map(|s| format!(" ({s})"))
            .unwrap_or_default()
    };
    let joined = |key: &str| {
        v[key]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .take(20)
            .collect::<Vec<_>>()
            .join(", ")
    };
    let mut lines = vec![
        format!(
            "ID: {}  v{}  状态: {}",
            string(v, "id"),
            v["version"],
            string(v, "status")
        ),
        format!(
            "范围: {}{}  类型: {}  来源: {}{}",
            string(v, "scope"),
            optional("projectKey"),
            string(v, "kind"),
            string(v, "sourceKind"),
            optional("sourceRef")
        ),
    ];
    for (name, value) in [
        ("标签", joined("tags")),
        ("已被取代", string(v, "supersededBy").to_owned()),
        ("取代旧记忆", joined("supersedesIds")),
    ] {
        if !value.is_empty() {
            lines.push(format!("{name}: {value}"));
        }
    }
    lines.extend([
        format!("标题: {}", string(v, "title")),
        "---".to_owned(),
        agent::REFERENCE.into(),
        string(v, "content").into(),
        RELEASE_NOTE.into(),
    ]);
    output(lines.join("\n"), detail)
}
pub(super) fn recall(mut result: Value, q: &str, key: Option<&str>, all: bool) -> Value {
    result["projectKey"] = json!(key);
    let hits = result["hits"]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or_default();
    if hits.is_empty() {
        let label = key.map(|k| format!("（项目 {k}）")).unwrap_or_default();
        return output(format!("未召回与「{q}」相关的记忆{label}。"), result);
    }
    let scope = key
        .map(|k| format!("（项目 {k} + 全局）"))
        .unwrap_or_else(|| {
            if all {
                "（全库）".into()
            } else {
                "（工作区全局）".into()
            }
        });
    let mode = if result["vector"] == true {
        "向量"
    } else {
        "BM25"
    };
    let rank = if result["reranked"] == true {
        "+重排"
    } else {
        ""
    };
    let mut lines = vec![format!(
        "召回 {} 条记忆{scope} · {mode}{rank}（内容冲突时，以日期较新的为准）",
        hits.len()
    )];
    for (i, h) in hits.iter().enumerate() {
        let loc = if h["source"] == "kb" {
            format!(
                "[知识库 {}/{}]",
                string(h, "bookSlug"),
                string(h, "pageSlug")
            )
        } else {
            format!("[{} · {}]", string(h, "kind"), project(h))
        };
        let date = h["updatedAt"]
            .as_i64()
            .filter(|v| *v > 0)
            .map(|v| format!("{}, ", timestamp(v, false)))
            .unwrap_or_default();
        let title = string(h, "title").trim();
        let snippet = string(h, "snippet").trim();
        let label = if title.is_empty()
            || snippet
                .trim_start_matches('#')
                .trim_start()
                .starts_with(title)
        {
            String::new()
        } else {
            format!(" {title}")
        };
        lines.push(format!(
            "{}. {loc}{label} ({date}{} v{}, 分数 {})\n   {}",
            i + 1,
            string(h, "id"),
            h["version"],
            h["score"],
            if snippet.is_empty() { title } else { snippet }
        ));
    }
    output(lines.join("\n"), result)
}
