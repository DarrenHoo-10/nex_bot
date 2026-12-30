use crate::{
    ReadTx,
    postgres::{
        PgRead, PgTx, PgWrite,
        capacity::{Budget, CapacityResult, retry_capacity},
        db_error,
    },
};
use core_domain::{
    CoreError, Result,
    domains::vault::{self, Values, VaultKey, error, fields, string, version},
};
use serde_json::{Value, json};
use std::sync::Arc;
use uuid::Uuid;
pub mod nex;
mod requests;
mod wake;

pub const LIVE_MISSING: &str = "密钥不存在或已删除";
pub const VAULT_MASK_TOPIC: &str = "vault.mask";
const CHANGED: &str = "密钥版本已变化，请重新查询";
const SUMMARY: &str =
    "SELECT jsonb_build_object('id',id,'scene',scene,'form',form_json,'createdBy',created_by,
    'version',version,'createdAt',created_at,'updatedAt',updated_at,'lastUsedAt',last_used_at,
    'deletedAt',deleted_at) FROM app.vault_items WHERE wid=$1";

impl<M: Send> PgTx<M> {
    pub async fn vault_list(&mut self, query: &str) -> Result<Value> {
        let q = query.trim().to_lowercase();
        let rows:Vec<Value>=sqlx::query_scalar(&format!("{SUMMARY} ORDER BY deleted_at DESC,coalesce(last_used_at,updated_at) DESC,updated_at DESC,id"))
        .bind(self.context().wid()).fetch_all(self.connection()).await.map_err(db_error)?;
        let mut items = vec![];
        let mut deleted = vec![];
        let matches = |v: &Value| v.as_str().is_some_and(|s| s.to_lowercase().contains(&q));
        for row in rows {
            if !row["deletedAt"].is_null() {
                deleted.push(row)
            } else if q.is_empty()
                || matches(&row["scene"])
                || fields(&row["form"])?
                    .iter()
                    .any(|f| matches(&f["key"]) || matches(&f["label"]))
            {
                items.push(row)
            }
        }
        Ok(json!({"items":items,"deleted":deleted}))
    }
    pub async fn vault_item(&mut self, id: &str, live: bool) -> Result<Value> {
        let id = vault::item_id(id)?;
        sqlx::query_scalar(&format!(
            "{SUMMARY} AND id=$2 AND (NOT $3 OR deleted_at IS NULL)"
        ))
        .bind(self.context().wid())
        .bind(id)
        .bind(live)
        .fetch_optional(self.connection())
        .await
        .map_err(db_error)?
        .ok_or_else(|| {
            error(
                404,
                if live {
                    LIVE_MISSING
                } else {
                    "密钥不存在"
                },
            )
        })
    }
    pub async fn vault_detail(&mut self, id: &str) -> Result<Value> {
        let id = vault::item_id(id)?;
        let mut item = self.vault_item(id, false).await?;
        let rows:Vec<Value>=sqlx::query_scalar("SELECT jsonb_build_object('id',id,'itemId',item_id,'actor',actor,'action',action,
            'toolCallId',tool_call_id,'sink',sink,'channel',channel,'createdAt',created_at)
            FROM app.vault_events WHERE wid=$1 AND item_id=$2 ORDER BY created_at DESC,legacy_seq DESC,id DESC LIMIT 20")
            .bind(self.context().wid()).bind(id).fetch_all(self.connection()).await.map_err(db_error)?;
        item["events"] = Value::Array(rows);
        Ok(item)
    }
    async fn vault_open(&mut self, key: &VaultKey, id: &str) -> Result<Values> {
        let cipher: String = sqlx::query_scalar(
            "SELECT ciphertext FROM app.secrets WHERE wid=$1 AND id='vault:'||$2",
        )
        .bind(self.context().wid())
        .bind(id)
        .fetch_optional(self.connection())
        .await
        .map_err(db_error)?
        .ok_or_else(|| error(500, "密钥密文缺失"))?;
        key.open(id, &cipher)
    }
    /// Only public metadata is returned when rendering approval cards.
    pub async fn vault_describe_ref(
        &mut self,
        id: &str,
        field: &str,
    ) -> Result<(String, String, i64)> {
        let item = self.vault_item(id, false).await?;
        if !item["deletedAt"].is_null() {
            return Err(error(400, "密钥已删除"));
        }
        let f = fields(&item["form"])?
            .iter()
            .find(|f| f["key"] == field)
            .ok_or_else(|| error(400, "密钥字段不存在"))?;
        Ok((
            string(&item, "scene")?.to_owned(),
            string(f, "label")?.to_owned(),
            version(&item["version"])?,
        ))
    }
    pub async fn vault_url_origins(&mut self, key: &VaultKey, id: &str) -> Result<Vec<String>> {
        let id = vault::item_id(id)?;
        let item = self.vault_item(id, true).await?;
        let urls = fields(&item["form"])?.iter().filter(|f| f["type"] == "url");
        let mut origins = Vec::new();
        let mut values = None;
        for field in urls {
            if values.is_none() {
                values = Some(self.vault_open(key, id).await?)
            }
            let field = string(field, "key")?;
            if let Some(origin) = values.as_ref().and_then(|v| v.url_origin(field))
                && !origins.contains(&origin)
            {
                origins.push(origin)
            }
        }
        Ok(origins)
    }
    pub async fn vault_redact(&mut self, key: &VaultKey, text: &str) -> Result<String> {
        Ok(self.vault_mask_snapshot(key).await?.1.redact(text))
    }
    pub async fn vault_masks(&mut self, key: &VaultKey) -> Result<vault::Masks> {
        Ok(Arc::unwrap_or_clone(self.vault_mask_snapshot(key).await?.1))
    }
    /// Missing means the complete baseline vault, including imported items.
    pub async fn vault_mask_epoch(&mut self) -> Result<i64> {
        sqlx::query_scalar(
            "SELECT coalesce((SELECT epoch FROM app.vault_mask_epochs WHERE wid=$1),0)",
        )
        .bind(self.context().wid())
        .fetch_one(self.connection())
        .await
        .map_err(db_error)
    }

    /// One indexed lookup on a hit. Load the epoch and all material from the
    /// same statement snapshot on a miss, even in READ COMMITTED writers.
    pub async fn vault_mask_snapshot(
        &mut self,
        key: &VaultKey,
    ) -> Result<(i64, Arc<vault::Masks>)> {
        let wid = self.context().wid();
        let cut = self.cut_id();
        if let Some((epoch, masks)) = key.cached_masks(wid, cut)
            && self.vault_mask_epoch().await? == epoch
        {
            return Ok((epoch, masks));
        }
        let rows = sqlx::query_as::<_, (i64, bool, Option<String>, Option<String>)>(
            "SELECT coalesce(e.epoch,0),
                    NOT coalesce(e.changed_by = pg_current_xact_id_if_assigned(), false),
                    v.id, s.ciphertext
             FROM (VALUES ($1::uuid)) AS w(wid)
             LEFT JOIN app.vault_mask_epochs e ON e.wid=w.wid
             LEFT JOIN app.vault_items v ON v.wid=w.wid AND v.deleted_at IS NULL
             LEFT JOIN app.secrets s ON s.wid=v.wid AND s.id=v.secret_ref
             ORDER BY v.id",
        )
        .bind(wid)
        .fetch_all(self.connection())
        .await
        .map_err(db_error)?;
        let &(epoch, committed, ..) = rows.first().ok_or(CoreError::Internal)?;
        let mut items = Vec::with_capacity(rows.len());
        for (_, _, id, cipher) in rows {
            if let Some(id) = id {
                items.push((id, cipher.ok_or(CoreError::Internal)?));
            }
        }
        let masks = key.masks_from_rows(wid, cut, committed.then_some(epoch), items)?;
        Ok((epoch, masks))
    }
}
impl PgRead {
    /// Only a committed read snapshot can be carried between transactions.
    pub async fn prepare_vault_masks(&mut self, key: &VaultKey) -> Result<PreparedMasks> {
        let (epoch, masks) = self.vault_mask_snapshot(key).await?;
        Ok(PreparedMasks {
            wid: self.context().wid(),
            cut: self.cut_id(),
            epoch,
            masks,
        })
    }
}
/// No Debug or serialization. Never accept another workspace's equal epoch.
pub struct PreparedMasks {
    wid: Uuid,
    cut: Uuid,
    epoch: i64,
    masks: Arc<vault::Masks>,
}
impl PreparedMasks {
    pub(in crate::domains) async fn current(
        &self,
        tx: &mut PgWrite,
    ) -> Result<Option<&vault::Masks>> {
        if self.wid != tx.context().wid() || self.cut != tx.cut_id() {
            return Err(CoreError::Forbidden);
        }
        Ok((tx.vault_mask_epoch().await? == self.epoch).then_some(self.masks.as_ref()))
    }
}
pub struct Audit<'a> {
    pub actor: &'a str,
    pub call: Option<&'a str>,
    pub channel: &'a str,
    pub sink: Option<&'a str>,
}
impl<'a> Audit<'a> {
    pub fn app(actor: &'a str, call: Option<&'a str>) -> Self {
        Self {
            actor,
            call,
            channel: "app",
            sink: None,
        }
    }
}

pub enum Edit {
    Patch,
    Rename,
    Delete,
    Restore,
    Direct,
    Fill,
}
impl PgWrite {
    fn vault_masks_changed(&mut self) {
        self.invalidate_runtime();
        self.notify_on_commit(VAULT_MASK_TOPIC);
    }

    /// Validate exactly the version used by a prepared result. The FK is
    /// immediate; the reference survives until the transaction's final flush.
    /// A failed check must abort this attempt and re-mask in a new snapshot.
    pub async fn check_vault_mask_epoch(&mut self, expected: i64) -> Result<()> {
        sqlx::query(
            "INSERT INTO app.vault_mask_checks(wid,epoch) VALUES($1,$2) ON CONFLICT DO NOTHING",
        )
        .bind(self.context().wid())
        .bind(expected)
        .execute(self.connection())
        .await
        .map_err(|err| {
            if err.as_database_error().and_then(|db| db.constraint()) == Some("vault_mask_current")
            {
                CoreError::Conflict
            } else {
                db_error(err)
            }
        })?;
        Ok(())
    }

    async fn vault_now(&mut self) -> Result<i64> {
        sqlx::query_scalar("SELECT floor(extract(epoch FROM clock_timestamp())*1000)::bigint")
            .fetch_one(self.connection())
            .await
            .map_err(db_error)
    }
    async fn audit_vault(&mut self, id: &str, action: &str, a: &Audit<'_>, now: i64) -> Result<()> {
        sqlx::query("INSERT INTO app.vault_events(wid,id,item_id,actor,action,tool_call_id,sink,channel,created_at)
            VALUES($1,gen_random_uuid()::text,$2,left($3,200),$4,$5,$6,$7,$8)")
            .bind(self.context().wid()).bind(id).bind(a.actor).bind(action).bind(a.call).bind(a.sink).bind(a.channel).bind(now)
            .execute(self.connection()).await.map_err(db_error)?;
        Ok(())
    }
    async fn capacity(&mut self) -> Result<()> {
        let n: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM app.vault_items WHERE wid=$1 AND deleted_at IS NULL",
        )
        .bind(self.context().wid())
        .fetch_one(self.connection())
        .await
        .map_err(db_error)?;
        if n >= 500 {
            return Err(error(400, "密钥数量已达上限（500 条）"));
        }
        Ok(())
    }
    async fn unique_scene(&mut self, scene: &str, id: &str, suffix: &str) -> Result<()> {
        let other: Option<String> = sqlx::query_scalar(
            "SELECT id FROM app.vault_items WHERE wid=$1 AND deleted_at IS NULL AND id<>$2
            AND lower(scene COLLATE \"C\")=lower($3 COLLATE \"C\") LIMIT 1",
        )
        .bind(self.context().wid())
        .bind(id)
        .bind(scene)
        .fetch_optional(self.connection())
        .await
        .map_err(db_error)?;
        if let Some(other) = other {
            return Err(CoreError::Vault {
                status: 409,
                code: Some("duplicate_scene"),
                message: format!("已有同名场景 {other}{suffix}").into(),
            });
        }
        Ok(())
    }
    pub async fn vault_create(
        &mut self,
        key: &VaultKey,
        body: &Value,
        creator: &str,
        a: &Audit<'_>,
    ) -> Result<Value> {
        retry_capacity!(self, |tx| tx.vault_create_once(key, body, creator, a).await).await
    }
    async fn vault_create_once(
        &mut self,
        key: &VaultKey,
        body: &Value,
        creator: &str,
        a: &Audit<'_>,
    ) -> CapacityResult<Value> {
        let now = self.vault_now().await?;
        let slots = Budget::VaultSlots.observe(self).await?;
        self.capacity().await?;
        let scene = vault::scene(&body["scene"])?;
        let form = vault::form(&body["form"])?;
        self.unique_scene(scene, "", "，请刷新后更新").await?;
        let values = vault::merge(&form, &body["values"], None)?;
        let mut id = "sec_".to_owned();
        // Skip the fixed version and variant bits when drawing 12 base32 characters.
        let random = Uuid::new_v4();
        for byte in random
            .as_bytes()
            .iter()
            .enumerate()
            .filter_map(|(i, v)| (!matches!(i, 6 | 8)).then_some(v))
            .take(12)
        {
            id.push(b"abcdefghijklmnopqrstuvwxyz234567"[(byte & 31) as usize] as char);
        }
        let wid = self.context().wid();
        let ciphertext = key.seal(&id, &values)?;
        slots.try_reserve(self).await?;
        sqlx::query("INSERT INTO app.secrets VALUES($1,'vault:'||$2,$3)")
            .bind(wid)
            .bind(&id)
            .bind(ciphertext)
            .execute(self.connection())
            .await
            .map_err(db_error)?;
        sqlx::query("INSERT INTO app.vault_items(wid,id,workspace_id,owner_user_id,scene,form_json,secret_ref,created_by,created_at,updated_at)
            VALUES($1,$2,'personal','local-owner',$3,$4,'vault:'||$2,$5,$6,$6)")
            .bind(wid).bind(&id).bind(scene).bind(form).bind(creator).bind(now).execute(self.connection()).await.map_err(db_error)?;
        self.vault_masks_changed();
        self.audit_vault(&id, "create", a, now).await?;
        Ok(self.vault_item(&id, true).await?)
    }
    pub async fn vault_edit(
        &mut self,
        key: &VaultKey,
        id: &str,
        op: Edit,
        body: &Value,
        a: &Audit<'_>,
    ) -> Result<Value> {
        let id = vault::item_id(id)?;
        let expected = match body.get("expectedVersion") {
            None if matches!(op, Edit::Delete | Edit::Direct) => None,
            value => Some(version(value.unwrap_or(&Value::Null))?),
        };
        let now = self.vault_now().await?;
        let wid = self.context().wid();
        let item = self.vault_item(id, !matches!(op, Edit::Restore)).await?;
        if matches!(op, Edit::Restore) && item["deletedAt"].is_null() {
            return Err(error(409, "该密钥未删除"));
        }
        let old = version(&item["version"])?;
        if expected.is_some_and(|v| v != old) {
            return Err(error(
                409,
                match op {
                    Edit::Patch => "密钥已在其他设备修改，请刷新后重试",
                    Edit::Restore | Edit::Direct => "密钥版本已变化，请刷新后重试",
                    Edit::Fill => "密钥版本已变化，请重新发起填写",
                    _ => CHANGED,
                },
            ));
        }
        let mut scene = string(&item, "scene")?;
        let mut form = item["form"].clone();
        let mut deleted = None;
        let mut pending_cipher = None;
        let action = match op {
            Edit::Delete => {
                deleted = Some(now);
                "delete"
            }
            Edit::Restore => {
                retry_capacity!(self, |tx| {
                    let slots = Budget::VaultSlots.observe(tx).await?;
                    tx.capacity().await?;
                    tx.unique_scene(scene, id, "，请先修改现有场景名").await?;
                    slots.try_reserve(tx).await
                })
                .await?;
                "restore"
            }
            _ => {
                if let Some(s) = body
                    .get("scene")
                    .filter(|v| !v.is_null() || !matches!(op, Edit::Direct))
                {
                    scene = vault::scene(s)?;
                }
                self.unique_scene(scene, id, "").await?;
                if matches!(op, Edit::Rename) {
                    vault::scene(&body["scene"])?;
                    "rename"
                } else {
                    if let Some(f) = body
                        .get("form")
                        .filter(|v| !v.is_null() || !matches!(op, Edit::Direct))
                    {
                        form = vault::form(f)?
                    }
                    let before = self.vault_open(key, id).await?;
                    let empty = if matches!(op, Edit::Patch) {
                        json!({})
                    } else {
                        Value::Null
                    };
                    let values = vault::merge(
                        &form,
                        body.get("values").unwrap_or(&empty),
                        Some((&item["form"], &before)),
                    )?;
                    pending_cipher = Some(key.seal(id, &values)?);
                    "update"
                }
            }
        };
        let changed=sqlx::query("UPDATE app.vault_items SET version=version+1,scene=$4,form_json=$5,updated_at=$6,deleted_at=$7 WHERE wid=$1 AND id=$2 AND version=$3")
            .bind(wid).bind(id).bind(old).bind(scene).bind(form).bind(now).bind(deleted).execute(self.connection()).await.map_err(db_error)?;
        if changed.rows_affected() != 1 {
            return Err(error(409, CHANGED));
        }
        self.vault_masks_changed();
        // Change dependent rows only after the item version was accepted.
        if let Some(cipher) = pending_cipher {
            let saved = sqlx::query(
                "UPDATE app.secrets SET ciphertext=$3 WHERE wid=$1 AND id='vault:'||$2",
            )
            .bind(wid)
            .bind(id)
            .bind(cipher)
            .execute(self.connection())
            .await
            .map_err(db_error)?;
            if saved.rows_affected() != 1 {
                return Err(CoreError::Conflict);
            }
        }
        // Tickets are capabilities for the value shown when issued, never a replacement value.
        let cli_expired: Vec<bool> = sqlx::query_scalar(
            "UPDATE app.vault_requests SET status='expired' WHERE wid=$1 AND item_id=$2 AND (kind='reveal' OR $3) AND status='pending'
             RETURNING (cli_request_id IS NOT NULL AND cli_request_id<>'' AND requester LIKE 'cli:%')",
        )
        .bind(wid)
        .bind(id)
        .bind(deleted.is_some())
        .fetch_all(self.connection())
        .await
        .map_err(db_error)?;
        if cli_expired.into_iter().any(|v| v) {
            self.notify_on_commit(crate::postgres::topics::VAULT_CLI);
        }
        self.audit_vault(id, action, a, now).await?;
        self.vault_item(id, false).await
    }
    /// The trusted caller supplies its authorized version and keeps plaintext in the device adapter.
    pub async fn vault_resolve(
        &mut self,
        key: &VaultKey,
        id: &str,
        expected: i64,
        keys: &[String],
        a: &Audit<'_>,
    ) -> Result<Values> {
        let now = self.vault_now().await?;
        let id = vault::item_id(id)?;
        let item = self.vault_item(id, true).await?;
        if version(&item["version"])? != expected {
            return Err(error(409, CHANGED));
        }
        if keys.is_empty()
            || !matches!(a.sink, Some("exec" | "fetch" | "type" | "cli-run"))
            || !matches!(a.channel, "app" | "feishu" | "wecom")
        {
            return Err(CoreError::Forbidden);
        }
        let values = self.vault_open(key, id).await?;
        for field in keys {
            if !fields(&item["form"])?.iter().any(|f| f["key"] == *field) {
                return Err(error(400, "密钥字段不存在"));
            }
            if values.field(field).is_none_or(str::is_empty) {
                return Err(error(400, "密钥字段为空或不存在"));
            }
        }
        let applied=sqlx::query("UPDATE app.vault_items SET last_used_at=$3 WHERE wid=$1 AND id=$2 AND version=$4 AND deleted_at IS NULL")
            .bind(self.context().wid())
            .bind(id)
            .bind(now).bind(expected)
            .execute(self.connection())
            .await
            .map_err(db_error)?;
        if applied.rows_affected() != 1 {
            return Err(error(409, CHANGED));
        }
        self.audit_vault(id, "use", a, now).await?;
        Ok(values.restrict(keys))
    }
}
pub use requests::{CardLookup, Decision};
#[cfg(all(test, feature = "test-support"))]
mod tests;
