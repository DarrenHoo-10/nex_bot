//! Delegate publication and retention to export-return. This layer checks
//! the pinned selection and passes the encrypted input to the offline reader.
use super::*;
use std::fs;

fn export_dir(root: &Path, s: &State) -> PathBuf {
    root.join(format!("{}-{}", s.cut_id, s.cut_epoch))
}
fn selection(root: &Path, s: &State, item: &Supplement) -> Result<PathBuf> {
    item.check(s)?;
    let dir = export_dir(root, s);
    files::private(root, true).map_err(|_| Failure::ProtectionUnavailable)?;
    files::private(&dir, true).map_err(|_| Failure::ProtectionUnavailable)?;
    let path = dir.join(format!("{}-{}.enc", item.captured_ms, item.sha256));
    if files::hash(&path).map_err(|_| Failure::ProtectionUnavailable)? != item.sha256 {
        return Err(Failure::ProtectionUnavailable);
    }
    Ok(path)
}
fn latest(root: &Path, s: &State) -> Result<Supplement> {
    let item: Supplement = files::json(&export_dir(root, s).join("latest.json"))
        .map_err(|_| Failure::ProtectionUnavailable)?;
    selection(root, s, &item)?;
    Ok(item)
}

fn check_locations(root: &Path, pg_data: &Path, key: &Path) -> Result<()> {
    files::private(root, true)?;
    files::private(pg_data, true)?;
    let canon = |p: &Path| fs::canonicalize(p).map_err(|_| Failure::Permission);
    let db = canon(pg_data)?;
    let root = canon(root)?;
    let key = canon(key)?;
    if root.starts_with(&db)
        || db.starts_with(&root)
        || key.starts_with(&db)
        || key.starts_with(&root)
    {
        return Err(Failure::Permission);
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if root.metadata().map_err(|_| Failure::Permission)?.mode() & 0o7777 != 0o700 {
            return Err(Failure::Permission);
        }
    }
    Ok(())
}
async fn reader(pool: &sqlx::PgPool) -> Result<()> {
    let allowed:bool=sqlx::query_scalar(
        "SELECT rolbypassrls AND NOT (rolsuper OR rolcreatedb OR rolcreaterole OR rolreplication)
          AND has_schema_privilege('app','USAGE') AND has_schema_privilege('control','USAGE')
          AND NOT EXISTS(SELECT FROM pg_catalog.pg_class c JOIN pg_catalog.pg_namespace n ON c.relnamespace=n.oid
           WHERE n.nspname IN ('control','app') AND c.relkind IN ('r','p','v','f')
           AND (has_table_privilege(c.oid,'INSERT,UPDATE,DELETE,TRUNCATE,TRIGGER') OR has_any_column_privilege(c.oid,'INSERT,UPDATE')))
          AND NOT EXISTS(SELECT FROM unnest(ARRAY['control.authority','control.principal','control.import_batch',
          'control.identity','control.route','control.legacy_session','control.revocation','control.protection_commit',
          'app.protection_commit','app.sync_head','app.device_dispatch','app.tool_calls']) t(name)
          WHERE NOT has_table_privilege(t.name,'SELECT')) FROM pg_catalog.pg_roles WHERE rolname=current_user")
          .fetch_one(pool).await.map_err(postgres::pg)?;
    if !allowed {
        return Err(Failure::Permission);
    }
    Ok(())
}

impl Session<'_> {
    fn reader_cluster(&self) -> Result<postgres::Cluster> {
        let mut cluster = self.site.postgres.source.clone();
        if self.ops.export_role == cluster.role
            || self.ops.export_role == self.site.postgres.backup_role
        {
            return Err(Failure::Permission);
        }
        cluster.role.clone_from(&self.ops.export_role);
        Ok(cluster)
    }
    pub(super) fn export_preflight(&self) -> Result<()> {
        self.ops.exporter.verify()?;
        check_locations(
            &self.ops.export_directory,
            &self.ops.pg_data,
            &self.ops.export_key,
        )?;
        let cluster = self.reader_cluster()?;
        postgres::run(async { reader(&cluster.pool().await?).await })
    }
    fn scope(&self) -> Value {
        let s = &self.req.state;
        json!({"cut_id":s.cut_id,"cut_epoch":s.cut_epoch,"edge":s.edge,"wid":s.wid})
    }
    pub(super) fn export(&self, periodic: bool) -> Result<Supplement> {
        let s = &self.req.state;
        self.current(periodic)?;
        check_locations(
            &self.ops.export_directory,
            &self.ops.pg_data,
            &self.ops.export_key,
        )?;
        let config = json!({"scope":self.scope(),"cluster":self.reader_cluster()?,
            "directory":self.ops.export_directory,"key_file":self.ops.export_key});
        let dir = files::Temporary::dir(&self.dir)?;
        let path = dir.path().join("export.json");
        files::save(&path, &config)?;
        let result = self
            .ops
            .exporter
            .raw("export-return", Some(&path), &Value::Null, 4096)?;
        let item: Supplement =
            serde_json::from_slice(&result).map_err(|_| Failure::ProtectionUnavailable)?;
        self.current(periodic)?;
        if item != latest(&self.ops.export_directory, s)? {
            return Err(Failure::Stale);
        }
        Ok(item)
    }
    pub(super) fn supplement(&self) -> Result<Supplement> {
        let s = &self.req.state;
        let path = self.candidate()?.join("verified/selection.json");
        if path.try_exists().map_err(|_| Failure::Disk)? {
            // The cleaner may have published its result before losing its reply.
            let item: Supplement = files::json(&path)?;
            selection(&self.ops.export_directory, s, &item)?;
            return Ok(item);
        }
        if s.pg_offline {
            latest(&self.ops.export_directory, s)
        } else {
            self.export(false)
        }
    }
    pub(super) fn attach_selection(&self, ctx: &mut Value) -> Result<()> {
        let s = &self.req.state;
        if s.emergency && s.pg_offline {
            ctx["supplement"] = Value::Null;
            return Ok(());
        }
        let item = s
            .supplement
            .as_ref()
            .ok_or(Failure::ProtectionUnavailable)?;
        let ciphertext = selection(&self.ops.export_directory, s, item)?;
        // The offline reader calls import::return_export::load on this exact
        // generation to verify the envelope, both scopes and the table checks.
        ctx["supplement"] = json!(ciphertext);
        ctx["export"] = json!({"scope":self.scope(),"directory":self.ops.export_directory,
            "key_file":self.ops.export_key,"meta":item});
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn offline_reads_the_indexed_generation_and_never_falls_back() {
        let root = files::Temporary::dir(&std::env::temp_dir()).unwrap();
        let mut s = State::new(Uuid::new_v4(), Uuid::new_v4(), digest(b"release"), 1).unwrap();
        s.pg_offline = true;
        s.started = now() - 1_000_000;
        let dir = export_dir(root.path(), &s);
        files::directory(&dir).unwrap();
        let mut item = Supplement {
            cut_id: s.cut_id,
            cut_epoch: s.cut_epoch,
            captured_ms: now(),
            sha256: digest(b"sealed"),
        };
        let path = dir.join(format!("{}-{}.enc", item.captured_ms, item.sha256));
        files::create(&path).unwrap();
        fs::write(&path, b"sealed").unwrap();
        let index = dir.join("latest.json");
        files::save(&index, &item).unwrap();
        assert_eq!(latest(root.path(), &s).unwrap(), item);
        fs::write(&path, b"changed").unwrap();
        assert_eq!(latest(root.path(), &s), Err(Failure::ProtectionUnavailable));
        fs::write(&path, b"sealed").unwrap();
        let pinned = item.clone();
        item.captured_ms = now() - 900_001;
        files::save(&index, &item).unwrap();
        assert_eq!(latest(root.path(), &s), Err(Failure::ProtectionUnavailable));
        assert_eq!(selection(root.path(), &s, &pinned).unwrap(), path);
        s.cut_epoch += 1;
        assert!(selection(root.path(), &s, &pinned).is_err());
    }
    #[test]
    fn export_directory_and_key_must_survive_loss_of_the_pg_directory() {
        let parent = files::Temporary::dir(&std::env::temp_dir()).unwrap();
        let root = parent.path().join("exports");
        let pg = parent.path().join("pg");
        let key = parent.path().join("key");
        files::directory(&root).unwrap();
        files::directory(&pg).unwrap();
        files::create(&key).unwrap();
        check_locations(&root, &pg, &key).unwrap();
        let nested = pg.join("exports");
        files::directory(&nested).unwrap();
        assert!(check_locations(&nested, &pg, &key).is_err());
        files::create(&root.join("key")).unwrap();
        assert!(check_locations(&root, &pg, &root.join("key")).is_err());
    }
    #[tokio::test]
    async fn export_reader_needs_cross_scope_read_only_grants() {
        core_store::postgres::fixture::isolated(|db| async move {
            use sqlx::Executor;
            use sqlx::postgres::{PgConnectOptions, PgPoolOptions};
            assert_eq!(reader(&db.admin).await, Err(Failure::Permission));
            let login = format!("read_export_{}", Uuid::new_v4().simple());
            let pass = Uuid::new_v4().simple().to_string();
            let options = db.admin.connect_options();
            let database = options.get_database().unwrap();
            db.admin
                .execute(
                    format!(
                        "CREATE ROLE {login} LOGIN BYPASSRLS PASSWORD '{pass}';
              GRANT CONNECT ON DATABASE \"{database}\" TO {login};
              GRANT USAGE ON SCHEMA app,control TO {login};
              GRANT SELECT ON ALL TABLES IN SCHEMA app,control TO {login}"
                    )
                    .as_str(),
                )
                .await
                .unwrap();
            let read = PgPoolOptions::new()
                .max_connections(1)
                .connect_with(
                    PgConnectOptions::new()
                        .host(options.get_host())
                        .port(options.get_port())
                        .database(database)
                        .username(&login)
                        .password(&pass),
                )
                .await
                .unwrap();
            let valid = reader(&read).await;
            db.admin
                .execute(format!("GRANT UPDATE ON app.tasks TO {login}").as_str())
                .await
                .unwrap();
            let writable = reader(&read).await;
            read.close().await;
            db.admin
                .execute(format!("DROP OWNED BY {login};DROP ROLE {login}").as_str())
                .await
                .unwrap();
            assert_eq!(valid, Ok(()));
            assert_eq!(writable, Err(Failure::Permission));
        })
        .await;
    }
}
