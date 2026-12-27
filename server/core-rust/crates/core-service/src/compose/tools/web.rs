use super::*;
use crate::compose::external::Network;
use core_domain::domains::{
    external_bots::net::{self, Transport},
    vault::Masks,
};
pub(super) const ENTRIES: &[Entry] = &[Entry {
    name: "web.fetch",
    scope: Task,
    gate: Direct,
    handler: Handler::Prepared(prepare),
}];
fn prepare<'a>(w: &'a Workspace, tx: &'a mut PgWrite, op: &'a Operation) -> Pending<'a, Outbound> {
    Box::pin(async move {
        let id = op.call_id.clone();
        let material = w.fetch_material(tx, op).await?;
        let send: Outbound = Box::new(move |call| {
            Box::pin(async move {
                let sent = net::Transmission::default();
                let result = tokio::select! {
                    biased;
                    _=call.cancel.cancelled()=>return Ok(if sent.sent(){Dispatch::Unknown}else{Dispatch::NotExecuted}),
                    result=fetch(material,&call,&sent)=>result
                };
                let (outcome, result) = match result {
                    Ok(v) => (ToolOutcome::Succeeded, v),
                    Err(CoreError::UnknownEffect) => return Ok(Dispatch::Unknown),
                    Err(CoreError::Timeout | CoreError::Busy) if !sent.sent() => {
                        return Ok(Dispatch::NotExecuted);
                    }
                    Err(_) => (
                        ToolOutcome::Failed,
                        json!({"error":"网页请求失败或重定向被拒绝"}),
                    ),
                };
                Ok(Dispatch::Delivered(ToolResult {
                    call_id: id,
                    outcome,
                    result,
                    media: vec![],
                }))
            })
        });
        Ok(send)
    })
}
async fn fetch(
    (mut args, masks, secret): (Value, Masks, bool),
    call: &Call,
    sent: &net::Transmission,
) -> Result<Value> {
    let t = Network::new()?;
    let mut url = net::address(args["url"].as_str().ok_or(CoreError::Invalid)?, false)?;
    let max = args["maxChars"].as_u64().unwrap_or(30000) as usize;
    let mut hops = 0;
    loop {
        call.check()?;
        let addresses = net::destinations(&t, &url).await?;
        call.check()?;
        let method = args["method"].as_str().ok_or(CoreError::Invalid)?;
        let head = method == "HEAD";
        let body = if matches!(method, "GET" | "HEAD") {
            None
        } else {
            args["body"].as_str()
        };
        let request = net::Fetch {
            transmission: sent,
            url: &url,
            method,
            addresses,
            headers: &args["headers"],
            body,
        };
        let response = match t.fetch(request).await {
            Ok(r) => r,
            Err(_) if sent.sent() => return Err(CoreError::UnknownEffect),
            Err(e) => return Err(e),
        };
        if matches!(response.status, 301 | 302 | 303 | 307 | 308)
            && let Some(loc) = response.location.as_deref().filter(|s| !s.is_empty())
        {
            url = net::redirect(&url, loc, secret, hops, &mut args, response.status)?;
            hops += 1;
            continue;
        }
        return Ok(net::response(url.as_str(), head, response, &masks, max));
    }
}
