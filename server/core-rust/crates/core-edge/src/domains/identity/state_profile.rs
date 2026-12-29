//! The public identity tables are owned by G. Only the verified owner's
//! successful workspace state receives this projection.
use super::*;

const STATE_LIMIT: usize = 32 * 1024 * 1024;

fn unavailable() -> CoreError {
    CoreError::Identity {
        status: 503,
        code: Some("state_profile_unavailable"),
        message: "账号资料暂时不可用，请稍后重试。".into(),
    }
}
fn malformed() -> CoreError {
    CoreError::Identity {
        status: 502,
        code: Some("invalid_workspace_state"),
        message: "无法读取工作区状态。".into(),
    }
}

pub(super) async fn attach(g: &Gateway, check: &Check, response: Response) -> Result<Response> {
    attach_scoped(g, None, check, response).await
}

pub(in crate::domains::identity) async fn attach_account(
    g: &Gateway,
    account_wid: uuid::Uuid,
    check: &Check,
    response: Response,
) -> Result<Response> {
    attach_scoped(g, Some(account_wid), check, response).await
}

async fn attach_scoped(
    g: &Gateway,
    account: Option<uuid::Uuid>,
    check: &Check,
    response: Response,
) -> Result<Response> {
    let Check::Session { session, digest } = check else {
        return Ok(response);
    };
    if response.status() != axum::http::StatusCode::OK {
        return Ok(response);
    }
    // Consume the bounded response before acquiring a G read connection.
    let (parts, body) = response.into_parts();
    if parts.headers.contains_key(header::CONTENT_ENCODING) {
        return Err(malformed());
    }
    let bytes = axum::body::to_bytes(body, STATE_LIMIT)
        .await
        .map_err(|_| malformed())?;
    let profile = {
        if let Some(wid) = account {
            g.bindings.protection.check(&wid.to_string())?;
        }
        g.bindings.protection.check(digest)?;
        let mut tx = g.read().await.map_err(|_| unavailable())?;
        if let Some(wid) = account {
            let live = tx
                .lookup_account_session_by_id(wid, session)
                .await
                .map_err(|_| unavailable())?
                .ok_or(CoreError::Unauthorized)?;
            super::super::unified::admit(live.state)?;
            if live.active.digest != *digest {
                return Err(CoreError::Unauthorized);
            }
            let upstream: core_wire::domains::identity::Upstream = g
                .vault
                .open(&live.active.cipher)
                .map_err(|_| unavailable())?;
            tx.account_profile(wid, &upstream.display_name, upstream.email.as_deref())
                .await
                .map_err(|_| unavailable())?
        } else {
            // primary() requires local-owner, an active membership, and the
            // same session generation that was verified before dispatch.
            let current = tx
                .primary(None, Some(session))
                .await
                .map_err(|_| unavailable())?
                .ok_or(CoreError::Unauthorized)?;
            if current.digest != *digest {
                return Err(CoreError::Unauthorized);
            }
            tx.identity_profile().await.map_err(|_| unavailable())?
        }
    };
    merge(parts, &bytes, json!(profile))
}

fn merge(mut parts: axum::http::response::Parts, bytes: &[u8], profile: Value) -> Result<Response> {
    let mut value: Value = serde_json::from_slice(bytes).map_err(|_| malformed())?;
    value
        .as_object_mut()
        .ok_or_else(malformed)?
        .insert("userProfile".into(), profile);
    let output = serde_json::to_vec(&value).map_err(|_| malformed())?;
    if output.len() > STATE_LIMIT {
        return Err(CoreError::TooLarge);
    }
    for name in [
        "transfer-encoding",
        "content-md5",
        "digest",
        "content-digest",
        "repr-digest",
        "last-modified",
    ] {
        parts.headers.remove(name);
    }
    parts
        .headers
        .insert(header::CONTENT_LENGTH, output.len().into());
    if parts.headers.contains_key(header::ETAG) {
        let etag = format!("\"{}\"", hex(&sha(&output)))
            .parse()
            .map_err(|_| CoreError::Internal)?;
        parts.headers.insert(header::ETAG, etag);
    }
    Ok(Response::from_parts(parts, Body::from(output)))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn state_profile_changes_length_and_validator_and_rejects_invalid_json() {
        let (parts, _) = axum::http::Response::builder()
            .header("etag", "old")
            .header("content-length", "2")
            .header("content-digest", "old")
            .body(Body::empty())
            .unwrap()
            .into_parts();
        let response = merge(
            parts,
            br#"{"sync":{"cursor":9}}"#,
            json!({"nickname":"示例"}),
        )
        .unwrap();
        assert!(!response.headers().contains_key("content-digest"));
        let (parts, body) = response.into_parts();
        let bytes = axum::body::to_bytes(body, STATE_LIMIT).await.unwrap();
        assert_eq!(
            parts.headers[header::CONTENT_LENGTH],
            bytes.len().to_string()
        );
        assert_ne!(parts.headers[header::ETAG], "old");
        assert_eq!(
            serde_json::from_slice::<Value>(&bytes).unwrap(),
            json!({"sync":{"cursor":9},"userProfile":{"nickname":"示例"}})
        );
        assert!(merge(parts, b"[", json!({})).is_err());
    }
}
