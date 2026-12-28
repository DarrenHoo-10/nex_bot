//! A remote decision applies only to the session and version read before
//! the request. The writer still checks the locked row and local projection.
use super::*;
use core_domain::access::WorkspaceContext;

#[derive(Clone)]
pub struct SessionVerification {
    wid: Uuid,
    subject: Option<(String, i64)>,
    active: bool,
}

impl SessionVerification {
    pub async fn recheck(
        &mut self,
        ctx: &WorkspaceContext,
        port: &dyn Runtime<PgWrite, PgRead>,
    ) -> Result<()> {
        if ctx.wid() != self.wid {
            return Err(CoreError::Forbidden);
        }
        if let Some((id, version)) = &self.subject {
            self.active = false;
            self.active = port.active(ctx, id, *version).await?;
        }
        Ok(())
    }

    pub(super) fn allows(&self, wid: Uuid, id: &str, version: i64) -> bool {
        self.wid == wid
            && self.active
            && self
                .subject
                .as_ref()
                .is_some_and(|(s, v)| s == id && *v == version)
    }
}

pub(super) fn callback_digest_for_mode(
    query: &[(String, String)],
    mode: &core_domain::site::account::RouteMode,
) -> Option<String> {
    let mut values = query.iter().filter(|(k, _)| k == "state");
    let value = &values.next()?.1;
    if value.len() > 200 || values.next().is_some() {
        return None;
    }
    if matches!(
        mode,
        core_domain::site::account::RouteMode::ForwardMigrated(_)
    ) {
        let raw = core_domain::site::account::strip_routed_for_mode(value, mode)?;
        if raw.len() != 43
            || !raw
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
        {
            return None;
        }
    }
    Some(sha(value))
}

pub(super) fn callback_digest(query: &[(String, String)]) -> Option<String> {
    let mode = core_domain::site::account::route_mode().ok()?;
    callback_digest_for_mode(query, &mode)
}

impl PgRead {
    pub async fn connector_callback_session(
        mut self,
        provider: &str,
        query: &[(String, String)],
    ) -> Result<SessionVerification> {
        if !matches!(self.context().principal(), Principal::Callback(kind) if kind==&format!("oauth.{provider}"))
        {
            return Err(CoreError::Forbidden);
        }
        let wid = self.context().wid();
        let subject = sqlx::query_as(
            "SELECT session_id,session_version FROM app.connector_oauth
            WHERE wid=$1 AND state_hash=$2 AND provider=$3 AND status='pending' AND device IS NULL
              AND expires_at>floor(extract(epoch FROM clock_timestamp())*1000)",
        )
        .bind(wid)
        .bind(callback_digest(query))
        .bind(provider)
        .fetch_optional(self.connection())
        .await
        .map_err(db_error)?;
        Ok(SessionVerification {
            wid,
            subject,
            active: false,
        })
    }

    pub async fn connector_work_session(mut self, a: &Attempt) -> Result<SessionVerification> {
        if !matches!(self.context().principal(), Principal::Job(_))
            || a.kind != WORK
            || sha(a.key.as_str()) != a.payload_ref
        {
            return Err(CoreError::Forbidden);
        }
        let wid = self.context().wid();
        let subject=sqlx::query_as("SELECT coalesce(o.session_id,w.session_id), coalesce(o.session_version,w.session_version)
            FROM app.connector_work w LEFT JOIN app.connector_oauth o ON
              w.operation IN ('exchange','device_begin','device_poll') AND o.wid=w.wid AND o.id=w.target
            WHERE w.wid=$1 AND w.id=$2 AND w.operation<>'revoke' AND w.result IS NULL
              AND coalesce(o.session_id,w.session_id) IS NOT NULL")
            .bind(wid).bind(&a.payload_ref).fetch_optional(self.connection()).await.map_err(db_error)?;
        Ok(SessionVerification {
            wid,
            subject,
            active: false,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn callback_digest_hashes_full_signup_slot_oauth_state_and_rejects_duplicates() {
        let raw = "0123456789abcdefABCDEF0123456789abcdefABCDE";
        let state = core_domain::site::account::routed_for(raw.into(), true, Some("0001")).unwrap();
        assert_eq!(state, format!("nxc2_0001_{raw}"));
        assert!(state.len() <= 200);

        let digest = callback_digest(&[("state".into(), state.clone())]).expect("digest");
        assert_eq!(digest, sha(&state));
        // Stripping or altering the slot prefix changes the lookup digest.
        assert_ne!(
            Some(digest.clone()),
            callback_digest(&[("state".into(), raw.into())])
        );
        assert_ne!(
            Some(digest.clone()),
            callback_digest(&[("state".into(), format!("nxc2_0002_{raw}"))])
        );
        assert_ne!(
            Some(digest),
            callback_digest(&[("state".into(), format!("nxc1_{raw}"))])
        );
        // Duplicate or oversized state parameters are rejected.
        assert_eq!(
            callback_digest(&[
                ("state".into(), state.clone()),
                ("state".into(), state.clone())
            ]),
            None
        );
        assert_eq!(callback_digest(&[("state".into(), "a".repeat(201))]), None);

        let fwd = core_domain::site::account::RouteMode::ForwardMigrated("a".repeat(64));
        let fwd_state = core_domain::site::account::routed_for_mode(raw.into(), &fwd).unwrap();
        assert_eq!(fwd_state, format!("nxf1_{raw}"));
        assert_eq!(
            callback_digest_for_mode(&[("state".into(), fwd_state.clone())], &fwd),
            Some(sha(&fwd_state))
        );
        assert_eq!(
            callback_digest_for_mode(&[("state".into(), raw.into())], &fwd),
            None
        );
        assert_eq!(
            callback_digest_for_mode(&[("state".into(), format!("nxc1_{raw}"))], &fwd),
            None
        );
        assert_eq!(
            callback_digest_for_mode(&[("state".into(), state)], &fwd),
            None
        );
    }
}
