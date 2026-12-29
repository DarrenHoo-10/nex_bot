//! Local import provenance only. No call here authorizes a task or a
//! network request. The caller still verifies the live login and mandate.
use super::*;

impl<M: Send> PgTx<M> {
    pub async fn finance_imported_local(
        &mut self,
        primary: Uuid,
        id: &str,
        issuer: &str,
        subject: &str,
    ) -> Result<bool> {
        sqlx::query_scalar("SELECT EXISTS(
            SELECT FROM control.stock_import_origin o
            JOIN control.user_sessions s ON (s.wid,s.id)=(o.wid,o.session_id)
            JOIN control.identity i ON (i.wid,i.target_wid,i.issuer,i.subject)=(o.wid,o.primary_wid,o.issuer,o.subject)
            JOIN control.identity_provider p ON p.wid=o.wid AND p.id=1 AND p.connected
            JOIN control.external_identities e ON (e.wid,e.id,e.user_id)=(p.wid,p.external_identity_id,s.user_id)
            JOIN control.users u ON (u.wid,u.id)=(s.wid,s.user_id)
            JOIN control.workspaces w ON (w.wid,w.id,w.owner_user_id)=(s.wid,s.workspace_id,s.user_id)
            JOIN control.memberships m ON (m.wid,m.workspace_id,m.user_id)=(w.wid,w.id,w.owner_user_id)
            WHERE o.wid=$1 AND o.session_id=$2 AND o.primary_wid=$3 AND o.issuer=$4 AND o.subject=$5
              AND o.rule='stock-origin-v1' AND o.eligible AND NOT o.retired AND NOT o.detached
              AND app.stock_origin_live(o.wid,o.batch_id,o.cut_id,o.cut_epoch)
              AND i.revoked_at IS NULL AND e.id=o.external_id AND p.version=o.provider_version
              AND e.protocol='native-v1' AND p.base_url=e.issuer AND (e.issuer,e.subject)=(o.issuer,o.subject)
              AND e.status='active' AND e.revoked_at IS NULL AND u.status='active' AND w.status='active' AND m.status='active'
              AND s.protocol='local' AND s.revocation_mode='local' AND s.external_identity_id IS NULL
              AND s.id<>'desktop-owner' AND s.workspace_id='personal' AND s.user_id='local-owner'
              AND s.created_at=o.session_created AND s.version=o.session_version AND s.expires_at=o.session_expires
              AND s.revoked_at IS NULL AND s.expires_at>extract(epoch FROM clock_timestamp())*1000
              AND sha256(convert_to(s.token_hash,'UTF8'))=o.token_pin
              AND NOT EXISTS(SELECT FROM control.revocation r WHERE r.wid=s.wid AND r.kind='session' AND r.digest=decode(s.token_hash,'hex'))
              AND NOT EXISTS(SELECT FROM control.deleted_subjects d WHERE (d.wid,d.issuer,d.subject)=(o.wid,o.issuer,o.subject))
              AND NOT EXISTS(SELECT FROM control.finance_exchange x WHERE x.wid=s.wid AND x.session_id=s.id))")
             .bind(self.context().wid()).bind(id).bind(primary).bind(issuer).bind(subject)
             .fetch_one(self.connection()).await.map_err(db_error)
    }

    /// May be called only by the ordinary owner-locked revocation path.
    pub async fn finance_imported_revocable(&mut self, id: &str) -> Result<bool> {
        sqlx::query_scalar("SELECT EXISTS(
           SELECT FROM control.stock_import_origin o JOIN control.user_sessions s
              ON (s.wid,s.id)=(o.wid,o.session_id)
           WHERE o.wid=$1 AND o.session_id=$2 AND o.rule='stock-origin-v1' AND NOT o.detached
             AND app.stock_origin_live(o.wid,o.batch_id,o.cut_id,o.cut_epoch)
             AND s.id<>'desktop-owner' AND s.workspace_id='personal' AND s.user_id='local-owner'
             AND s.protocol='local' AND s.revocation_mode='local' AND s.external_identity_id IS NULL
             AND s.created_at=o.session_created AND sha256(convert_to(s.token_hash,'UTF8'))=o.token_pin
             AND NOT EXISTS(SELECT FROM control.finance_exchange x WHERE x.wid=s.wid AND x.session_id=s.id))")
            .bind(self.context().wid()).bind(id).fetch_one(self.connection()).await.map_err(db_error)
    }

    /// Keep a retired origin distinguishable from a new exchange.
    pub async fn finance_has_import_origin(&mut self, id: &str) -> Result<bool> {
        sqlx::query_scalar(
            "SELECT EXISTS(SELECT FROM app.stock_import_origin WHERE wid=$1 AND session_id=$2)",
        )
        .bind(self.context().wid())
        .bind(id)
        .fetch_one(self.connection())
        .await
        .map_err(db_error)
    }

    pub async fn finance_imported_binding(
        &mut self,
        id: &str,
        instance: &str,
        grant: &str,
        connector: &str,
    ) -> Result<bool> {
        sqlx::query_scalar("SELECT EXISTS(
            SELECT FROM app.stock_import_origin o
            JOIN app.user_sessions s ON (s.wid,s.id)=(o.wid,o.session_id)
            JOIN app.memberships m ON (m.wid,m.workspace_id,m.user_id)=(s.wid,s.workspace_id,s.user_id)
            JOIN app.users u ON (u.wid,u.id)=(s.wid,s.user_id)
            JOIN app.stock_finance_sessions f ON (f.wid,f.session_id,f.instance_id,f.grant_id)=(o.wid,o.session_id,o.instance_id,o.grant_id)
            JOIN app.stock_finance_bindings b ON (b.wid,b.instance_id,b.grant_id,b.connector_id)=(o.wid,o.instance_id,o.grant_id,o.connector_id)
            JOIN app.personal_connectors c ON (c.wid,c.id,c.version)=(o.wid,o.connector_id,o.connector_version)
            WHERE o.wid=$1 AND o.session_id=$2 AND o.instance_id=$3 AND o.grant_id=$4 AND o.connector_id=$5
              AND o.rule='stock-origin-v1' AND o.eligible AND NOT o.retired AND NOT o.detached
              AND app.stock_origin_live(o.wid,o.batch_id,o.cut_id,o.cut_epoch)
              AND s.id<>'desktop-owner' AND s.workspace_id='personal' AND s.user_id='local-owner'
              AND u.status='active' AND m.status='active' AND s.protocol='local' AND s.revoked_at IS NULL
              AND s.version=o.session_version AND s.expires_at=o.session_expires
              AND least(s.expires_at,b.expires_at)>extract(epoch FROM clock_timestamp())*1000
              AND (b.issuer,b.subject)=(o.issuer,o.subject) AND c.kind='stock-finance'
              AND c.enabled=1 AND c.workspace_id=s.workspace_id AND c.owner_user_id=s.user_id)")
           .bind(self.context().wid()).bind(id).bind(instance).bind(grant).bind(connector)
           .fetch_one(self.connection()).await.map_err(db_error)
    }
}
