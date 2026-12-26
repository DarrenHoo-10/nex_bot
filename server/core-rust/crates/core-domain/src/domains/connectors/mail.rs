use super::*;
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
fn message(m: &Value, limit: usize) -> Value {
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
                files.push(json!({"name":clipped(&part["filename"],200),"mimeType":prefix(mime,100),"size":body["size"].as_u64().unwrap_or_default()}))
            } else {
                truncated = true
            }
        } else if let Some(data) = body["data"].as_str()
            && matches!(mime, "text/plain" | "text/html")
        {
            truncated |= data.len() > 200000;
            let b = prefix(data, 200000);
            if let Ok(bytes) = URL_SAFE_NO_PAD.decode(b.trim_end_matches('=')) {
                let decoded = String::from_utf8_lossy(&bytes).into_owned();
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
    let content = if as_html { html } else { plain }.join("\n");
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
    let get = async |path: String| {
        provider::checked(
            t.request(provider::api(&format!("{GMAIL}{path}"), token))
                .await?,
        )
    };
    let result = match tool {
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
                messages.push(message(&get(format!("messages/{id}?format=metadata&metadataHeaders=Subject&metadataHeaders=From&metadataHeaders=To&metadataHeaders=Date")).await?,0));
            }
            json!({"messages":messages,"nextPageToken":page["nextPageToken"].as_str().filter(|s|!s.is_empty()).map(|s|prefix(s,2048)),"resultSizeEstimate":page["resultSizeEstimate"].as_u64().unwrap_or(messages.len() as u64)})
        }
        "gmail.read" => message(
            &get(format!(
                "messages/{}?format=full",
                mail_id(&args["messageId"])?
            ))
            .await?,
            24000,
        ),
        _ => {
            let thread = get(format!(
                "threads/{}?format=full",
                mail_id(&args["threadId"])?
            ))
            .await?;
            let all = thread["messages"]
                .as_array()
                .ok_or_else(|| invalid("Gmail 返回的会话无效"))?;
            let mut list: Vec<_> = all
                .iter()
                .filter(|x| x.is_object())
                .take(20)
                .map(|m| message(m, 2500))
                .collect();
            while !list.is_empty() && json!(list).to_string().encode_utf16().count() > 60000 {
                list.pop();
            }
            let mut v = json!({"id":clipped(&thread["id"],200),"messages":list,"truncated":list.len()<all.len()});
            if let Some(next) = all.get(list.len()) {
                v["nextMessageId"] = json!(clipped(&next["id"], 200))
            }
            v
        }
    };
    let mut wire = result.to_string();
    for field in [
        Some(token),
        creds["refreshToken"].as_str(),
        c.google.as_ref().map(|x| x.secret.as_str()),
    ]
    .into_iter()
    .flatten()
    .filter(|s| !s.is_empty())
    {
        let literal = json!(field).to_string();
        wire = wire.replace(&literal[1..literal.len() - 1], "[redacted]");
    }
    serde_json::from_str(&wire).map_err(|_| CoreError::Internal)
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
        let m = message(&mail, 3);
        assert_eq!(m["body"], "hel");
        assert_eq!(m["truncated"], true);
        assert_eq!(m["attachments"][0]["name"], "a");
    }
}
