use super::*;
use crate::domains::vault::Masks;
fn mail_id(s: &Value) -> Result<&str> {
    s.as_str()
        .filter(|s| {
            (1..=200).contains(&s.len())
                && s.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
        })
        .ok_or_else(|| invalid("邮件标识无效"))
}
pub fn validate(tool: &str, v: &Value) -> Result<()> {
    let allowed: &[&str] = match tool {
        "gmail.search" => &["query", "maxResults", "pageToken"],
        "gmail.read" => &["messageId"],
        "gmail.thread" => &["threadId"],
        _ => return Err(invalid("Gmail 工具或参数无效")),
    };
    if !v
        .as_object()
        .is_some_and(|o| o.keys().all(|k| allowed.contains(&k.as_str())))
    {
        return Err(invalid("Gmail 工具或参数无效"));
    }
    if tool == "gmail.search" {
        for (k, n, e) in [
            ("query", 1000, "邮件搜索条件无效"),
            ("pageToken", 2048, "邮件分页游标无效"),
        ] {
            if v.get(k)
                .is_some_and(|val| val.as_str().is_none_or(|s| s.encode_utf16().count() > n))
            {
                return Err(invalid(e));
            }
        }
        if v.get("maxResults")
            .is_some_and(|v| !v.as_u64().is_some_and(|n| (1..=20).contains(&n)))
        {
            return Err(invalid("每次可查询 1 至 20 封邮件"));
        }
    } else {
        mail_id(&v[allowed[0]])?;
    }
    Ok(())
}
fn message(m: &Value, limit: usize, masks: &Masks) -> Value {
    let clipped = |v: &Value, n| prefix(&masks.redact(v.as_str().unwrap_or_default()), n);
    let payload = &m["payload"];
    let header = |name: &str| {
        payload["headers"]
            .as_array()
            .into_iter()
            .flatten()
            .find(|h| {
                h["name"]
                    .as_str()
                    .is_some_and(|s| s.eq_ignore_ascii_case(name))
            })
            .map(|h| clipped(&h["value"], if name == "date" { 100 } else { 500 }))
            .unwrap_or_default()
    };
    let labels: Vec<_> = m["labelIds"]
        .as_array()
        .into_iter()
        .flatten()
        .take(10)
        .map(|s| clipped(s, 80))
        .collect();
    let mut view = json!({"id":clipped(&m["id"],200),"threadId":clipped(&m["threadId"],200),"subject":header("subject"),"from":header("from"),"to":header("to"),"date":header("date"),"snippet":clipped(&m["snippet"],300),"labels":labels});
    if limit == 0 {
        return view;
    }
    let mut stack = vec![(payload, 0)];
    let mut count = 0;
    let mut plain = vec![];
    let mut html = vec![];
    let mut files = vec![];
    let mut truncated = false;
    while let Some((part, depth)) = stack.pop() {
        count += 1;
        if count > 200 {
            truncated = true;
            break;
        }
        if depth > 20 {
            truncated = true;
            continue;
        }
        let body = &part["body"];
        let mime = part["mimeType"].as_str().unwrap_or("");
        if part["filename"].as_str().is_some_and(|s| !s.is_empty()) {
            if files.len() < 20 {
                files.push(json!({"name":clipped(&part["filename"],200),"mimeType":prefix(&masks.redact(mime),100),"size":body["size"].as_u64().unwrap_or_default()}))
            } else {
                truncated = true
            }
        } else if let Some(data) = body["data"].as_str()
            && matches!(mime, "text/plain" | "text/html")
        {
            let cut = data.len() > 200000;
            truncated |= cut;
            // Base64url is ASCII. A cut at a complete quartet can still
            // split a decoded secret, or a multibyte character within it.
            let Some(b) = data.get(..data.len().min(200000)) else {
                continue;
            };
            if let Ok(bytes) = URL_SAFE_NO_PAD.decode(b.trim_end_matches('=')) {
                let mut decoded = String::from_utf8_lossy(&bytes);
                let decoded = if cut {
                    if decoded.ends_with(char::REPLACEMENT_CHARACTER) {
                        decoded.to_mut().pop();
                    }
                    // Drop the unflushed suffix: it can be a partial match.
                    masks.stream().push(&decoded)
                } else {
                    masks.redact(&decoded)
                };
                if mime == "text/plain" {
                    plain.push(decoded)
                } else {
                    html.push(decoded)
                }
            }
        }
        if let Some(parts) = part["parts"].as_array() {
            stack.extend(
                parts
                    .iter()
                    .take(201)
                    .rev()
                    .filter(|p| p.is_object())
                    .map(|p| (p, depth + 1)),
            )
        }
    }
    let as_html = plain.is_empty() && !html.is_empty();
    let content = masks.redact(&if as_html { html } else { plain }.join("\n"));
    view["body"] = json!(prefix(&content, limit));
    view["bodyFormat"] = json!(if as_html { "html" } else { "text" });
    view["truncated"] = json!(truncated || content.encode_utf16().count() > limit);
    view["attachments"] = json!(files);
    view
}
pub(super) async fn read(
    t: &dyn provider::Transport,
    task: &provider::Task,
    c: &Config,
) -> Result<Value> {
    let tool = task.args["tool"].as_str().ok_or(CoreError::Invalid)?;
    let args = &task.args["parameters"];
    validate(tool, args)?;
    let creds = &task.args["credential"];
    let token = creds["accessToken"]
        .as_str()
        .filter(|s| !s.is_empty())
        .ok_or(CoreError::Unauthorized)?;
    let masks = Masks::literals(
        [
            Some(token),
            creds["refreshToken"].as_str(),
            c.google.as_ref().map(|x| x.secret.as_str()),
        ]
        .into_iter()
        .flatten(),
        "[redacted]",
    );
    let get = async |path: String| {
        provider::checked(
            t.request(provider::api(&format!("{GMAIL}{path}"), token))
                .await?,
        )
    };
    let mut result = match tool {
        "gmail.search" => {
            let count = args["maxResults"].as_u64().unwrap_or(10) as usize;
            let path = {
                let mut q = url::form_urlencoded::Serializer::new(String::new());
                q.append_pair("maxResults", &count.to_string());
                for (name, field) in [("q", "query"), ("pageToken", "pageToken")] {
                    if let Some(value) = args[field].as_str().filter(|s| !s.is_empty()) {
                        q.append_pair(name, value);
                    }
                }
                format!("messages?{}", q.finish())
            };
            let page = get(path).await?;
            if page.get("messages").is_some_and(|v| !v.is_array()) {
                return Err(invalid("Gmail 返回的邮件列表无效"));
            }
            let mut messages = vec![];
            for m in page["messages"]
                .as_array()
                .into_iter()
                .flatten()
                .take(count)
            {
                let id = mail_id(&m["id"])?;
                messages.push(message(&get(format!("messages/{id}?format=metadata&metadataHeaders=Subject&metadataHeaders=From&metadataHeaders=To&metadataHeaders=Date")).await?,0,&masks));
            }
            json!({"messages":messages,"nextPageToken":page["nextPageToken"].as_str().filter(|s|!s.is_empty()).map(|s|prefix(&masks.redact(s),2048)),"resultSizeEstimate":page["resultSizeEstimate"].as_u64().unwrap_or(messages.len() as u64)})
        }
        "gmail.read" => message(
            &get(format!(
                "messages/{}?format=full",
                mail_id(&args["messageId"])?
            ))
            .await?,
            24000,
            &masks,
        ),
        _ => {
            let thread = get(format!(
                "threads/{}?format=full",
                mail_id(&args["threadId"])?
            ))
            .await?;
            thread_view(&thread, &masks)?
        }
    };
    Masks::redact_strings(&mut result, |s| masks.redact(s));
    Ok(result)
}
fn thread_view(thread: &Value, masks: &Masks) -> Result<Value> {
    let all = thread["messages"]
        .as_array()
        .ok_or_else(|| invalid("Gmail 返回的会话无效"))?;
    let mut list: Vec<_> = all
        .iter()
        .filter(|x| x.is_object())
        .take(20)
        .map(|m| message(m, 2500, masks))
        .collect();
    while !list.is_empty() && json!(list).to_string().encode_utf16().count() > 60000 {
        list.pop();
    }
    let mut v = json!({"id":prefix(&masks.redact(thread["id"].as_str().unwrap_or_default()),200),"messages":list,"truncated":list.len()<all.len()});
    if let Some(next) = all.get(list.len()) {
        v["nextMessageId"] = json!(prefix(
            &masks.redact(next["id"].as_str().unwrap_or_default()),
            200
        ))
    }
    Ok(v)
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn bounded_read_only() {
        assert!(validate("gmail.send", &json!({})).is_err());
        assert!(validate("gmail.read", &json!({"messageId":"../../users"})).is_err());
        assert!(validate("gmail.search", &json!({"maxResults":21})).is_err());
        let mail = json!({"payload":{"parts":[{"mimeType":"text/html","body":{"data":"YQ=="}},{"mimeType":"text/plain","body":{"data":"aGVsbG8="}},{"filename":"a","mimeType":"text/plain","body":{"data":"YmFk","size":3}}]}});
        let m = message(&mail, 3, &Masks::default());
        assert_eq!(m["body"], "hel");
        assert_eq!(m["truncated"], true);
        assert_eq!(m["attachments"][0]["name"], "a");
    }

    #[test]
    fn mail_redacts_before_field_body_thread_and_encoded_chunk_limits() {
        let token = "SENSITIVE-FIXTURE-BOUNDARY";
        let masks = Masks::literals([token], "[redacted]");
        let crossing = |n: usize| format!("{}{token}", "x".repeat(n - 9));
        let part = |n| json!({"mimeType":"text/plain","body":{"data":URL_SAFE_NO_PAD.encode(crossing(n))}});
        let mut mail = json!({"snippet":crossing(300),"payload":{"headers":[
            {"name":"Subject","value":crossing(500)},{"name":"From","value":crossing(500)},
            {"name":"To","value":crossing(500)}],
            "parts":[part(24000),{"filename":crossing(200)}]}});
        let view = message(&mail, 24000, &masks);
        assert!(view["body"].as_str().expect("body").ends_with("[redacted"));
        assert!(!view.to_string().contains("SENSITIVE"));
        mail["payload"]["parts"][0] = part(2500);
        let thread = thread_view(&json!({"messages":vec![mail;20]}), &masks).expect("thread");
        assert_eq!(thread["truncated"], true);
        assert!(!thread["messages"].as_array().expect("list").is_empty());
        assert!(!thread.to_string().contains("SENSITIVE"));
        let body = message(&json!({"payload":part(150000)}), 160000, &masks);
        assert_eq!(body["truncated"], true);
        assert_eq!(body["body"].as_str().expect("trimmed").len(), 150000 - 9);
    }
}
