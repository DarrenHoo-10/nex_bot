//! The two import roles never see each other's tables. Compare the two
//! frozen projections in the trusted command and use the controller only
//! for readback of the other scope's sealed inventory.
use super::*;
use ring::digest::digest;
use serde_json::{Value as Json, json};
use sqlx::PgConnection;
use zeroize::Zeroizing;

pub(super) const RULE: &str = "stock-origin-v1";
pub(super) fn version() -> &'static str {
    static ID: std::sync::LazyLock<String> = std::sync::LazyLock::new(|| {
        let mut h = Context::new(&SHA256);
        for text in [
            RULE,
            include_str!("stock.rs"),
            include_str!("../../../../../migrations/0695_stock_import_origin.sql"),
        ] {
            let normalized = text.replace("\r\n", "\n");
            h.update(&(normalized.len() as u64).to_be_bytes());
            h.update(normalized.as_bytes());
        }
        contract::hex(h.finish().as_ref())
    });
    &ID
}

#[derive(PartialEq)]
struct Record {
    id: String,
    session_version: i64,
    session_expires: i64,
    session_created: i64,
    token_pin: Vec<u8>,
    issuer: String,
    subject: String,
    external: String,
    provider_version: i64,
    instance: String,
    grant: String,
    connector: String,
    connector_version: i64,
    eligible: bool,
    binding_hash: Vec<u8>,
}

struct Projection {
    rows: Vec<Record>,
    // Compare encrypted source columns only in the command. Neither the
    // common digest nor either provenance table contains lease material.
    leases: Vec<(Zeroizing<String>, Zeroizing<String>)>,
}

fn read(db: &rusqlite::Connection, req: &Request, inputs: &Inputs, at: i64) -> Result<Projection> {
    source::migration_version(db)?;
    let mut q=db.prepare(
        "SELECT f.session_id,f.instance_id,f.grant_id,f.lease,
           s.token_hash,s.version,s.created_at,s.expires_at,s.protocol,s.revocation_mode,s.external_identity_id,
           s.workspace_id,s.user_id,b.issuer,b.subject,b.connector_id,b.grant_id,b.lease,b.expires_at,
           coalesce(p.external_identity_id,''),coalesce(p.version,0),coalesce(c.version,0),
           coalesce(u.version,0),coalesce(m.version,0),coalesce(w.version,0),
           coalesce(s.revoked_at IS NULL AND s.expires_at>?1 AND b.expires_at>?1 AND b.grant_id=f.grant_id
             AND u.status='active' AND w.status='active' AND m.status='active' AND p.connected=1
             AND p.base_url=b.issuer AND e.protocol='native-v1' AND e.issuer=b.issuer AND e.subject=b.subject
             AND e.status='active' AND e.revoked_at IS NULL AND c.kind='stock-finance' AND c.enabled=1 AND c.version>0
             AND NOT EXISTS(SELECT 1 FROM deleted_subjects d WHERE d.issuer=b.issuer AND d.subject=b.subject)
             AND NOT EXISTS(SELECT 1 FROM identity_revocations v WHERE v.session_id=s.id),0),
           s.upstream_session_ref IS NULL
         FROM stock_finance_sessions f
         LEFT JOIN user_sessions s ON s.id=f.session_id
         LEFT JOIN stock_finance_bindings b ON b.instance_id=f.instance_id
         LEFT JOIN users u ON u.id=s.user_id
         LEFT JOIN workspaces w ON w.id=s.workspace_id AND w.owner_user_id=u.id
         LEFT JOIN memberships m ON m.workspace_id=w.id AND m.user_id=u.id
         LEFT JOIN identity_provider p ON p.id=1
         LEFT JOIN external_identities e ON e.id=p.external_identity_id AND e.user_id=u.id
         LEFT JOIN personal_connectors c ON c.id=b.connector_id AND c.owner_user_id=s.user_id AND c.workspace_id=s.workspace_id
         ORDER BY f.session_id COLLATE BINARY")?;
    let mut cursor = q.query([at])?;
    let mut rows: Vec<Record> = vec![];
    let mut leases = vec![];
    while let Some(r) = cursor.next()? {
        let text = |i: usize| -> Result<String> { Ok(r.get(i)?) };
        let n = |i: usize| -> Result<i64> { Ok(r.get(i)?) };
        let id = text(0)?;
        let instance = text(1)?;
        let grant = text(2)?;
        let token = Zeroizing::new(text(4)?);
        let session_version = n(5)?;
        let session_created = n(6)?;
        let session_expires = n(7)?;
        let issuer = text(13)?;
        let subject = text(14)?;
        let connector = text(15)?;
        let external = text(19)?;
        let provider_version = n(20)?;
        let connector_version = n(21)?;
        if id == "desktop-owner"
            || [&id, &instance, &grant, &issuer, &subject]
                .iter()
                .any(|s| s.trim().is_empty())
            || rows.last().is_some_and(|p| p.id >= id)
            || session_version < 1
            || session_created <= 0
            || session_expires <= session_created
            || text(8)? != "local"
            || text(9)? != "local"
            || r.get::<_, Option<String>>(10)?.is_some()
            || text(11)? != "personal"
            || text(12)? != "local-owner"
            || !r.get::<_, bool>(26)?
            || token.len() != 64
            || !token
                .bytes()
                .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
        {
            return Err(Error::Integrity);
        }
        let original = Zeroizing::new(text(3)?);
        let current = Zeroizing::new(text(17)?);
        if !inputs.secrets.verify(&original) || !inputs.secrets.verify(&current) {
            return Err(Error::Key);
        }
        leases.push((original, current));
        let account = serde_json::to_string(&(&issuer, &subject)).map_err(|_| Error::Integrity)?;
        let eligible = r.get::<_, bool>(25)?
            && !connector.trim().is_empty()
            && !external.trim().is_empty()
            && provider_version > 0
            && inputs.issuer == issuer
            && inputs.accounts.get(&req.wid)
                == Some(&core_domain::domains::identity::hash(&account));
        let bytes = serde_json::to_vec(&(
            RULE,
            req.cut_id,
            req.cut_epoch,
            req.wid,
            (&id, session_version, session_created, session_expires),
            ("personal", "local-owner", n(22)?, n(23)?, n(24)?),
            (&issuer, &subject, &external, provider_version),
            (&instance, &grant, text(16)?, n(18)?),
            (&connector, connector_version),
            eligible,
        ))
        .map_err(|_| Error::Integrity)?;
        let binding_hash = digest(&SHA256, &bytes).as_ref().to_vec();
        let token_pin = digest(&SHA256, token.as_bytes()).as_ref().to_vec();
        rows.push(Record {
            id,
            session_version,
            session_created,
            session_expires,
            token_pin,
            issuer,
            subject,
            external,
            provider_version,
            instance,
            grant,
            connector,
            connector_version,
            eligible,
            binding_hash,
        });
    }
    Ok(Projection { rows, leases })
}

pub(super) struct Frozen {
    projection: Projection,
    at: i64,
    pins: Vec<(PathBuf, source::Pinned)>,
    gateway_hash: String,
}

fn table(action: Action) -> &'static str {
    if action == Action::Public {
        "control.stock_import_origin"
    } else {
        "app.stock_import_origin"
    }
}
fn same(a: &Projection, b: &Projection) -> Result<()> {
    if a.rows != b.rows || a.leases != b.leases {
        return Err(Error::Integrity);
    }
    Ok(())
}
impl Frozen {
    pub(super) fn load(req: &Request, inputs: &Inputs) -> Result<Self> {
        let public = req.paths(Action::Public);
        let [raw, _] = req.paths(Action::Primary);
        let pins = [&raw, &public[0], &public[1]]
            .into_iter()
            .map(|p| Ok((p.clone(), source::Pinned::open(p)?)))
            .collect::<Result<Vec<_>>>()?;
        let gateway_hash = req.stock_anchor()?;
        let directory = source::Source::reader(&public[1])?;
        let at: i64 = directory.0.query_row(
            "SELECT verified_at FROM accounts WHERE target_wid=? AND version=1",
            [req.wid.to_string()],
            |r| r.get(0),
        )?;
        if at <= 0 {
            return Err(Error::Integrity);
        }
        let projection = read(&source::Source::reader(&raw)?.0, req, inputs, at)?;
        same(
            &projection,
            &read(&source::Source::reader(&public[0])?.0, req, inputs, at)?,
        )?;
        let frozen = Self {
            projection,
            at,
            pins,
            gateway_hash,
        };
        frozen.check_files()?;
        Ok(frozen)
    }
    pub(super) fn check_files(&self) -> Result<()> {
        for (p, h) in &self.pins {
            h.check(p)?;
        }
        Ok(())
    }

    fn values(&self, r: &Request, a: Action, batch: Uuid) -> Vec<Json> {
        let binary = |bytes: &[u8]| format!("\\x{}", contract::hex(bytes));
        self.projection.rows.iter().map(|x|{
            let mut o=json!({"wid":r.target(a),"session_id":x.id,"batch_id":batch,"cut_id":r.cut_id,
              "cut_epoch":r.cut_epoch,"primary_wid":r.wid,"rule":RULE,"session_version":x.session_version,
              "session_expires":x.session_expires,"issuer":x.issuer,"subject":x.subject,
              "binding_hash":binary(&x.binding_hash),"eligible":x.eligible,"retired":false,"detached":false});
            let local=if a==Action::Public{
                json!({"token_pin":binary(&x.token_pin),"session_created":x.session_created,
                   "external_id":x.external,"provider_version":x.provider_version})
            }else{
                json!({"instance_id":x.instance,"grant_id":x.grant,"connector_id":x.connector,"connector_version":x.connector_version})
            };
            o.as_object_mut().unwrap().extend(local.as_object().unwrap().clone());
            o
        }).collect()
    }

    pub(super) async fn insert(
        &self,
        cut: &Cut<'_, '_>,
        conn: &mut PgConnection,
        dst: &target::Destination,
        report: &Report,
        progress: &mut impl FnMut(&Report) -> bool,
    ) -> Result<()> {
        let p = &cut.progress;
        let a = p.action;
        let req = p.req;
        self.check_files()?;
        if a == Action::Primary {
            same(
                &self.projection,
                &read(
                    &source::Source::reader(&cut.prepared.paths[0])?.0,
                    req,
                    p.inputs,
                    self.at,
                )?,
            )?;
            self.check_gateway(cut.control, req).await?;
        }
        let name = table(a);
        let sql = format!(
            "INSERT INTO {name} SELECT p.* FROM jsonb_populate_recordset(NULL::{name},$1) p
           WHERE NOT EXISTS (SELECT FROM {name} x WHERE x.wid=p.wid AND x.session_id=p.session_id)"
        );
        for rows in self.values(req, a, dst.batch).chunks(128) {
            let mut tx = dst.transaction(conn).await?;
            sqlx::query(&sql)
                .bind(sqlx::types::Json(rows))
                .execute(&mut *tx)
                .await?;
            tx.commit().await?;
            if !progress(report) {
                return Err(Error::Interrupted);
            }
        }
        Ok(())
    }

    pub(super) async fn verify(
        &self,
        tx: &mut PgConnection,
        req: &Request,
        a: Action,
        batch: Uuid,
        sealed: bool,
    ) -> Result<()> {
        self.check_files()?;
        let sql = format!(
            r#"SELECT to_jsonb(o) FROM {} o WHERE wid=$1 ORDER BY session_id COLLATE "C""#,
            table(a)
        );
        let mut actual: Vec<Json> = sqlx::query_scalar(&sql)
            .bind(req.target(a))
            .fetch_all(tx)
            .await?;
        // Activated rows may have lost authority. These two one-way flags
        // never change the original evidence or allow resume to reset it.
        if sealed {
            for row in &mut actual {
                row["retired"] = false.into();
                row["detached"] = false.into();
            }
        }
        if actual != self.values(req, a, batch) {
            return Err(Error::Integrity);
        }
        Ok(())
    }

    async fn check_gateway(&self, control: &PgPool, req: &Request) -> Result<()> {
        let mut tx = control.begin().await?;
        sqlx::query("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ, READ ONLY")
            .execute(&mut *tx)
            .await?;
        let batch:Uuid=sqlx::query_scalar("SELECT batch_id FROM control.import_batch WHERE wid=$1
             AND cut_id=$2 AND cut_epoch=$3 AND state='sealed' AND snapshot=decode($4,'hex') AND mapping=$5")
            .bind(req.edge).bind(req.cut_id).bind(req.cut_epoch).bind(&self.gateway_hash)
            .bind(format!("{}:{CHUNK}",req.mapping(Action::Public)?))
            .fetch_one(&mut *tx).await?;
        self.verify(&mut tx, req, Action::Public, batch, true)
            .await?;
        tx.commit().await?;
        Ok(())
    }
    pub(super) async fn replay(
        &self,
        control: &PgPool,
        req: &Request,
        a: Action,
        batch: Uuid,
    ) -> Result<()> {
        self.check_gateway(control, req).await?;
        if a == Action::Primary {
            let mut conn = control.acquire().await?;
            self.verify(&mut conn, req, a, batch, true).await?;
        }
        Ok(())
    }
}

pub(super) async fn verify_grants(conn: &mut PgConnection) -> Result<()> {
    let ok:bool=sqlx::query_scalar("WITH perms AS (
        SELECT r.oid AS actor,t.oid AS rel, t.relrowsecurity,t.relforcerowsecurity,
          (t.edge=(w.legacy_key='edge') AND p.purpose='import') AS writer,
          (t.edge=(w.legacy_key='edge') AND p.purpose IN ('edge','runtime','import')) AS reader
        FROM control.principal p JOIN control.workspace w USING(wid)
        JOIN pg_roles r ON r.oid=p.role_oid AND r.rolname=p.login
        CROSS JOIN (SELECT c.oid,c.relrowsecurity,c.relforcerowsecurity,
              c.oid='control.stock_import_origin'::regclass AS edge FROM pg_class c
              WHERE c.oid IN ('control.stock_import_origin'::regclass,'app.stock_import_origin'::regclass)) t
     )
     SELECT count(*) FILTER (WHERE writer)=2 AND count(*) FILTER (WHERE reader)=4
        AND bool_and(relrowsecurity AND relforcerowsecurity
          AND CASE WHEN writer THEN has_table_privilege(actor,rel,'INSERT') ELSE NOT has_any_column_privilege(actor,rel,'INSERT') END
          AND CASE WHEN reader THEN has_table_privilege(actor,rel,'SELECT') ELSE NOT has_any_column_privilege(actor,rel,'SELECT') END
          AND NOT has_table_privilege(actor,rel,'DELETE,TRUNCATE,TRIGGER,MAINTAIN,SELECT WITH GRANT OPTION,INSERT WITH GRANT OPTION')
          AND NOT has_any_column_privilege(actor,rel,'UPDATE,REFERENCES,SELECT WITH GRANT OPTION,INSERT WITH GRANT OPTION'))
        FROM perms").fetch_one(conn).await?;
    if !ok {
        return Err(Error::Database);
    }
    Ok(())
}
