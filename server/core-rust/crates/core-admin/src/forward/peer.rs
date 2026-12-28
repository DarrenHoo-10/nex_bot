//! Only the separate offline provisioning command accepts a database owner.
use super::wire::{Failure, Result};
use crate::switch::files;
use serde::Deserialize;
use sqlx::{
    ConnectOptions, PgPool,
    postgres::{PgConnectOptions, PgPoolOptions},
};
use std::{path::PathBuf, time::Duration};

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub(super) struct Peers {
    socket: PathBuf,
    port: u16,
    pub(super) database: String,
    pub(super) database_oid: i64,
    importer: String,
    shadow: String,
}

pub(super) struct Pools {
    pub importer: PgPool,
    pub shadow: PgPool,
}

impl Pools {
    pub async fn close(self) {
        tokio::join!(self.importer.close(), self.shadow.close());
    }
}

fn identifier(s: &str) -> bool {
    (1..=63).contains(&s.len()) && s.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_')
}

impl Peers {
    fn check(&self) -> Result<()> {
        if !cfg!(unix)
            || self.port == 0
            || self.database_oid <= 0
            || self.importer == self.shadow
            || ![&self.database, &self.importer, &self.shadow]
                .into_iter()
                .all(|s| identifier(s))
            || std::env::vars_os()
                .any(|(k, _)| k.to_string_lossy().to_ascii_uppercase().starts_with("PG"))
        {
            return Err(Failure::Invalid);
        }
        files::private(&self.socket, true).map_err(|_| Failure::Permission)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::{FileTypeExt, MetadataExt};
            let dir = self
                .socket
                .symlink_metadata()
                .map_err(|_| Failure::Permission)?;
            let socket = self
                .socket
                .join(format!(".s.PGSQL.{}", self.port))
                .symlink_metadata()
                .map_err(|_| Failure::Permission)?;
            if !socket.file_type().is_socket()
                || dir.uid() != socket.uid()
                || dir.uid() != nix::unistd::geteuid().as_raw()
            {
                return Err(Failure::Permission);
            }
        }
        Ok(())
    }

    pub(super) async fn business_reader(
        target: &super::finalize::TargetDatabase,
        control: &PgPool,
    ) -> Result<PgPool> {
        let reader: String = sqlx::query_scalar(
            "SELECT login::text FROM control.principal WHERE wid=$1 AND purpose='shadow'",
        )
        .bind(target.app_wid)
        .fetch_one(control)
        .await
        .map_err(|_| Failure::Permission)?;
        let peers = Self {
            socket: target.socket.clone(),
            port: target.port,
            database: target.database.clone(),
            database_oid: target.database_oid,
            importer: target.controller_role.clone(),
            shadow: reader,
        };
        peers.check()?;
        peers.pool(&peers.shadow, true, false).await
    }

    pub(super) async fn connect(&self) -> Result<Pools> {
        self.check()?;
        let importer = self.pool(&self.importer, false, false).await?;
        let shadow = match self.pool(&self.shadow, true, false).await {
            Ok(pool) => pool,
            Err(error) => {
                importer.close().await;
                return Err(error);
            }
        };
        Ok(Pools { importer, shadow })
    }

    async fn pool(&self, role: &str, read_only: bool, owner: bool) -> Result<PgPool> {
        let opts = PgConnectOptions::new()
            .socket(&self.socket)
            .port(self.port)
            .database(&self.database)
            .username(role)
            .application_name("forward-sync")
            .disable_statement_logging()
            .options([
                ("lock_timeout", "2000"),
                ("statement_timeout", "180000"),
                ("idle_in_transaction_session_timeout", "180000"),
                (
                    "default_transaction_read_only",
                    if read_only { "on" } else { "off" },
                ),
            ]);
        let oid = self.database_oid;
        let name = role.to_owned();
        PgPoolOptions::new().max_connections(1).acquire_timeout(Duration::from_secs(5))
            .after_connect(move |conn, _| {
                let name = name.clone();
                Box::pin(async move {
                    let pinned: bool = sqlx::query_scalar(
                        "SELECT EXISTS(SELECT FROM pg_catalog.pg_database d, pg_catalog.pg_roles r
                         WHERE d.datname=current_database() AND d.oid::bigint=$1 AND r.rolname=session_user
                           AND session_user=current_user AND session_user::text=$2 AND r.rolcanlogin
                           AND NOT (r.rolsuper OR r.rolbypassrls OR r.rolcreatedb OR r.rolcreaterole OR r.rolreplication)
                           AND (d.datdba=r.oid)=$4 AND inet_server_addr() IS NULL AND current_setting('row_security')='on'
                           AND current_setting('transaction_read_only')::boolean=$3)"
                    ).bind(oid).bind(name).bind(read_only).bind(owner).fetch_one(conn).await?;
                    if !pinned { return Err(sqlx::Error::Protocol("invalid forward peer".into())); }
                    Ok(())
                })
            }).connect_with(opts).await.map_err(|_| Failure::Storage)
    }
}

#[derive(Deserialize)]
#[serde(transparent)]
struct SetupRequest(#[serde(deserialize_with = "files::named")] Setup);

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct Setup {
    version: u8,
    #[serde(deserialize_with = "files::named")]
    binding: super::wire::Binding,
    #[serde(deserialize_with = "files::named")]
    peers: Peers,
    owner: String,
    legacy_core_id: String,
    public_core_id: String,
}

pub(super) fn provision(path: &std::path::Path, verify_only: bool) -> Result<()> {
    use super::{command::private, shadow};
    if !cfg!(unix) {
        return Err(Failure::Permission);
    }
    private(path.parent().ok_or(Failure::Invalid)?, true).map_err(|_| Failure::Permission)?;
    private(path, false).map_err(|_| Failure::Permission)?;
    let SetupRequest(req) = files::json(path).map_err(|_| Failure::Invalid)?;
    let peers = req.peers;
    peers.check()?;
    if req.version != 1
        || !identifier(&req.owner)
        || req.owner == peers.importer
        || req.owner == peers.shadow
        || peers.database != format!("nex_forward_{}", req.binding.target_wid.simple())
    {
        return Err(Failure::Binding);
    }
    let spec = shadow::PrepareSpec {
        binding: req.binding,
        import_role: peers.importer.clone(),
        shadow_role: peers.shadow.clone(),
        legacy_core_id: req.legacy_core_id,
        public_core_id: req.public_core_id,
    };
    spec.validate()?;
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|_| Failure::Storage)?
        .block_on(async {
            let admin = peers.pool(&req.owner, verify_only, true).await?;
            let result = if verify_only {
                shadow::verify_prepared(&admin, &spec).await
            } else {
                shadow::prepare(&admin, &spec).await
            };
            admin.close().await;
            result.map(drop)
        })
}
