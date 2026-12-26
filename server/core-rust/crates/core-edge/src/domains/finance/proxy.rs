//! Handoff for D02's ordinary request proxy. No native-login fallback.
use super::*;
use axum::{
    body::Body,
    extract::{FromRequest, Request},
    http::header,
};

/// Consumed by the primary-workspace forwarder. The signed nonce carries
/// the scope, never the original credential or an upstream delegation token.
pub struct FinanceRequest {
    pub request: Request,
    pub session: Session,
    pub scope: String,
}

impl FinanceEdge {
    async fn verified_target(
        &self,
        g: &Gateway,
        digest: &str,
        expected: Option<&Session>,
        check: impl Fn(&str) -> Result<()>,
    ) -> Result<(Session, String)> {
        check(digest)?;
        let row = g.read().await?.finance_local(digest).await?;
        let session = Session {
            id: s(&row["id"]).into(),
            version: row["version"].as_u64().ok_or(CoreError::Unauthorized)?,
        };
        if expected.is_some_and(|other| other != &session) {
            return Err(CoreError::Unauthorized);
        }
        // No G transaction may be held while W checks the bound delegation.
        let bot = self
            .transfer
            .verify(
                self.primary,
                &session,
                s(&row["issuer"]),
                s(&row["subject"]),
            )
            .await?;
        if bot.is_empty() {
            return Err(error(403, "此账号尚未连接金融助手"));
        }
        if g.read().await?.finance_local(digest).await? != row {
            return Err(CoreError::Unauthorized);
        }
        check(digest)?;
        Ok((session, bot))
    }

    fn scope(&self, session: &Session, bot: &str) -> String {
        hash(&json!([self.primary, session.id, session.version, bot]).to_string())
    }

    /// D02 selects the credential once and supplies ProtectionLog::check.
    /// Consume the request so a caller cannot accidentally forward a second
    /// body after checking the first. LegacyJson enforces the route byte limit.
    pub async fn authorize_proxy(
        &self,
        g: &Gateway,
        state: &AppState,
        selected: &str,
        request: Request,
        check: impl Fn(&str) -> Result<()>,
    ) -> std::result::Result<FinanceRequest, ApiError> {
        if !selected.starts_with("stock_") || selected.len() > 200 {
            return Err(CoreError::Unauthorized.into());
        }
        if request.headers().contains_key(header::UPGRADE) {
            return Err(error(403, FORBIDDEN).into());
        }
        let rule = restriction(request.method().as_str(), request.uri().path())?;
        let (mut parts, body) = request.into_parts();
        parts.headers.remove(header::AUTHORIZATION);
        parts.headers.remove(header::COOKIE);
        let (object, body) = if matches!(rule, Restriction::Body(_)) {
            let parsed =
                LegacyJson::<Value>::from_request(Request::from_parts(parts.clone(), body), state)
                    .await?;
            (parsed.value, Body::from(parsed.raw))
        } else {
            (Value::Null, body)
        };
        let (session, bot) = self
            .verified_target(g, &hash(selected), None, check)
            .await?;
        allowed(
            parts.method.as_str(),
            parts.uri.path(),
            parts.uri.query().unwrap_or_default(),
            &object,
            &bot,
        )?;
        Ok(FinanceRequest {
            scope: self.scope(&session, &bot),
            session,
            request: Request::from_parts(parts, body),
        })
    }

    /// D02 calls only after authenticating W's signed return envelope and
    /// committing consumption of its nonce. Never treat this as a native session.
    pub async fn recheck_proxy(
        &self,
        g: &Gateway,
        session: &Session,
        scope: &str,
        check: impl Fn(&str) -> Result<()>,
    ) -> Result<()> {
        let digest = g.read().await?.finance_digest(session).await?;
        let (_, bot) = self
            .verified_target(g, &digest, Some(session), check)
            .await?;
        if self.scope(session, &bot) != scope {
            return Err(CoreError::Unauthorized);
        }
        Ok(())
    }
}
