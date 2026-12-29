//! The template selects an app. The stopped primary, not the selection,
//! determines whether it may be handed over and which bot can receive it.
use super::*;

#[derive(Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct Source {
    cut: Uuid,
    epoch: u64,
    release: String,
    snapshot: String,
    disconnected: i64,
    app: String,
    target: Option<Target>,
}
#[derive(Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct Target {
    bot: String,
    open_id: String,
}

fn source(db: &rusqlite::Connection, app: &str) -> Result<Option<Target>> {
    let mut query=db.prepare("SELECT c.enabled,a.connection,a.bot_id,a.bot_open_id,r.bot_id,
        length(a.app_secret)>0, b.status, x.bot_id IS NOT NULL
        FROM personal_feishu_apps a
        JOIN personal_connectors c ON c.id=a.connector_id AND c.workspace_id='personal'
            AND c.owner_user_id='local-owner' AND c.kind='feishu'
        JOIN bots b ON b.id=a.bot_id AND b.workspace_id=c.workspace_id AND b.owner_user_id=c.owner_user_id
        LEFT JOIN agent_roles r ON r.workspace_id=c.workspace_id AND r.owner_user_id=c.owner_user_id
            AND r.role='finance_assistant'
        LEFT JOIN external_bots x ON x.bot_id=b.id
        WHERE a.app_id=?1 AND length(a.connector_id)>0").map_err(|_|Failure::Isolation)?;
    let mut rows = query
        .query_map([app], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, Option<String>>(3)?,
                r.get::<_, Option<String>>(4)?,
                r.get::<_, bool>(5)?,
                r.get::<_, String>(6)?,
                r.get::<_, bool>(7)?,
            ))
        })
        .map_err(|_| Failure::Isolation)?;
    let (enabled, connection, bot, open_id, finance, credential, status, external) = rows
        .next()
        .ok_or(Failure::Isolation)?
        .map_err(|_| Failure::Isolation)?;
    if rows.next().is_some() || !matches!(enabled, 0 | 1) {
        return Err(Failure::Isolation);
    }
    if enabled == 0 || connection == "disabled" {
        return Ok(None);
    }
    if finance.as_ref() != Some(&bot)
        || bot.trim().is_empty()
        || status != "active"
        || external
        || !credential
    {
        return Err(Failure::Isolation);
    }
    let open_id = open_id
        .filter(|v| !v.is_empty() && v.trim() == v && !v.chars().any(char::is_control))
        .ok_or(Failure::Isolation)?;
    Ok(Some(Target { bot, open_id }))
}

pub(super) fn verify(dir: &Path, s: &State, file: &Path, selected: Option<&str>) -> Result<()> {
    let Some(app) = selected else {
        return Ok(());
    };
    if app.trim() != app
        || app.is_empty()
        || s.prepared_accounts.is_none()
        || s.rollback_id.is_some()
        || !matches!(s.next, Step::Snapshot | Step::StartPublic)
    {
        return Err(Failure::Stale);
    }
    // directory_at is written only on the transition after StopNode's
    // verified no-process, no-listener, closed-file and disabled-job evidence.
    let value = Source {
        cut: s.cut_id,
        epoch: s.cut_epoch,
        release: s.release.clone(),
        snapshot: s.primary.clone().ok_or(Failure::Stale)?,
        disconnected: s.directory_at()?,
        app: app.into(),
        target: source(&node_db::immutable(file)?, app)?,
    };
    let path = dir.join("feishu-source.json");
    if s.next == Step::Snapshot && !files::armed(&path)? {
        files::save(&path, &value)?;
    }
    let prior: Source = files::json(&path)?;
    if prior != value {
        return Err(Failure::Stale);
    }
    Ok(())
}

pub(crate) fn bind(root: &Path, s: &State, edge: bool, template: &mut Value) -> Result<()> {
    if template.get("shared_feishu").is_some() {
        return Err(Failure::InvalidConfig);
    }
    let Some(selected) = template.get("shared_feishu_app_id") else {
        return Err(Failure::InvalidConfig);
    };
    if selected.is_null() {
        return Ok(());
    }
    let app = selected
        .as_str()
        .filter(|app| !app.is_empty())
        .ok_or(Failure::InvalidConfig)?;
    let source: Source = files::json(&root.join(s.cut_id.to_string()).join("feishu-source.json"))?;
    if (source.cut, source.epoch) != (s.cut_id, s.cut_epoch)
        || source.release != s.release
        || s.primary.as_ref() != Some(&source.snapshot)
        || source.disconnected != s.directory_at()?
        || app != source.app
    {
        return Err(Failure::Stale);
    }
    if let Some(target) = source.target {
        // Legacy inbound deduplication keys have no event clock. Do not
        // infer order from SQLite rowids or advertise catch-up as complete.
        template["shared_feishu"] = if edge {
            json!({"app":app,"disconnected":source.disconnected,"last_key":null,"catchup":"unconfirmed"})
        } else {
            json!({"app":app,"bot":target.bot,"open_id":target.open_id})
        };
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_enabled_native_finance_owner_and_bot_open_id_can_be_handed_to_workspace() {
        let c = rusqlite::Connection::open_in_memory().unwrap();
        c.execute_batch("CREATE TABLE personal_feishu_apps(connector_id,app_id,bot_id,bot_open_id,owner_open_id,app_secret,connection);
        CREATE TABLE bots(id,workspace_id,owner_user_id,status);
        CREATE TABLE personal_connectors(id,workspace_id,owner_user_id,kind,enabled);
        CREATE TABLE agent_roles(workspace_id,owner_user_id,role,bot_id);
        CREATE TABLE external_bots(bot_id);
        INSERT INTO personal_feishu_apps VALUES('c','a','b','bot','owner','fixture','idle');
        INSERT INTO bots VALUES('b','personal','local-owner','active');
        INSERT INTO personal_connectors VALUES('c','personal','local-owner','feishu',1);
        INSERT INTO agent_roles VALUES('personal','local-owner','finance_assistant','b');").unwrap();
        assert_eq!(source(&c, "a").unwrap().unwrap().open_id, "bot");
        assert!(source(&c, "missing").is_err());
        for sql in [
            "UPDATE agent_roles SET bot_id='other'",
            "DELETE FROM agent_roles",
            "UPDATE personal_feishu_apps SET bot_open_id=NULL",
            "UPDATE personal_feishu_apps SET app_secret=''",
            "UPDATE personal_connectors SET owner_user_id='other'",
            "UPDATE bots SET status='deleted'",
            "INSERT INTO external_bots VALUES('b')",
        ] {
            c.execute_batch("SAVEPOINT scenario").unwrap();
            c.execute_batch(sql).unwrap();
            assert!(source(&c, "a").is_err());
            c.execute_batch("ROLLBACK TO scenario; RELEASE scenario")
                .unwrap();
        }
        c.execute_batch("UPDATE personal_connectors SET enabled=0")
            .unwrap();
        assert!(source(&c, "a").unwrap().is_none());
    }

    #[test]
    fn selection_alone_never_supplies_handoff_and_retries_use_the_verified_stop_time() {
        let tmp = files::Temporary::dir(&std::env::temp_dir()).unwrap();
        let root = tmp.path();
        let mut s = State::new(Uuid::new_v4(), Uuid::new_v4(), digest(b"release"), 1).unwrap();
        let dir = files::generation(root, &s).unwrap();
        s.stopped_ms = Some(now() - 5000);
        s.directory_frozen_ms = Some(now() - 3000);
        s.primary = Some(digest(b"snapshot"));
        let mut edge = json!({"shared_feishu_app_id":"a"});
        let mut work = edge.clone();
        assert!(bind(root, &s, true, &mut edge).is_err());
        let record = Source {
            cut: s.cut_id,
            epoch: s.cut_epoch,
            release: s.release.clone(),
            snapshot: s.primary.clone().unwrap(),
            disconnected: s.directory_at().unwrap(),
            app: "a".into(),
            target: Some(Target {
                bot: "b".into(),
                open_id: "robot".into(),
            }),
        };
        files::save(&dir.join("feishu-source.json"), &record).unwrap();
        bind(root, &s, true, &mut edge).unwrap();
        bind(root, &s, false, &mut work).unwrap();
        assert_eq!(
            edge["shared_feishu"],
            json!({"app":"a","disconnected":s.directory_frozen_ms,"last_key":null,"catchup":"unconfirmed"})
        );
        assert_eq!(
            work["shared_feishu"],
            json!({"app":"a","open_id":"robot","bot":"b"})
        );
        assert!(bind(root, &s, true, &mut edge).is_err());
        s.directory_frozen_ms = s.stopped_ms;
        assert!(bind(root, &s, true, &mut json!({"shared_feishu_app_id":"a"})).is_err());
    }
}
