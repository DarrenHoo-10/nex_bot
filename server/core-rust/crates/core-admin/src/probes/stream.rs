use super::*;
use business::Session;
use core_wire::domains::sync_push::Snapshot;
use reqwest::{Response, header::CONTENT_TYPE};

const EVENT: &str = "message or change event missing";
struct Changes {
    response: Response,
    buffer: Vec<u8>,
}

impl Changes {
    async fn subscribe(s: &Session<'_>) -> Result<Self> {
        let response = s.get("/api/events").send().await.map_err(|_| EVENT)?;
        require(
            response.status() == 200
                && response
                    .headers()
                    .get(CONTENT_TYPE)
                    .and_then(|v| v.to_str().ok())
                    .and_then(|s| s.split(';').next())
                    == Some("text/event-stream"),
            EVENT,
        )?;
        Ok(Self {
            response,
            buffer: Vec::new(),
        })
    }

    // D03 emits one JSON line per change. Chunks may split or coalesce
    // frames. A heartbeat, delta, reset or revoked session cannot be an ack.
    async fn next(&mut self) -> Result<Snapshot> {
        loop {
            if let Some(end) = self.buffer.windows(2).position(|w| w == b"\n\n") {
                let frame: Vec<_> = self.buffer.drain(..end + 2).collect();
                let text = std::str::from_utf8(&frame).map_err(|_| EVENT)?;
                let field = |key: &str| {
                    text.lines()
                        .find_map(|line| line.strip_prefix(key))
                        .map(str::trim_start)
                };
                match field("event:") {
                    Some("change") => {}
                    Some("revoked") => return Err(EVENT),
                    _ => continue,
                }
                let snap: Snapshot =
                    serde_json::from_str(field("data:").ok_or(EVENT)?).map_err(|_| EVENT)?;
                require(
                    snap.cursor >= 0
                        && field("id:").and_then(|v| v.parse().ok()) == Some(snap.cursor),
                    EVENT,
                )?;
                return Ok(snap);
            }
            let bytes = self
                .response
                .chunk()
                .await
                .map_err(|_| EVENT)?
                .ok_or(EVENT)?;
            require(self.buffer.len() + bytes.len() <= 256 * 1024, EVENT)?;
            self.buffer.extend_from_slice(&bytes);
        }
    }
}

#[derive(Deserialize)]
struct Receipt {
    marker: String,
    message_id: String,
    cursor: i64,
    dispatched: u64,
}

pub(super) async fn message(s: &Session<'_>) -> Result<()> {
    let client = s.client;
    let marker = client.marker();
    let mut stream = Changes::subscribe(s).await?;
    let start = stream.next().await?;
    // Only the isolated writer may publish this marker. No model-capable
    // input, forwarding or retry endpoints are ever used by the probe.
    let receipt: Receipt = client
        .call("message", client.ctx.wid, json!({"marker":marker}))
        .await?;
    require(
        receipt.marker == marker
            && !receipt.message_id.is_empty()
            && receipt.dispatched == 0
            && receipt.cursor > start.cursor,
        EVENT,
    )?;
    loop {
        let next = stream.next().await?;
        require(
            next.boot_id == start.boot_id
                && next.workspace_core_id == start.workspace_core_id
                && next.core_id == start.core_id
                && next.reset != Some(true)
                && next.cursor <= receipt.cursor,
            EVENT,
        )?;
        if next.cursor == receipt.cursor {
            break;
        }
    }
    let response = s
        .get(&format!("/api/agents/messages?bot={marker}"))
        .send()
        .await
        .map_err(|_| EVENT)?;
    let view: Value = local::body(response, EVENT).await?;
    let [m] = view["messages"].as_array().ok_or(EVENT)?.as_slice() else {
        return Err(EVENT);
    };
    require(
        m["id"] == receipt.message_id
            && m["content"] == marker
            && m["taskId"].is_null()
            && m["task_id"].is_null(),
        EVENT,
    )
}
