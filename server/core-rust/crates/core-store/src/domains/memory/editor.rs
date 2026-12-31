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
        let has_residents: bool = val!(
            self,
            "SELECT EXISTS(SELECT 1 FROM app.assistant_topics WHERE wid=app.current_wid() AND owner='user' AND resident=1 AND special IS NULL)"
        );
        if !has_residents {
            return Ok(Vec::new());
        }
        let permitted = read::permitted_residents();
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

// Only update generated index lines. A user-edited title or summary wins.
// The index is for the owner editor and explicit retrieval, never for chat.
impl PgWrite {
    pub(super) async fn index_fresh_topics(&mut self, owner: &str, bot: &str) -> Result<()> {
        if !val!(
            self,
            "SELECT EXISTS(
               SELECT 1 FROM app.assistant_topics t
               JOIN app.assistant_memories m ON m.wid=t.wid AND m.id=t.topic_id
               LEFT JOIN app.user_topic_indexed u ON u.wid=t.wid AND u.bot_id=$1 AND u.topic_id=t.topic_id
               WHERE t.wid=app.current_wid() AND m.status='active'
                 AND t.parent_id IS NULL AND t.special IS NULL AND t.resident=0
                 AND length(trim(t.summary))>0
                 AND CASE WHEN t.owner='user' THEN u.indexed_at IS NULL ELSE t.indexed_at IS NULL END
             )",
            bot
        ) {
            return Ok(());
        }
        let sql=format!("WITH visible AS ({}) SELECT jsonb_build_object('id',t.topic_id,'title',v.title,'summary',t.summary,'owner',t.owner)
            FROM visible v JOIN app.assistant_topics t ON t.topic_id=v.id
            LEFT JOIN app.user_topic_indexed u ON u.bot_id=$3 AND u.topic_id=t.topic_id
            WHERE t.parent_id IS NULL AND t.special IS NULL AND t.resident=0 AND length(trim(t.summary))>0
              AND CASE WHEN t.owner='user' THEN u.indexed_at IS NULL ELSE t.indexed_at IS NULL END
            ORDER BY v.updated_at DESC,v.id LIMIT 100",
            read::permitted_memories_for(
                "SELECT t.wid,t.topic_id AS id
                 FROM app.assistant_topics t
                 JOIN app.assistant_memories m ON m.wid=t.wid AND m.id=t.topic_id
                 LEFT JOIN app.user_topic_indexed u ON u.wid=t.wid AND u.bot_id=$3 AND u.topic_id=t.topic_id
                 WHERE t.wid=app.current_wid() AND m.status='active'
                   AND t.parent_id IS NULL AND t.special IS NULL AND t.resident=0
                   AND length(trim(t.summary))>0
                   AND CASE WHEN t.owner='user' THEN u.indexed_at IS NULL ELSE t.indexed_at IS NULL END"
            ));
        let rows: Vec<Value> = vals!(self, &sql, owner, false, bot);
        if rows.is_empty() {
            return Ok(());
        }
        let current = self.memory_core(owner, bot).await?;
        let mut content:Value=opt!(self,"SELECT content::jsonb FROM app.assistant_core_memory WHERE scope='bot' AND bot_id=$1 FOR UPDATE",bot).unwrap_or_else(||json!({"about":[],"topics":[]}));
        // Keep hidden/manual lines intact. Only visible lines consume
        // the rendered budget. A revoked reference must not stop indexing.
        let visible_count = current["bot"]["content"]["topics"]
            .as_array()
            .map_or(0, Vec::len);
        let mut used = current["tokens"].as_u64().unwrap_or(1500) as usize;
        let Some(lines) = content["topics"].as_array_mut() else {
            return Ok(());
        };
        let ts = now();
        let mut changed = false;
        let mut added = 0;
        for row in rows {
            if visible_count + added >= 100 {
                break;
            }
            let key = string(&row, "id");
            let reference = format!("memory:{key}");
            if lines.iter().any(|v| v["ref"] == reference) {
                continue;
            }
            let title = clip(
                &string(&row, "title")
                    .split_whitespace()
                    .collect::<Vec<_>>()
                    .join(" ")
                    .replace(" — ", " - "),
                80,
            );
            let summary = clip(
                &string(&row, "summary")
                    .split_whitespace()
                    .collect::<Vec<_>>()
                    .join(" "),
                200,
            );
            let cost = tokens(&format!("\n- {title} — {summary} ({reference})"));
            if used + cost > 1498
                || title.is_empty()
                || summary.is_empty()
                || validate_content(&title, &summary).is_err()
            {
                continue;
            }
            used += cost;
            changed = true;
            added += 1;
            lines.push(json!({"title":title,"line":summary,"ref":reference}));
            if row["owner"] == "user" {
                exec!(self,"INSERT INTO app.user_topic_indexed(wid,topic_id,bot_id,title,summary,indexed_at) VALUES(app.current_wid(),$1,$2,$3,$4,$5)
                    ON CONFLICT(wid,topic_id,bot_id) DO UPDATE SET title=excluded.title,summary=excluded.summary,indexed_at=excluded.indexed_at",key,bot,title,summary,ts);
            } else {
                exec!(
                    self,
                    "UPDATE app.assistant_topics SET indexed_title=$2,indexed_summary=$3,indexed_at=$4 WHERE topic_id=$1",
                    key,
                    title,
                    summary,
                    ts
                );
            }
        }
        if changed {
            exec!(self,"INSERT INTO app.assistant_core_memory VALUES(app.current_wid(),'bot',$1,$2,1,$3)
                ON CONFLICT(wid,scope,bot_id) DO UPDATE SET content=excluded.content,version=assistant_core_memory.version+1,updated_at=excluded.updated_at",bot,content.to_string(),ts);
        }
        Ok(())
    }
}
