use super::*;
use core_domain::domains::conversations::invalid;
pub(super) const ENTRIES: &[Entry] = &[
    local("ask.choice", Private, Direct, show),
    local("ask.connect", Private, Direct, show),
];
fn field(v: &Value, n: usize) -> Result<&str> {
    v.as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty() && s.encode_utf16().count() <= n)
        .ok_or_else(|| invalid("提问字段缺失或过长"))
}
fn show<'a>(_: &'a Workspace, _: &'a mut PgWrite, c: ToolContext<'a>) -> Pending<'a, Value> {
    Box::pin(async move {
        let v = json!(c.operation.args);
        if c.operation.action == "ask.choice" {
            field(&v["title"], 120)?;
            let options = v["fields"]
                .as_array()
                .filter(|rows| (2..=4).contains(&rows.len()))
                .ok_or_else(|| invalid("需要 2–4 个选项"))?;
            let mut labels = std::collections::HashSet::new();
            for item in options {
                if !labels.insert(field(&item["label"], 40)?) {
                    return Err(invalid("选项的 label 不能重复"));
                }
                if let Some(detail) = item.get("detail") {
                    field(detail, 160)?;
                }
            }
            if let Some(note) = v.get("note") {
                field(note, 300)?;
            }
        } else {
            field(&v["tool"], 40)?;
            field(&v["note"], 300)?;
            if let Some(sources) = v.get("sources") {
                for src in sources
                    .as_array()
                    .filter(|a| a.len() <= 4)
                    .ok_or_else(|| invalid("sources 最多 4 条依据"))?
                {
                    field(src, 200)?;
                }
            }
        }
        Ok(
            json!({"shown":true,"next":"卡片已显示给用户。用一两句话说明在等什么，然后结束本轮；用户的回答会作为下一条消息到达，不要重复追问。"}),
        )
    })
}
