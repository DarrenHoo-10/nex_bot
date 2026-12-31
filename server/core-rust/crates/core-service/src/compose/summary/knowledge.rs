//! D15 transport only. The caller rechecks live inputs and reserves usage
//! in the write transaction after preparing the request and before sending.
use super::*;
use core_domain::domains::memory::validate_outbound;

pub(in crate::compose) struct Prepared {
    http: reqwest::Client,
    request: reqwest::Request,
    anthropic: bool,
    pub tokens: i64,
}
pub(in crate::compose) struct Answer {
    pub usage: Receipt<'static>,
    pub value: Option<Value>,
}
pub(in crate::compose) async fn prepare(
    c: &models::ModelConfig,
    network: &Network,
    instruction: &str,
    content: &str,
) -> Result<Prepared> {
    let anthropic = match c.selection.provider.as_str() {
        "openai" => false,
        "anthropic" => true,
        _ => return Err(CoreError::Invalid),
    };
    let input = estimate_text(instruction) + estimate_text(content) + 128;
    let output = c
        .max_output_tokens
        .min(4096)
        .min(c.context_window - input - 256);
    if output < 256 || c.api_key.is_empty() {
        return Err(CoreError::Invalid);
    }
    let url = completion_url(&c.selection.provider, &c.selection.endpoint, network)?;
    let payload = build_payload(anthropic, &c.selection.model, instruction, content, output);
    let http = provider::client(network, &url, Purpose::List).await?;
    let request = build_request(&http, url, anthropic, &c.api_key, &payload)?;
    Ok(Prepared {
        http,
        request,
        anthropic,
        tokens: input + output,
    })
}
impl Prepared {
    pub(in crate::compose) async fn send(mut self, background_timeout: Option<Duration>) -> Answer {
        // Only the platform background queue opts into its dedicated deadline.
        // Keep the HTTP client and the whole-response deadline in agreement.
        if let Some(limit) = background_timeout {
            *self.request.timeout_mut() = Some(limit);
        }
        let result = tokio::time::timeout(
            background_timeout.unwrap_or(REQUEST_TIMEOUT),
            send_once(self.http, self.request, self.anthropic),
        )
        .await;
        let (status, counts, value) = match result {
            Ok(SendOutcome::Succeeded(text, usage)) => {
                let raw = text.trim();
                let json = raw
                    .strip_prefix("```json")
                    .or_else(|| raw.strip_prefix("```"))
                    .and_then(|s| s.strip_suffix("```"))
                    .unwrap_or(raw);
                let value = serde_json::from_str::<Value>(json).ok().filter(|v| {
                    v.is_object()
                        && validate_outbound(v).is_ok()
                        && ["unknown", "pending", "failed"]
                            .iter()
                            .all(|k| v.get(k).is_none())
                });
                (
                    if value.is_some() {
                        "succeeded"
                    } else {
                        "invalid"
                    },
                    usage,
                    value,
                )
            }
            Ok(SendOutcome::Invalid(usage)) => ("invalid", usage, None),
            Ok(SendOutcome::NotSent(_) | SendOutcome::Failed(_)) => {
                ("failed", UsageCounts::default(), None)
            }
            Err(_) | Ok(SendOutcome::Unknown) => ("unknown", UsageCounts::default(), None),
        };
        Answer {
            usage: Receipt {
                status,
                input: counts.input,
                output: counts.output,
                read: counts.read,
                write: counts.write,
            },
            value,
        }
    }
}
