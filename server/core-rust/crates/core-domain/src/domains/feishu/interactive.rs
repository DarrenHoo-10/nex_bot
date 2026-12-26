use super::*;
pub fn mention_markup(body: &str, post: bool, refs: &Value, profiles: &Value) -> String {
    let mut seen = HashSet::new();
    let mut out = body.to_owned();
    let mut before = Vec::new();
    for raw in refs
        .as_array()
        .into_iter()
        .flatten()
        .map(|s| value(s).trim())
        .filter(|s| !s.is_empty())
        .take(10)
    {
        let name = raw.strip_prefix('@').unwrap_or(raw);
        if name.is_empty() {
            continue;
        }
        let query = name.to_lowercase();
        let id = if name.starts_with("ou_") {
            name
        } else {
            let Some(users) = profiles.as_object() else {
                continue;
            };
            let Some((id, _)) = users
                .iter()
                .filter(|(_, v)| value(v).to_lowercase().contains(&query))
                .min_by_key(|(_, v)| value(v).to_lowercase() != query)
            else {
                continue;
            };
            id
        };
        if !id.starts_with("ou_")
            || id.len() < 4
            || !id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"_-".contains(&b))
            || !seen.insert(id)
        {
            continue;
        }
        let label = profiles[id].as_str().unwrap_or(id);
        let escaped = label
            .replace('&', "&amp;")
            .replace('<', "&lt;")
            .replace('>', "&gt;");
        let tag = format!("<at user_id=\"{id}\">{escaped}</at>");
        let needle = format!("@{label}");
        if out.contains(&needle) {
            out = out.replacen(&needle, &tag, 1)
        } else {
            before.push(tag)
        }
    }
    if before.is_empty() {
        out
    } else {
        format!("{}{}{out}", before.join(" "), if post { "\n" } else { " " })
    }
}
pub fn match_sticker<'a>(items: &'a [Value], query: &str) -> Option<&'a Value> {
    let q = query.trim().to_lowercase();
    if q.is_empty() {
        return None;
    }
    let tokens: Vec<_> = q
        .split(|c: char| c.is_whitespace() || ",，、/".contains(c))
        .filter(|s| !s.is_empty())
        .collect();
    let chars: HashSet<_> = tokens.concat().chars().collect();
    let mut best = None;
    let mut top = 0;
    for row in items {
        let name = value(&row["name"]).to_lowercase();
        let tags: Vec<_> = row["tags"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|s| value(s).to_lowercase())
            .collect();
        let hint = value(&row["usageHint"]).to_lowercase();
        let related = |s: &str| s.contains(&q) || q.contains(s);
        let score = if name == q {
            1000
        } else if tags.contains(&q) {
            700
        } else {
            let mut points = if related(&name) { 350 } else { 0 };
            points += tags.iter().filter(|t| related(t)).count() * 260;
            if !hint.is_empty() && related(&hint) {
                points += 160
            }
            for &t in &tokens {
                if name == t {
                    points += 200
                } else if name.contains(t) {
                    points += 120
                }
                if tags.iter().any(|s| s == t) {
                    points += 180
                } else if tags.iter().any(|s| s.contains(t)) {
                    points += 90
                }
                if hint.contains(t) {
                    points += 60
                }
            }
            if points == 0 && chars.len() >= 2 {
                let corpus = format!("{name} {} {hint}", tags.join(" "));
                let n = chars.iter().filter(|c| corpus.contains(**c)).count();
                if n >= 2 {
                    points = n * 25
                }
            }
            points
        };
        if score > top {
            top = score;
            best = Some(row)
        }
    }
    best
}
#[test]
fn names_markup_and_sticker_ranking() {
    let members = json!({"ou_a":"A&B","ou_b":"Another"});
    assert_eq!(
        mention_markup(
            "Hi @A&B",
            true,
            &json!(["A&B", "ou_a", "@Anot", "ou_<"]),
            &members
        ),
        "<at user_id=\"ou_b\">Another</at>\nHi <at user_id=\"ou_a\">A&amp;B</at>"
    );
    let stickers = [
        json!({"name":"Happy","tags":["yes"]}),
        json!({"name":"yes","tags":["ok"],"usageHint":"cheer"}),
    ];
    assert_eq!(match_sticker(&stickers, "YES"), Some(&stickers[1]));
    assert_eq!(match_sticker(&stickers, "chee"), Some(&stickers[1]));
    assert!(match_sticker(&stickers, "xxx").is_none());
}
