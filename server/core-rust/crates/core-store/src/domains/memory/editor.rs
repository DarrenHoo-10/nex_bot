use super::*;

fn one_line(v: &Value, max: usize, label: &str) -> Result<String> {
    let line = v
        .as_str()
        .ok_or_else(|| error(format!("{label}须为文本")))?
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    if line.is_empty() {
        return Err(error(format!("{label}不能为空")));
    }
    if line.encode_utf16().count() > max {
        return Err(error(format!("{label}超过 {max} 字，请精简")));
    }
    validate_content("", &line)?;
    Ok(line)
}
pub(super) fn parse_core(v: &Value) -> Result<Value> {
    let (Some(about), Some(topics)) = (v["about"].as_array(), v["topics"].as_array()) else {
        return Err(error("核心记忆须包含 about 与 topics 两个列表"));
    };
    if about.len() > 100 || topics.len() > 100 {
        return Err(error("每个列表最多 100 行"));
    }
    let mut index = Vec::new();
    let mut refs = std::collections::HashSet::new();
    for t in topics {
        let title = one_line(&t["title"], 80, "主题标题")?.replace(" — ", " - ");
        let line = one_line(&t["line"], 200, "主题说明")?;
        let mut key = String::new();
        if !t["ref"].is_null() && t["ref"] != "" {
            key = one_line(&t["ref"], 120, "主题引用")?;
            if !key.split_once(':').is_some_and(|(p, s)| {
                matches!(p, "episode" | "memory")
                    && (1..=100).contains(&s.len())
                    && s.bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
            }) {
                return Err(error("主题引用须形如 memory:<id> 或 episode:<id>"));
            }
            if !refs.insert(key.clone()) {
                return Err(error("主题索引中有重复的引用"));
            }
        }
        index.push(json!({"title":title,"line":line,"ref":key}));
    }
    let about = about
        .iter()
        .map(|v| one_line(v, 300, "关于用户"))
        .collect::<Result<Vec<_>>>()?;
    Ok(json!({"about":about,"topics":index}))
}

// Owner-only editor rendering. The conversation index never calls this.
pub(super) fn render_core(
    mut lines: Vec<String>,
    topics: Vec<String>,
    residents: Vec<Value>,
) -> String {
    let start = lines.len() + 1;
    if !residents.is_empty() {
        lines.push("常驻主题：".into());
    }
    let mut order = Vec::new();
    for (i, v) in residents.iter().enumerate() {
        let title = string(v, "title");
        let text = string(v, "text")
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ");
        let mut summary = string(v, "summary")
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ");
        if summary.is_empty() {
            summary = clip(&text, 60);
        }
        let short = format!("- {title} — {summary} (memory:{})", string(v, "id"));
        if v["shortened"] == true {
            lines.push(short);
        } else {
            lines.push(format!("- 「{title}」{text}"));
            order.push((v["at"].as_i64().unwrap_or(0), start + i, short));
        }
    }
    lines.push(
        if topics.is_empty() {
            "主题索引：暂无"
        } else {
            "主题索引："
        }
        .into(),
    );
    lines.extend(topics);
    order.sort_by_key(|v| std::cmp::Reverse(v.0));
    for (_, i, short) in order {
        if tokens(&lines.join("\n")) <= 1500 {
            break;
        }
        lines[i] = short;
    }
    lines.join("\n")
}

impl<M: Send> PgTx<M> {
    pub(super) async fn residents(&mut self, owner: &str, bot: &str) -> Result<Vec<Value>> {
        let permitted = read::permitted_memories();
        let sql=format!("WITH visible AS ({permitted}) SELECT jsonb_build_object('id',v.id,'title',v.title,'text',v.content,'summary',t.summary,'at',t.resident_at,'shortened',s.topic_id IS NOT NULL)
            FROM visible v JOIN app.assistant_topics t ON v.id=t.topic_id LEFT JOIN app.resident_shortened s ON s.topic_id=v.id AND s.bot_id=$3
            WHERE t.owner='user' AND t.resident=1 AND t.special IS NULL ORDER BY t.legacy_seq");
        Ok(vals!(self, &sql, owner, false, bot))
    }
}
#[test]
fn editor_normalization_and_shortening() {
    let input = json!({"about":["  x\n y"],"topics":[{"title":"名 — 称","line":"   说明 ","ref":"memory:test_1"}]});
    let mut parsed = parse_core(&input).unwrap();
    assert_eq!(parsed["about"][0], "x y");
    assert_eq!(parsed["topics"][0]["title"], "名 - 称");
    let first = parsed["topics"][0].clone();
    parsed["topics"].as_array_mut().unwrap().push(first);
    assert!(parse_core(&parsed).is_err());
    parsed["topics"][1]["ref"] = json!("message:secret");
    assert!(parse_core(&parsed).is_err());
    let rendered = render_core(
        vec![],
        vec![],
        vec![json!({"id":"r","text":"甲".repeat(5000),"summary":"缩略","title":"名称"})],
    );
    assert!(rendered.contains("名称 — 缩略 (memory:r)"));
}
