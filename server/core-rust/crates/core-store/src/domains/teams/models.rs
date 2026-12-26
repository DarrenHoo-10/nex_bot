use super::*;
fn entries(list: &[&V]) -> String {
    let mut lines = list
        .iter()
        .take(30)
        .map(|entry| {
            let id = s(entry, "id");
            let label = s(entry, "label").trim();
            let mut text = format!("- {id}");
            if !label.is_empty() && !label.eq_ignore_ascii_case(id) {
                text.push_str(&format!(" ({label})"))
            }
            let efforts = strings(&entry["efforts"], 50);
            if !efforts.is_empty() {
                text.push_str(&format!(" [{}]", efforts.join("/")))
            }
            text
        })
        .collect::<Vec<_>>();
    if list.len() > 30 {
        lines.push(format!("- … 另有 {} 个模型", list.len() - 30))
    }
    lines.join("\n")
}
fn choose<'a>(list: &[&'a V], requested: &str) -> std::result::Result<&'a str, Vec<&'a V>> {
    let lower = requested.to_lowercase();
    if let Some(m) = list
        .iter()
        .find(|v| v["id"] == requested)
        .or_else(|| list.iter().find(|v| s(v, "id").to_lowercase() == lower))
    {
        return Ok(s(m, "id"));
    }
    let labels: Vec<_> = list
        .iter()
        .filter(|v| s(v, "label").trim().to_lowercase() == lower)
        .collect();
    if let [one] = labels.as_slice() {
        return Ok(s(one, "id"));
    }
    let tokens = lower
        .split(|c: char| !c.is_ascii_alphanumeric() && c != '.')
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>();
    if tokens.is_empty() {
        return Err(Vec::new());
    }
    let matches = list
        .iter()
        .copied()
        .filter(|m| {
            let hay = format!("{} {}", s(m, "id"), s(m, "label")).to_lowercase();
            tokens.iter().all(|t| hay.contains(t))
        })
        .collect::<Vec<_>>();
    match matches.as_slice() {
        [m] => Ok(s(m, "id")),
        _ => Err(matches),
    }
}
pub(super) fn resolve(
    catalog: &V,
    engine: &str,
    requested: &str,
    retry: bool,
) -> std::result::Result<Option<String>, String> {
    if requested.trim().is_empty() {
        return Ok(None);
    }
    let list = catalog["models"]
        .as_array()
        .into_iter()
        .flatten()
        .collect::<Vec<_>>();
    let missing = || format!("{} 未找到可用模型「{requested}」", views::label(engine));
    if retry && !list.iter().any(|m| m["id"] == requested) {
        return Err(if list.is_empty() {
            "无法获取可用模型，请稍后重试".into()
        } else {
            missing()
        });
    }
    let id = if list.is_empty() {
        requested
    } else {
        match choose(&list, requested) {
            Ok(id) => id,
            Err(matched) => {
                let hint = if matched.len() > 1 {
                    format!("匹配到多个模型，请传精确模型 ID：\n{}", entries(&matched))
                } else {
                    format!("当前可用模型（请传精确模型 ID）：\n{}", entries(&list))
                };
                return Err(format!("{}。{hint}", missing()));
            }
        }
    };
    if !valid_model(id) {
        return Err(format!("无效的模型名：{id}"));
    }
    Ok(Some(id.into()))
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn alias_resolution_matches_old_catalog() {
        let cases = legacy_cases();
        let models = cases["models"]
            .as_array()
            .unwrap()
            .iter()
            .collect::<Vec<_>>();
        assert_eq!(entries(&models), cases["modelList"]);
        for item in cases["choices"].as_array().unwrap() {
            let matched = match choose(&models, s(item, "name")) {
                Ok(id) => json!({"ok":true,"model":id}),
                Err(c) => json!({"ok":false,"candidates":c}),
            };
            assert_eq!(matched, item["expected"])
        }
        assert!(resolve(&cases, "pi", "Agent Pro", true).is_err());
        assert_eq!(
            resolve(&cases, "pi", "Agent Pro", false).unwrap(),
            Some("a-pro".into())
        );
    }
}
