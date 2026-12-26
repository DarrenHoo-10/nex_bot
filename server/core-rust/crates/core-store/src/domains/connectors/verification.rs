//! A remote decision applies only to the session and version read before
//! the request. The writer still checks the locked row and local projection.
use super::*;
use crate::postgres::PgRead;
use core_domain::access::WorkspaceContext;

#[derive(Clone)]
pub struct SessionCheck {
    wid: Uuid,
    subject: Option<(String, i64)>,
    active: bool,
}

impl SessionCheck {
    // Background scans have no user session. This cannot authorize any subject.
    pub(super) fn background(wid: Uuid) -> Self {
        Self {
            wid,
            subject: None,
            active: false,
        }
    }
    pub async fn recheck(
        &mut self,
        ctx: &WorkspaceContext,
        port: &dyn Runtime<PgWrite>,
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

pub(super) fn callback_digest(query: &[(String, String)]) -> Option<String> {
    let mut values = query.iter().filter(|(k, _)| k == "state");
    let value = &values.next()?.1;
    (value.len() <= 200 && values.next().is_none()).then(|| sha(value))
}

impl PgRead {
    pub async fn connector_callback_session(
        mut self,
        provider: &str,
        query: &[(String, String)],
    ) -> Result<SessionCheck> {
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
        Ok(SessionCheck {
            wid,
            subject,
            active: false,
        })
    }

    pub async fn connector_work_session(mut self, a: &Attempt) -> Result<SessionCheck> {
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
        Ok(SessionCheck {
            wid,
            subject,
            active: false,
        })
    }
}
