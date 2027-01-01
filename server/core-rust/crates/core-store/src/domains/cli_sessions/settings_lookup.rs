//! Session-scoped authoritative permissions and effort lookups backed by the
//! partial indexes from migration 1043. Persisted values come solely from
//! succeeded `app.cli_agent_ops` rows in the current workspace and owning
//! device, never from untrusted device sync fields.
use super::*;

// Keep the same ordered probes for a single key, a full list and device
// upserts. Match migration 1043 using text only: args_json is legacy TEXT,
// so a malformed entry must not break index creation. The cheap prefilter
// includes escaped JSON keys. Only exact parsed fields are authoritative.
//
// Walk successful launches newest first. A missing key is a legitimate gap,
// '?' denotes unreadable arguments or an invalid mode. Stop at the first
// known mode; after damage only a restriction can be inherited. The ordered
// window needs just one row of lookahead to recognize the end of history.
// After 64 gaps use a 65th row to distinguish exhaustion from truncation.
macro_rules! permission_join {
    () => {
        r#"
LEFT JOIN LATERAL (
  SELECT CASE WHEN NOT damaged OR mode IN ('readonly','plan') THEN mode END AS raw_permissions,
         damaged
  FROM (
    SELECT ts,legacy_seq,mode,
           coalesce(bool_or(mode='?') OVER recent,false)
             OR (row_number() OVER recent=65 AND mode IS NULL) AS damaged,
           lead(1) OVER recent IS NULL AS at_end
    FROM (
      SELECT ts,legacy_seq,
             CASE WHEN jsonb_typeof(args)='object' AND NOT (args ? 'permissions') THEN NULL
                  WHEN args->>'permissions' IN ('auto','ask','full','readonly','edits','plan')
                    THEN args->>'permissions'
                  ELSE '?' END AS mode
      FROM (
        SELECT coalesce(o.finished_at,o.created_at) AS ts,o.legacy_seq,
               CASE WHEN pg_input_is_valid(o.args_json,'jsonb') THEN o.args_json::jsonb END AS args
        FROM app.cli_agent_ops o
        WHERE o.wid=app.current_wid() AND o.device_id=s.device_id AND o.session_key=s.key
          AND o.status='succeeded' AND o.session_key IS NOT NULL AND o.op IN ('start','continue')
        ORDER BY ts DESC,o.legacy_seq DESC
        LIMIT 65
      ) launches
    ) modes
    WINDOW recent AS (ORDER BY ts DESC,legacy_seq DESC ROWS UNBOUNDED PRECEDING)
  ) ranked
  WHERE mode <> '?' OR at_end
  ORDER BY ts DESC,legacy_seq DESC
  LIMIT 1
) p ON true
"#
    };
}

macro_rules! settings_joins {
    () => {
        concat!(permission_join!(), r#"
LEFT JOIN LATERAL (
  SELECT effort FROM (
    SELECT CASE WHEN pg_input_is_valid(o.args_json, 'jsonb') THEN
      CASE o.op WHEN 'send' THEN o.args_json::jsonb -> 'claudeSettings' ->> 'effort'
                ELSE o.args_json::jsonb ->> 'effort' END
    END AS effort
    FROM app.cli_agent_ops o
    WHERE o.wid=app.current_wid() AND o.device_id=s.device_id AND o.session_key=s.key
      AND o.status='succeeded' AND o.session_key IS NOT NULL AND o.op IN ('start','continue','send')
      AND (strpos(o.args_json, '"effort"')>0 OR strpos(o.args_json,chr(92)||'u')>0)
    ORDER BY coalesce(o.finished_at,o.created_at) DESC,o.legacy_seq DESC
    OFFSET 0
  ) ranked
  WHERE effort <> ''
  LIMIT 1
) e ON true
"#)
    };
}

macro_rules! session_columns {
    () => {
        "SELECT jsonb_strip_nulls(jsonb_build_object(
  'key', s.key,
  'deviceId', s.device_id,
  'engine', s.engine,
  'nativeId', s.native_id,
  'configDir', s.config_dir,
  'cwd', s.cwd,
  'title', s.title,
  'gitBranch', s.git_branch,
  'state', s.state,
  'waitingFor', s.waiting_for,
  'liveIn', s.live_in,
  'terminal', s.terminal,
  'model', s.model,
  'cliVersion', s.cli_version,
  'lastActivityAt', s.last_activity_at,
  'hidden', s.hidden = 1,
  'createdAt', coalesce(s.created_at, s.first_seen_at),
  'sortOrder', s.sort_order,
  'accountId', s.account_id,
  'repoRoot', s.repo_root,
  'permissions', CASE p.raw_permissions WHEN 'auto' THEN 'ask' ELSE p.raw_permissions END,
  'permissionsUnknown', CASE WHEN p.damaged AND p.raw_permissions IS NULL THEN true END,
  'effort', e.effort
))"
    };
}

pub(super) const SESSION_SETTINGS_QUERY: &str = concat!(
    "SELECT p.raw_permissions,coalesce(p.damaged,false),e.effort FROM (VALUES ($1::text,$2::text)) s(device_id,key)",
    settings_joins!()
);

const SESSION_PERMISSION_QUERY: &str = concat!(
    "SELECT p.raw_permissions,coalesce(p.damaged,false) FROM (VALUES ($1::text,$2::text)) s(device_id,key)",
    permission_join!()
);

pub(super) const SESSION_META_QUERY: &str = concat!(
    "SELECT s.engine,s.state,s.live_in,s.config_dir,p.raw_permissions,coalesce(p.damaged,false),e.effort FROM app.cli_agent_sessions s",
    settings_joins!(),
    "WHERE s.wid=app.current_wid() AND s.key=$1
       AND s.device_id=split_part(s.key,':',1) AND s.engine=split_part(s.key,':',2)"
);

pub(super) const LIST_ONE_QUERY: &str = concat!(
    session_columns!(),
    " FROM app.cli_agent_sessions s",
    settings_joins!(),
    "WHERE s.wid=app.current_wid() AND s.key=$1"
);

pub(super) const LIST_ALL_QUERY: &str = concat!(
    "WITH sessions AS (
  SELECT s.key, s.device_id, s.engine, s.native_id, s.config_dir, s.cwd,
         s.title, s.git_branch, s.state, s.waiting_for, s.live_in, s.terminal,
         s.model, s.cli_version, s.last_activity_at, s.hidden, s.created_at,
         s.first_seen_at, s.sort_order, s.account_id, s.repo_root
  FROM app.cli_agent_sessions s
  WHERE s.wid = app.current_wid()
  ORDER BY s.last_activity_at DESC, s.key
  LIMIT 5000
)\n",
    session_columns!(),
    " FROM sessions s",
    settings_joins!(),
    "ORDER BY s.last_activity_at DESC, s.key"
);

// Fetch only sessions whose persisted fields or successful settings changed.
// Visibility of this projection is exactly the same as LIST_ALL_QUERY.
const LIST_CHANGED_QUERY: &str = concat!(
    session_columns!(),
    " FROM app.cli_agent_sessions s",
    settings_joins!(),
    "WHERE s.wid=app.current_wid() AND s.key=ANY($1)"
);

pub(super) const VISIBLE_UPSERTS_QUERY: &str = concat!(
    "SELECT s.key,
  jsonb_strip_nulls(jsonb_build_object(
    'hidden', s.hidden = 1,
    'sortOrder', s.sort_order,
    'createdAt', coalesce(s.created_at, s.first_seen_at),
    'accountId', s.account_id,
    'permissions', CASE p.raw_permissions WHEN 'auto' THEN 'ask' ELSE p.raw_permissions END,
    'permissionsUnknown', CASE WHEN p.damaged AND p.raw_permissions IS NULL THEN true END,
    'effort', e.effort,
    'turn', coalesce(t.turn, 0)
  ))
FROM app.cli_agent_sessions s
LEFT JOIN app.cli_turn_end t
  ON t.wid = app.current_wid() AND t.session_key = s.key",
    settings_joins!(),
    "WHERE s.wid=app.current_wid() AND s.device_id=$1 AND s.key=ANY($2)"
);

pub(super) fn session_device_id(key: &str) -> Option<&str> {
    let (device, rest) = key.split_once(':')?;
    (!device.is_empty() && !rest.is_empty()).then_some(device)
}

pub(super) fn visible_upsert_keys(device: &str, frame: &Value) -> Result<Vec<String>> {
    let mut keys = list(frame, "upserts", 1000)?
        .iter()
        .map(|item| {
            Ok(format!(
                "{device}:{}:{}",
                field(item, "engine")?,
                field(item, "nativeId")?
            ))
        })
        .collect::<Result<Vec<_>>>()?;
    keys.sort_unstable();
    keys.dedup();
    Ok(keys)
}

fn permission(raw: Option<String>, damaged: bool) -> CliSessionPermission {
    match (raw.as_deref().and_then(normalize_permission_mode), damaged) {
        (Some(mode @ ("readonly" | "plan")), true) => CliSessionPermission::Recovered(mode.into()),
        (_, true) => CliSessionPermission::Unknown,
        (Some(mode), false) => CliSessionPermission::Recorded(mode.into()),
        (None, false) => CliSessionPermission::Unrecorded,
    }
}

impl<M> PgTx<M> {
    /// Account handoffs need only permissions. Do not traverse effort history
    /// for an automatic restart.
    pub(super) async fn cli_session_permission(
        &mut self,
        key: &str,
    ) -> Result<CliSessionPermission> {
        let (device, _) = session_key(key).ok_or(CoreError::Invalid)?;
        let (raw, damaged) = sqlx::query_as(SESSION_PERMISSION_QUERY)
            .bind(device)
            .bind(key)
            .fetch_one(self.connection())
            .await
            .map_err(db_error)?;
        Ok(permission(raw, damaged))
    }

    pub async fn cli_session_settings(&mut self, key: &str) -> Result<CliSessionSettings> {
        let Some(device) = session_device_id(key) else {
            return Ok(CliSessionSettings::default());
        };
        let (raw_permissions, damaged, effort): (Option<String>, bool, Option<String>) =
            sqlx::query_as(SESSION_SETTINGS_QUERY)
                .bind(device)
                .bind(key)
                .fetch_one(self.connection())
                .await
                .map_err(db_error)?;
        Ok(CliSessionSettings {
            permissions: permission(raw_permissions, damaged),
            effort,
        })
    }

    pub async fn cli_session_meta(&mut self, key: &str) -> Result<Option<CliSessionMeta>> {
        let row: Option<(
            String,
            String,
            Option<String>,
            String,
            Option<String>,
            bool,
            Option<String>,
        )> = sqlx::query_as(SESSION_META_QUERY)
            .bind(key)
            .fetch_optional(self.connection())
            .await
            .map_err(db_error)?;
        let Some((engine, state, live_in, config_dir, raw_permissions, damaged, effort)) = row
        else {
            return Ok(None);
        };
        Ok(Some(CliSessionMeta {
            engine,
            state,
            live_in,
            config_dir,
            permissions: permission(raw_permissions, damaged),
            effort,
        }))
    }

    pub async fn cli_list(&mut self, key: Option<&str>) -> Result<Vec<Value>> {
        match key {
            Some(key) => sqlx::query_scalar(LIST_ONE_QUERY)
                .bind(key)
                .fetch_all(self.connection())
                .await
                .map_err(db_error),
            None => sqlx::query_scalar(LIST_ALL_QUERY)
                .fetch_all(self.connection())
                .await
                .map_err(db_error),
        }
    }

    pub async fn cli_list_keys(&mut self, keys: &[String]) -> Result<Vec<Value>> {
        if keys.is_empty() {
            return Ok(vec![]);
        }
        sqlx::query_scalar(LIST_CHANGED_QUERY)
            .bind(keys)
            .fetch_all(self.connection())
            .await
            .map_err(db_error)
    }
}

impl crate::postgres::PgRead {
    /// Only for the list displayed by the HTTP and WebSocket clients. A send,
    /// handoff or permission decision still reads its own authoritative rows.
    pub async fn cli_display_sessions(&mut self) -> Result<Vec<Value>> {
        use std::{collections::HashMap, sync::Arc};
        let Some(view) = self.cli_cache_generation() else {
            return self.cli_list(None).await;
        };
        let rows = view
            .data
            .get_or_try_init(|| async {
                let Some(previous) = &view.previous else {
                    let all = self.cli_list(None).await?;
                    return Ok::<_, CoreError>(Arc::new(all.into_iter().map(Arc::new).collect()));
                };
                // Preserve PostgreSQL collation, exact LIMIT and replacement of
                // entries which fall off the last page after an update or deletion.
                let ordered: Vec<String> = sqlx::query_scalar(
                    "SELECT key FROM app.cli_agent_sessions WHERE wid=app.current_wid()
                 ORDER BY last_activity_at DESC,key LIMIT 5000",
                )
                .fetch_all(self.connection())
                .await
                .map_err(db_error)?;
                let mut by_key = HashMap::with_capacity(previous.len());
                for row in previous.iter() {
                    let key = row["key"].as_str().ok_or(CoreError::Internal)?;
                    if !view.dirty.contains(key) {
                        by_key.insert(key.to_owned(), row.clone());
                    }
                }
                let missing: Vec<_> = ordered
                    .iter()
                    .filter(|key| !by_key.contains_key(key.as_str()))
                    .cloned()
                    .collect();
                if !missing.is_empty() {
                    let changed: Vec<Value> = sqlx::query_scalar(LIST_CHANGED_QUERY)
                        .bind(missing)
                        .fetch_all(self.connection())
                        .await
                        .map_err(db_error)?;
                    for row in changed {
                        let key = row["key"].as_str().ok_or(CoreError::Internal)?.to_owned();
                        by_key.insert(key, Arc::new(row));
                    }
                }
                let rows: Result<Vec<_>> = ordered
                    .iter()
                    .map(|key| by_key.remove(key).ok_or(CoreError::Internal))
                    .collect();
                Ok(Arc::new(rows?))
            })
            .await?;
        Ok(rows.iter().map(|row| (**row).clone()).collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn session_device_id_extracts_owner_and_rejects_malformed_keys() {
        assert_eq!(session_device_id("d:pi:sample"), Some("d"));
        assert_eq!(session_device_id("dev-1:claude:abc=1"), Some("dev-1"));
        assert_eq!(session_device_id(""), None);
        assert_eq!(session_device_id("no-colon"), None);
        assert_eq!(session_device_id(":pi:sample"), None);
        assert_eq!(session_device_id("d:"), None);
    }

    #[test]
    fn visible_upsert_keys_dedups_and_validates() {
        let empty = visible_upsert_keys("d", &json!({"upserts": []})).unwrap();
        assert!(empty.is_empty());

        let deduped = visible_upsert_keys(
            "d",
            &json!({
                "upserts": [
                    {"engine": "claude", "nativeId": "b"},
                    {"engine": "pi", "nativeId": "a"},
                    {"engine": "claude", "nativeId": "b"}
                ]
            }),
        )
        .unwrap();
        assert_eq!(deduped, vec!["d:claude:b", "d:pi:a"]);

        assert!(visible_upsert_keys("d", &json!({})).is_err());
        assert!(visible_upsert_keys("d", &json!({"upserts": [{"engine": "claude"}]})).is_err());
        let too_many = vec![json!({"engine": "pi", "nativeId": "x"}); 1001];
        assert!(visible_upsert_keys("d", &json!({"upserts": too_many})).is_err());
    }
}
