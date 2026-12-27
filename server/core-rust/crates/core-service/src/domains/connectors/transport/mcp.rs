use super::*;
use provider::McpCredentials;
use std::sync::atomic::{AtomicBool, Ordering};
const MAX_BODY: usize = 1_048_576;
const VERSION: &str = "2025-06-18";

fn media_type(response: &Remote) -> &str {
    response
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.split(';').next())
        .unwrap_or_default()
        .trim()
}

fn answer(mut value: Value, id: u64) -> Result<Option<Value>> {
    let replies = match &mut value {
        Value::Array(values) => values.as_mut_slice(),
        other => std::slice::from_mut(other),
    };
    let Some(reply) = replies.iter_mut().find(|v| v["id"] == id) else {
        return Ok(None);
    };
    if reply["jsonrpc"] != "2.0" || !reply["error"].is_null() || !reply["result"].is_object() {
        return Err(CoreError::Invalid);
    }
    Ok(Some(reply["result"].take()))
}

// Preserve partial lines across TCP chunks, including split UTF-8 and CRLF.
// One cumulative limit also bounds peer notifications and keepalives.
struct Events {
    response: Remote,
    buffer: Vec<u8>,
    offset: usize,
}
impl Events {
    fn open(response: Remote) -> Result<Self> {
        if !media_type(&response).eq_ignore_ascii_case("text/event-stream") {
            return Err(CoreError::Invalid);
        }
        Ok(Self {
            response,
            buffer: vec![],
            offset: 0,
        })
    }

    async fn event(&mut self) -> Result<(String, String)> {
        let mut kind = String::from("message");
        let mut data = String::new();
        let mut scan = self.offset;
        loop {
            if let Some(len) = self.buffer[scan..].iter().position(|&b| b == b'\n') {
                let end = scan + len;
                let line = std::str::from_utf8(&self.buffer[self.offset..end])
                    .map_err(|_| CoreError::Invalid)?;
                let line = line.strip_suffix('\r').unwrap_or(line);
                let line = if self.offset == 0 {
                    line.trim_start_matches('\u{feff}')
                } else {
                    line
                };
                self.offset = end + 1;
                scan = self.offset;
                if line.is_empty() {
                    if !data.is_empty() {
                        data.pop();
                        return Ok((kind, data));
                    }
                    kind = "message".into();
                } else if let Some((key, value)) = line.split_once(':') {
                    let value = value.strip_prefix(' ').unwrap_or(value);
                    match key {
                        "event" => kind = value.to_owned(),
                        "data" => {
                            data.push_str(value);
                            data.push('\n');
                        }
                        _ => {}
                    }
                }
            } else {
                scan = self.buffer.len();
                let bytes = self
                    .response
                    .chunk()
                    .await
                    .map_err(network)?
                    .ok_or(CoreError::Invalid)?;
                if bytes.len() > MAX_BODY - self.buffer.len() {
                    return Err(CoreError::TooLarge);
                }
                self.buffer.extend_from_slice(&bytes);
            }
        }
    }
    async fn reply(&mut self, id: u64) -> Result<Value> {
        loop {
            let (kind, data) = self.event().await?;
            // Never switch an established session to a later endpoint.
            if kind == "endpoint" {
                return Err(CoreError::Forbidden);
            }
            if kind == "message"
                && let Some(v) = answer(
                    serde_json::from_str(&data).map_err(|_| CoreError::Invalid)?,
                    id,
                )?
            {
                return Ok(v);
            }
        }
    }
}

struct Session<'a> {
    client: Client,
    endpoint: Url,
    credentials: McpCredentials<'a>,
    events: Option<Events>,
    session: Option<HeaderValue>,
    protocol: Option<HeaderValue>,
}
impl Session<'_> {
    async fn send(
        &mut self,
        method: Method,
        frame: Option<Value>,
        dispatched: Option<&AtomicBool>,
    ) -> Result<Remote> {
        let token = self.credentials.token_for(&self.endpoint)?;
        let accept = if method == Method::GET {
            "text/event-stream"
        } else {
            "application/json, text/event-stream"
        };
        let mut req = self
            .client
            .request(method, self.endpoint.clone())
            .header(header::ACCEPT, accept);
        if !token.is_empty() {
            req = req.bearer_auth(token);
        }
        if let Some(session) = &self.session {
            req = req.header("mcp-session-id", session);
        }
        if let Some(protocol) = &self.protocol {
            req = req.header("mcp-protocol-version", protocol);
        }
        if let Some(frame) = frame {
            req = req
                .header(header::CONTENT_TYPE, "application/json")
                .body(serde_json::to_vec(&frame).map_err(|_| CoreError::Invalid)?);
        }
        self.credentials.before_send().await?;
        if let Some(flag) = dispatched {
            flag.store(true, Ordering::SeqCst);
        }
        let response = req.send().await.map_err(network)?;
        if !response.status().is_success() {
            return Err(if response.status().is_redirection() {
                CoreError::Forbidden
            } else {
                CoreError::Invalid
            });
        }
        if self.events.is_none()
            && let Some(value) = response.headers().get("mcp-session-id")
        {
            if value.len() > 1024 {
                return Err(CoreError::TooLarge);
            }
            let mut value = value.clone();
            value.set_sensitive(true);
            self.session = Some(value);
        }
        Ok(response)
    }
    async fn request(
        &mut self,
        id: u64,
        method: &str,
        params: Value,
        dispatched: Option<&AtomicBool>,
    ) -> Result<Value> {
        let frame = json!({"jsonrpc":"2.0","method":method,"params":params,"id":id});
        let response = self.send(Method::POST, Some(frame), dispatched).await?;
        if let Some(stream) = &mut self.events {
            drop(response);
            return stream.reply(id).await;
        }
        if media_type(&response).eq_ignore_ascii_case("application/json") {
            let bytes = body(response, MAX_BODY).await?;
            let data = serde_json::from_slice(&bytes).map_err(|_| CoreError::Invalid)?;
            answer(data, id)?.ok_or(CoreError::Invalid)
        } else {
            Events::open(response)?.reply(id).await
        }
    }
    async fn open(&mut self, transport: &str) -> Result<()> {
        match transport {
            "sse" => {
                let mut events = Events::open(self.send(Method::GET, None, None).await?)?;
                let target = loop {
                    let (kind, data) = events.event().await?;
                    if kind == "endpoint" {
                        break self.credentials.endpoint(&self.endpoint, &data)?;
                    }
                };
                self.endpoint = target;
                self.events = Some(events);
                self.session = None;
                Ok(())
            }
            "http" => Ok(()),
            _ => Err(CoreError::Invalid),
        }
    }
    async fn initialize(&mut self) -> Result<()> {
        let init = self
            .request(
                1,
                "initialize",
                json!({"protocolVersion":VERSION,"capabilities":{},"clientInfo":{"name":"NexBot","version":"1"}}),
                None,
            )
            .await?;
        let version = init["protocolVersion"].as_str().ok_or(CoreError::Invalid)?;
        if version.len() > 64 {
            return Err(CoreError::Invalid);
        }
        self.protocol = Some(HeaderValue::from_str(version).map_err(|_| CoreError::Invalid)?);
        self.send(
            Method::POST,
            Some(json!({"jsonrpc":"2.0","method":"notifications/initialized"})),
            None,
        )
        .await?;
        Ok(())
    }
    async fn close(&mut self, transport: &str) {
        if transport == "http" && self.session.is_some() {
            // Best effort, with the same origin, pins, and live-operation guard.
            let _ = timeout(
                Duration::from_secs(1),
                self.send(Method::DELETE, None, None),
            )
            .await;
        }
    }
    async fn tools(&mut self) -> Result<Value> {
        self.initialize().await?;
        let mut tools = Vec::new();
        let mut params = json!({});
        for id in 2..=11 {
            let mut page = self.request(id, "tools/list", params.clone(), None).await?;
            let items = page["tools"].as_array_mut().ok_or(CoreError::Invalid)?;
            if items.len() > 200 - tools.len() {
                return Err(CoreError::TooLarge);
            }
            tools.append(items);
            if serde_json::to_vec(&tools)
                .map_err(|_| CoreError::Invalid)?
                .len()
                > MAX_BODY
            {
                return Err(CoreError::TooLarge);
            }
            match &page["nextCursor"] {
                Value::Null => return Ok(Value::Array(tools)),
                Value::String(cursor) if cursor.is_empty() => return Ok(Value::Array(tools)),
                Value::String(cursor) if params["cursor"] != *cursor && cursor.len() <= 4096 => {
                    params = json!({"cursor":cursor})
                }
                _ => return Err(CoreError::Invalid),
            }
        }
        Err(CoreError::TooLarge)
    }
}
pub(super) async fn probe(
    client: Client,
    base: Url,
    transport: &str,
    credentials: McpCredentials<'_>,
) -> Result<Value> {
    let mut s = Session {
        client,
        endpoint: base,
        credentials,
        events: None,
        session: None,
        protocol: None,
    };
    s.open(transport).await?;
    let result = s.tools().await;
    s.close(transport).await;
    result
}

/// Initializes an MCP session and runs one `tools/call`. Sets `dispatched` right
/// before `tools/call` leaves the process; any failure afterwards is treated as
/// `UnknownEffect` by callers and never automatically retried.
pub(super) async fn call(
    client: Client,
    base: Url,
    transport: &str,
    credentials: McpCredentials<'_>,
    tool: &str,
    arguments: Value,
    dispatched: &AtomicBool,
) -> Result<Value> {
    let mut s = Session {
        client,
        endpoint: base,
        credentials,
        events: None,
        session: None,
        protocol: None,
    };
    s.open(transport).await?;
    s.initialize().await?;
    let result = s
        .request(
            2,
            "tools/call",
            json!({"name": tool, "arguments": arguments}),
            Some(dispatched),
        )
        .await;
    s.close(transport).await;
    result
}
