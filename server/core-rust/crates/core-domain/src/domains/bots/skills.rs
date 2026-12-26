use super::*;
use serde::Deserialize;
use std::sync::LazyLock;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Catalog {
    pub actions: Vec<Value>,
    pub basic_actions: Vec<Value>,
    pub universal_actions: Vec<Value>,
    pub skills: Vec<Value>,
}
pub static CATALOG: LazyLock<Catalog> = LazyLock::new(|| {
    serde_json::from_str(include_str!("../../../../../fixtures/D06/catalog.json"))
        .expect("generated D06 catalog")
});
pub fn builtins() -> Value {
    json!({"skills":CATALOG.skills.iter().map(|s|json!({"name":s["id"],"description":s["title"]})).collect::<Vec<_>>()})
}
pub fn content(id: &str) -> Result<&'static str> {
    match id {
        "devices" => Ok(include_str!(
            "../../../../../../personal-os/skills/devices/SKILL.md"
        )),
        "computer" => Ok(include_str!(
            "../../../../../../personal-os/skills/computer/SKILL.md"
        )),
        "memory" => Ok(include_str!(
            "../../../../../../personal-os/skills/memory/SKILL.md"
        )),
        "collaboration" => Ok(include_str!(
            "../../../../../../personal-os/skills/collaboration/SKILL.md"
        )),
        "routines" => Ok(include_str!(
            "../../../../../../personal-os/skills/routines/SKILL.md"
        )),
        "agent-reach" => Ok(include_str!(
            "../../../../../../personal-os/skills/agent-reach/SKILL.md"
        )),
        _ => Err(fail("技能不存在")),
    }
}
pub fn pagination(args: &Value) -> Result<(i64, i64)> {
    let number = |k: &str, d: i64, min: i64, max: i64| {
        let Some(v) = args.get(k) else { return Ok(d) };
        v.as_f64()
            .filter(|n| n.fract() == 0. && *n >= min as f64 && *n <= max as f64)
            .map(|n| n as i64)
            .ok_or_else(|| fail("技能目录分页无效"))
    };
    Ok((
        number("offset", 0, 0, 9007199254740991)?,
        number("limit", 50, 1, 100)?,
    ))
}
pub fn body(v: &Value) -> Result<&str> {
    v.as_str()
        .filter(|s| !s.trim().is_empty() && s.encode_utf16().count() <= 20000)
        .ok_or_else(|| fail("技能正文须为 1 到 20000 字的文本"))
}
