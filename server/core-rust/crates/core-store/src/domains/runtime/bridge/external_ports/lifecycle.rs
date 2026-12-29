use super::*;
use core_domain::domains::bots::Update;
use ext::{Directory, Lifecycle};

// Keep the workspace changes and D02 publication intent atomic. Only hashes
// enter the directory. G owns the separate keyed index for short codes.
async fn publish(
    tx: &mut PgWrite,
    kind: &str,
    digest: &str,
    principal: &str,
    expires: i64,
) -> Result<()> {
    let changed=exec!(tx,"INSERT INTO app.identity_callbacks AS c(wid,kind,digest,principal,expires,version,pending)
          VALUES(app.current_wid(),$1,$2,$3,$4,2,true) ON CONFLICT(wid,kind,digest) DO UPDATE SET
          version=c.version+1,expires=excluded.expires,pending=true,failures=0,due_ms=0,rejection=NULL,queue_no=DEFAULT
          WHERE c.principal=excluded.principal AND (excluded.expires=0 OR c.expires=excluded.expires)",kind,digest,principal,expires);
    if changed != 1 {
        return Err(CoreError::Conflict);
    }
    tx.notify_on_commit("identity.callbacks");
    Ok(())
}

async fn revoke(tx: &mut PgWrite, bot: &str) -> Result<()> {
    let old: Option<(String, Option<String>)> = get!(
        tx,
        "SELECT token_hash,signal_key_hash FROM app.external_bots WHERE wid=app.current_wid() AND bot_id=$1 FOR UPDATE",
        bot
    );
    if let Some((token, signal)) = old {
        publish(tx, "ext", &token, bot, 0).await?;
        if let Some(signal) = signal {
            publish(tx, "signal", &signal, bot, 0).await?;
        }
    }
    Ok(())
}

pub(super) async fn directory(tx: &mut PgWrite, change: Directory<'_>) -> Result<()> {
    tx.lock_workflow().await?;
    match change {
        Directory::Code { digest, expires } => {
            core_domain::domains::routines::trusted(tx.context())?;
            let valid: bool = val!(
                tx,
                "SELECT EXISTS(SELECT FROM app.external_bot_pairing_codes WHERE wid=app.current_wid() AND code_hash=$1 AND expires_at=$2 AND status='pending')",
                digest,
                expires
            );
            if !valid {
                return Err(CoreError::Forbidden);
            }
            publish(tx, "ext_pair", digest, "external.pair", expires).await
        }
        Directory::Bind {
            code,
            bot,
            token,
            signal,
        } => {
            if !matches!(tx.context().principal(),Principal::Callback(s) if s=="external.pair") {
                return Err(CoreError::Forbidden);
            }
            let valid:bool=val!(tx,"SELECT EXISTS(SELECT FROM app.external_bot_pairing_codes c JOIN app.external_bots e ON (e.wid,e.bot_id)=(c.wid,c.paired_bot_id)
              WHERE c.wid=app.current_wid() AND c.code_hash=$1 AND c.status='paired' AND e.bot_id=$2 AND e.token_hash=$3 AND e.signal_key_hash IS NOT DISTINCT FROM $4)",code,bot,token,signal);
            if !valid {
                return Err(CoreError::Forbidden);
            }
            publish(tx, "ext_pair", code, "external.pair", 0).await?;
            publish(tx, "ext", token, bot, 253402300799000).await?;
            if let Some(signal) = signal {
                publish(tx, "signal", signal, bot, 253402300799000).await?;
            }
            Ok(())
        }
        Directory::Revoke(bot) => {
            core_domain::domains::routines::trusted(tx.context())?;
            let codes: Vec<(String,)> = rows!(
                tx,
                "SELECT code_hash FROM app.external_bot_pairing_codes WHERE wid=app.current_wid() AND rebind_bot_id=$1 AND status='pending'",
                bot
            );
            for (code,) in codes {
                publish(tx, "ext_pair", &code, "external.pair", 0).await?;
            }
            revoke(tx, bot).await
        }
    }
}

impl Workspace {
    pub(super) async fn lifecycle_change(
        &self,
        tx: &mut PgWrite,
        change: Lifecycle<'_>,
    ) -> Result<Option<ext::Created>> {
        tx.lock_workflow().await?;
        match change {
            Lifecycle::Pair(p) => {
                if !matches!(tx.context().principal(),Principal::Callback(s) if s=="external.pair")
                {
                    return Err(CoreError::Forbidden);
                }
                ext::platform(p.platform)?;
                let bot = if let Some(id) = p.rebind {
                    if tx.lock_bot(id).await?.status != "active"
                        || !val!(
                            tx,
                            "SELECT EXISTS(SELECT FROM app.external_bots WHERE wid=app.current_wid() AND bot_id=$1 AND platform=$2)",
                            id,
                            p.platform
                        )
                    {
                        return Err(CoreError::Forbidden);
                    }
                    revoke(tx, id).await?;
                    id.to_owned()
                } else {
                    tx.create_bot(&*self.bots,&json!({"name":p.name,"instructions":"","appearance":{"kind":"external","id":p.platform}}),true).await?
                };
                let read = val!(
                    tx,
                    "SELECT greatest(next_seq-1,0) FROM app.inbox WHERE wid=app.current_wid() AND bot_id=$1 AND owner_id='local-owner'",
                    &bot
                );
                tx.audit_run(
                    "external_bot.pair",
                    "bot",
                    &bot,
                    json!({"platform":p.platform,"rebind":p.rebind.is_some()}),
                )
                .await?;
                Ok(Some(ext::Created {
                    id: bot,
                    read,
                    install: None,
                }))
            }
            Lifecycle::Rename(bot, name) => {
                if !matches!(tx.context().principal(),Principal::ExternalBot(id) if id==bot) {
                    return Err(CoreError::Forbidden);
                }
                let name = core_domain::domains::conversations::text(name, 80)?;
                let name = tx.vault_redact(&self.vault, name).await?;
                if tx.lock_bot(bot).await?.status!="active" || exec!(tx,"UPDATE app.bots b SET name=$2,version=version+1 WHERE b.wid=app.current_wid() AND b.id=$1
                    AND EXISTS(SELECT FROM app.external_bots e WHERE (e.wid,e.bot_id)=(b.wid,b.id))",bot,name)!=1{return Err(CoreError::Forbidden)}
                self.bots.update(tx, bot, Update::ProfileChanged).await?;
                Ok(None)
            }
            Lifecycle::Remove(bot) => {
                if !matches!(tx.context().principal(),Principal::User(id) if id=="local-owner" && tx.context().session().is_some())
                {
                    return Err(CoreError::Forbidden);
                }
                let row = tx.lock_bot(bot).await?;
                if row.status == "active" {
                    let services = self.devices.get().ok_or(CoreError::MissingService)?;
                    tx.archive_bot(
                        &*self.bots,
                        services.protection(),
                        bot,
                        &json!({"version":row.version}),
                        &id(),
                    )
                    .await?;
                }
                Ok(None)
            }
        }
    }
}
