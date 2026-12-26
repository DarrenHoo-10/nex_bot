//! Local smoke setup only. The actual W/G lease is taken by supervise_with
//! after admission. This probe is READ ONLY and cannot claim a workspace.
use core_domain::{CoreError, Result, domains::identity::Key};
use core_store::postgres::{Permit, PgStore};
use sqlx::{PgPool, postgres::PgPoolOptions};
use std::{
    io::Read,
    net::{IpAddr, SocketAddr},
    path::Path,
    time::Duration,
};
use uuid::Uuid;
use zeroize::Zeroizing;

pub fn endpoint(addr: SocketAddr) -> bool {
    addr.ip().is_loopback() && addr.port() != 0
}

#[cfg(unix)]
pub fn private_address(variable: &str, peers: &[Option<&Path>]) -> Result<()> {
    use std::os::unix::fs::{FileTypeExt, MetadataExt};
    let local = std::env::var_os(variable).map(std::path::PathBuf::from);
    let mut paths = std::collections::HashSet::new();
    for path in peers.iter().copied().flatten().chain(local.as_deref()) {
        let parent = path
            .parent()
            .filter(|dir| dir.is_absolute())
            .ok_or(CoreError::Invalid)?;
        let metadata = parent.symlink_metadata().map_err(|_| CoreError::Invalid)?;
        if !metadata.is_dir()
            || metadata.mode() & 0o027 != 0
            || !paths.insert((
                metadata.dev(),
                metadata.ino(),
                path.file_name().ok_or(CoreError::Invalid)?,
            ))
        {
            return Err(CoreError::Invalid);
        }
        match path.symlink_metadata() {
            Ok(meta) if meta.file_type().is_socket() => {}
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
            _ => return Err(CoreError::Invalid),
        }
    }
    Ok(())
}

pub fn origin(value: &str) -> bool {
    reqwest::Url::parse(value).is_ok_and(|url| {
        matches!(url.scheme(), "http" | "https")
            && url.origin().ascii_serialization() == value
            && url.port_or_known_default().is_some_and(|port| port != 0)
            && url.host_str().is_some_and(loopback)
    })
}

fn loopback(host: &str) -> bool {
    host.trim_matches(['[', ']'])
        .parse::<IpAddr>()
        .is_ok_and(|ip| ip.is_loopback())
}

fn test_name(name: &str) -> bool {
    (name.starts_with("test_") || name.ends_with("_test"))
        && name.len() > 5
        && name.len() <= 63
        && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
}

fn validate_url(raw: &str, pg_env: bool) -> Result<()> {
    let url = reqwest::Url::parse(raw).map_err(|_| CoreError::Invalid)?;
    let name = url.path().strip_prefix('/').ok_or(CoreError::Invalid)?;
    if pg_env
        || !matches!(url.scheme(), "postgres" | "postgresql")
        || !url.host_str().is_some_and(loopback)
        || url.port() == Some(0)
        || url.query().is_some()
        || url.fragment().is_some()
        || raw.chars().any(|c| c.is_control() || c == '\\')
        || !raw.ends_with(url.path())
        || !test_name(name)
    {
        return Err(CoreError::Invalid);
    }
    Ok(())
}

#[derive(Clone, Copy)]
pub enum Process {
    Edge(SocketAddr),
    Workspace,
}

async fn check_role(pool: &PgPool, wid: Uuid, process: Process) -> Result<()> {
    let mut tx = pool.begin().await.map_err(|_| CoreError::Busy)?;
    sqlx::query("SET TRANSACTION READ ONLY")
        .execute(&mut *tx)
        .await
        .map_err(|_| CoreError::Internal)?;
    let role = match process {
        Process::Edge(_) => "edge",
        Process::Workspace => "runtime",
    };
    let allowed: bool = sqlx::query_scalar("SELECT control.allowed($1,ARRAY[$2::text])")
        .bind(wid)
        .bind(role)
        .fetch_one(&mut *tx)
        .await
        .map_err(|_| CoreError::Forbidden)?;
    if !allowed {
        return Err(CoreError::Forbidden);
    }
    sqlx::query("SELECT set_config('app.wid',$1,true)")
        .bind(wid.to_string())
        .execute(&mut *tx)
        .await
        .map_err(|_| CoreError::Internal)?;
    let valid=match process {
        Process::Edge(issuer)=>sqlx::query_scalar::<_,bool>(
            "SELECT EXISTS(SELECT FROM control.identity_provider WHERE wid=$1 AND id=1 AND base_url=$2)"
        ).bind(wid).bind(format!("http://{issuer}")).fetch_one(&mut *tx).await,
        Process::Workspace=>sqlx::query_scalar::<_,bool>(
            "SELECT EXISTS(SELECT FROM app.sync_head WHERE wid=$1)"
        ).bind(wid).fetch_one(&mut *tx).await,
    };
    if !valid.map_err(|_| CoreError::Invalid)? {
        return Err(CoreError::Invalid);
    }
    tx.rollback().await.map_err(|_| CoreError::Internal)
}

pub async fn connect(variable: &'static str, permit: Permit, process: Process) -> Result<PgStore> {
    let raw = Zeroizing::new(std::env::var(variable).map_err(|_| CoreError::Invalid)?);
    let pg_env = std::env::vars_os().any(|(name, _)| {
        name.to_string_lossy()
            .to_ascii_uppercase()
            .starts_with("PG")
    });
    validate_url(&raw, pg_env)?;
    let pool = PgPoolOptions::new()
        .max_connections(1)
        .acquire_timeout(Duration::from_secs(2))
        .connect(&raw)
        .await
        .map_err(|_| CoreError::Busy)?;
    check_role(&pool, permit.wid, process).await?;
    pool.close().await;
    PgStore::connect(
        &raw,
        match process {
            Process::Edge(_) => 6,
            Process::Workspace => 8,
        },
        permit,
    )
    .await
}

/// Open once and check the exact file descriptor supplying both uses.
pub fn key(path: &Path) -> Result<(Key, Zeroizing<[u8; 32]>)> {
    let mut options = std::fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        options.custom_flags(0x00200000); // FILE_FLAG_OPEN_REPARSE_POINT
    }
    let mut f = options.open(path).map_err(|_| CoreError::Invalid)?;
    let meta = f.metadata().map_err(|_| CoreError::Invalid)?;
    if !meta.is_file() || meta.is_symlink() || meta.len() != 32 {
        return Err(CoreError::Invalid);
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if meta.permissions().mode() & 0o077 != 0 {
            return Err(CoreError::Invalid);
        }
    }
    let mut bytes = Zeroizing::new([0u8; 32]);
    f.read_exact(&mut *bytes).map_err(|_| CoreError::Invalid)?;
    Ok((Key::new(&*bytes)?, bytes))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn reject_ambiguous_test_inputs() {
        assert!(origin("http://127.0.0.1:8800") && origin("https://[::1]"));
        for s in [
            "http://localhost",
            "https://example.org",
            "http://127.0.0.1:0",
            "http://127.0.0.1/path",
            "http://x@127.0.0.1",
        ] {
            assert!(!origin(s), "{s}");
        }
        for s in [
            "postgres://127.0.0.1/test_core",
            "postgresql://[::1]:5432/core_test",
        ] {
            assert!(validate_url(s, false).is_ok());
            assert!(validate_url(s, true).is_err());
        }
        for s in [
            "127.0.0.1/latest",
            "127.0.0.1/contest",
            "127.0.0.1/attest",
            "localhost/test_core",
            "127.0.0.1/test_core#fragment",
            "127.0.0.1/test_core?host=remote",
            "[::1]:0/core_test",
            "192.0.2.1/test_core",
            "127.0.0.1/test_core%2fother",
            "127.0.0.1/test_core/more",
        ] {
            assert!(
                validate_url(&format!("postgres://{s}"), false).is_err(),
                "{s}"
            );
        }
    }

    #[test]
    fn start_rejects_external_addresses_and_unsafe_overrides() {
        // A child process avoids modifying global environment in async tests.
        const MODE: &str = "CORE_TEST_ADMISSION_CASE";
        if let Ok(mode) = std::env::var(MODE) {
            let rt = tokio::runtime::Runtime::new().unwrap();
            let err = rt.block_on(super::super::start()).unwrap_err();
            assert_eq!(
                err.to_string(),
                "invalid workspace startup configuration",
                "{mode}"
            );
            return;
        }
        let config = std::env::temp_dir().join(format!("workspace-{}.json", Uuid::new_v4()));
        let settings = serde_json::json!({
            "wid":Uuid::new_v4(),"cut_id":Uuid::new_v4(),"cut_epoch":1,
            "core_id":"public","workspace_core_id":"personal","origin":"http://127.0.0.1:8800",
            "incoming":"missing","outgoing":"missing","bridge":"missing","workspace_key":"missing","protection":"missing",
            "edge_internal":"127.0.0.1:8802"
        });
        std::fs::write(&config, settings.to_string()).unwrap();
        for addr in ["0.0.0.0:8888", "127.0.0.1:0", "127.0.0.1:8802"] {
            let result=std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact","compose::admission::tests::start_rejects_external_addresses_and_unsafe_overrides"])
                .env(MODE,addr).env("CORE_SERVICE_CONFIG",&config)
                .env("CORE_SERVICE_ADDR",addr).env_remove("CORE_SERVICE_TEST_DATABASE_URL")
                .output().unwrap();
            assert!(result.status.success());
        }
        std::fs::remove_file(config).unwrap();
    }

    #[tokio::test]
    async fn swapped_roles_leave_leases_and_delivery_state_untouched() {
        use core_store::postgres::fixture::isolated;
        isolated(|db| async move {
            let store=db.store().await;
            let (ctx,_) = core_store::test_support::workspace(db.wid,1);
            let f=ctx.claim(&store,&core_store::postgres::fixture::call()).await.unwrap();
            db.seed(&store,&ctx,&f,"INSERT INTO app.sync_head(wid) VALUES(app.current_wid());
              INSERT INTO app.outbox(wid,effect_key,kind,payload_ref,state,due_at,claim_epoch,attempt_id,claim_until,attempts)
              VALUES(app.current_wid(),'fixture','probe','local','sending',now(),1,gen_random_uuid(),now(),1)").await;
            db.phase("RUST_ACTIVE").await;
            let before=||sqlx::query_scalar::<_,serde_json::Value>(
                "SELECT jsonb_build_array((SELECT jsonb_agg(a ORDER BY a.wid) FROM control.authority a),
                    (SELECT jsonb_agg(h) FROM app.sync_head h), (SELECT jsonb_agg(o) FROM app.outbox o))"
            ).fetch_one(&db.admin);
            let saved=before().await.unwrap();
            let edge=Process::Edge(SocketAddr::from(([127,0,0,1],8810)));
            for (pool,role) in [(&db.runtime,edge),(&db.edge,Process::Workspace),(&db.shadow,Process::Workspace)] {
                assert!(matches!(check_role(pool,db.wid,role).await,Err(CoreError::Forbidden)));
            }
            assert!(check_role(&db.edge,db.wid,edge).await.is_err());
            check_role(&db.runtime,db.wid,Process::Workspace).await.unwrap();
            assert_eq!(before().await.unwrap(),saved);
        }).await;
    }
}
