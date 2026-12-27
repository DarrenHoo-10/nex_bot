//! D13 group dispatch cards and owner answers for D23 bot dispatches.
use core_domain::{CoreError, Result, domains::groups};
use core_store::{
    domains::{
        groups::Services,
        runtime::bridge::{Bridge, Workspace},
    },
    postgres::PgWrite,
};
use serde_json::Value;

fn field<'a>(v: &'a Value, key: &str) -> Result<&'a str> {
    v[key]
        .as_str()
        .filter(|s| !s.is_empty())
        .ok_or(CoreError::Invalid)
}

pub(super) async fn group_card(
    bridge: &Bridge<Workspace>,
    tx: &mut PgWrite,
    v: &Value,
) -> Result<String> {
    let svc = Services {
        port: bridge,
        key: &bridge.adjacent.vault,
    };
    tx.group_dispatch_card(&svc, v).await
}

pub(super) async fn group_answer(
    bridge: &Bridge<Workspace>,
    tx: &mut PgWrite,
    v: &Value,
) -> Result<String> {
    let quote = v["quoteId"]
        .as_str()
        .filter(|s| !s.is_empty())
        .ok_or_else(|| groups::error(409, "这段对话已经结束，请直接在对话里回复"))?;
    let svc = Services {
        port: bridge,
        key: &bridge.adjacent.vault,
    };
    tx.group_dispatch_answer(
        &svc,
        field(v, "groupId")?,
        field(v, "botId")?,
        quote,
        field(v, "clientId")?,
        field(v, "answer")?,
    )
    .await
}

#[cfg(test)]
mod tests {
    use super::super::teams::Inputs;
    use core_domain::{
        CoreError,
        access::{
            Grant, GrantVerifier, Principal, Session, SignedEnvelope, Verification,
            WorkspaceContext,
        },
        domains::{
            groups::dispatch_card_content,
            teams::{BotInputs, summary::public_prose},
            vault::VaultKey,
        },
        legacy_crypto::WorkspaceCipher,
        ports::{Authorize, Call},
    };
    use core_store::{
        Store, WriteTx,
        domains::runtime::bridge::Workspace,
        postgres::fixture::{call, isolated},
        test_support::workspace,
    };
    use core_wire::{
        internal::{ROUTE_VERSION, RouteEnvelope, RouteTarget, Target},
        public::RouteId,
    };
    use serde_json::json;
    use std::sync::Arc;
    use uuid::Uuid;

    struct OwnerVerifier(Uuid);
    impl GrantVerifier for OwnerVerifier {
        async fn verify(&self, req: Verification<'_>, _: &Call) -> core_domain::Result<Grant> {
            Ok(req.grant(
                RouteTarget {
                    wid: self.0,
                    target: Target::Workspace,
                },
                Principal::User("local-owner".into()),
                Default::default(),
                1,
                Some(Session {
                    id: "owner-sess".into(),
                    version: 1,
                }),
            ))
        }
    }

    async fn owner_ctx(wid: Uuid) -> WorkspaceContext {
        let raw = serde_json::to_vec(&RouteEnvelope {
            version: ROUTE_VERSION,
            wid,
            target: Target::Workspace,
            route: "POST /fixture".into(),
            session_id: Some("owner-sess".into()),
            session_version: Some(1),
            cut_epoch: 1,
            request_id: Uuid::new_v4(),
            deadline: i64::MAX,
            nonce: "test".into(),
        })
        .unwrap();
        OwnerVerifier(wid)
            .check(
                SignedEnvelope {
                    raw: &raw,
                    signature: b"fixture",
                },
                "POST",
                RouteId("/fixture"),
                &call(),
            )
            .await
            .unwrap()
    }

    #[test]
    fn card_title_sanitizes_external_groups_and_hides_secrets() {
        assert_eq!(
            dispatch_card_content(
                "  修复登录页样式  ",
                "  修复登录页样式  ",
                false,
                public_prose
            ),
            "开始：修复登录页样式"
        );
        assert_eq!(
            dispatch_card_content("同步周报", "同步周报", true, public_prose),
            "开始：同步周报"
        );
        assert_eq!(
            dispatch_card_content(
                "requestId: 42 git push origin main",
                "requestId: 42 git push origin main",
                true,
                public_prose
            ),
            "开始：协作任务"
        );
        assert_eq!(
            dispatch_card_content(
                "sk-1234567890abcdef123456",
                "sk-1234567890abcdef123456",
                true,
                public_prose
            ),
            "开始：已隐藏"
        );
        assert_eq!(
            dispatch_card_content("raw-secret", "[redacted]", true, public_prose),
            "开始：已隐藏"
        );
    }

    #[tokio::test]
    async fn group_dispatch_card_and_owner_answer_roundtrip() {
        isolated(|db| async move {
            let store = db.store().await;
            let (job_ctx, _) = workspace(db.wid, 1);
            let owner = owner_ctx(db.wid).await;
            let fence = job_ctx.claim(&store, &call()).await.unwrap();
            let token_hash = "a".repeat(64);
            db.seed(
                &store,
                &job_ctx,
                &fence,
                &format!(
                    "INSERT INTO app.sync_head(wid,boot_id) VALUES(app.current_wid(),gen_random_uuid());
                     INSERT INTO app.users(wid,id,status) VALUES(app.current_wid(),'local-owner','active');
                     INSERT INTO app.bots(wid,id,workspace_id,owner_user_id,status,name) VALUES
                       (app.current_wid(),'b','personal','local-owner','active','主助手'),
                       (app.current_wid(),'c','personal','local-owner','active','协作助手'),
                       (app.current_wid(),'d','personal','local-owner','active','外部助手');
                     INSERT INTO app.external_bots(wid,bot_id,platform,token_hash,created_at,updated_at)
                       VALUES(app.current_wid(),'d','grok','{token_hash}',1,1);
                     INSERT INTO app.native_groups(wid,id,name,rules,version,archived,read_seq,updated_at,lead_bot_id,dispatch_consent) VALUES
                       (app.current_wid(),'g-local','本地群','{{}}',1,0,0,1,'b',1),
                       (app.current_wid(),'g-ext','外部群','{{}}',1,0,0,1,'b',1);
                     INSERT INTO app.group_members(wid,group_id,bot_id,position,manager) VALUES
                       (app.current_wid(),'g-local','b',1,1),
                       (app.current_wid(),'g-local','c',2,0),
                       (app.current_wid(),'g-ext','b',1,1),
                       (app.current_wid(),'g-ext','d',2,0);
                     INSERT INTO app.group_roots(wid,id,used,stopped,session_id,fallback_used) VALUES
                       (app.current_wid(),'r-local',0,0,'owner-sess',0),
                       (app.current_wid(),'r-ext',0,0,'owner-sess',0);
                     INSERT INTO app.conversations(wid,id,bot_id,owner_user_id,status,title) VALUES
                       (app.current_wid(),'conv-local','b','local-owner','open','本地群'),
                       (app.current_wid(),'conv-ext','b','local-owner','open','外部群');
                     INSERT INTO app.tasks(wid,id,bot_id,owner_user_id,conversation_id,status,created_at,deadline_at) VALUES
                       (app.current_wid(),'t1','b','local-owner','conv-local','running',1,9007199254740991),
                       (app.current_wid(),'t2','b','local-owner','conv-ext','running',1,9007199254740991);
                     INSERT INTO app.group_messages(wid,id,group_id,root_id,sender_id,author,content,mentions,route,note,created_at,return_pending) VALUES
                       (app.current_wid(),'m-local','g-local','r-local',NULL,'我','开始做','[\"b\"]','mention','',1,0),
                       (app.current_wid(),'m-ext','g-ext','r-ext',NULL,'我','开始做','[\"b\"]','mention','',1,0);
                     INSERT INTO app.group_deliveries(wid,id,group_id,root_id,message_id,bot_id,stage,status,detail,task_id,external_unread,attempt) VALUES
                       (app.current_wid(),'gd-local','g-local','r-local','m-local','b','mention','running','','t1',0,1),
                       (app.current_wid(),'gd-ext','g-ext','r-ext','m-ext','b','mention','running','','t2',0,1);"
                ),
            )
            .await;

            let cipher = WorkspaceCipher::from_root(&[7; 32], None).unwrap();
            let auth = Arc::new(crate::domains::identity::WorkspaceAuth {
                store: store.clone(),
                wid: db.wid,
                epoch: 1,
                incoming: core_domain::domains::identity::Key::new(
                    &core_domain::domains::identity::random::<32>().unwrap(),
                )
                .unwrap(),
                outgoing: core_domain::domains::identity::Key::new(
                    &core_domain::domains::identity::random::<32>().unwrap(),
                )
                .unwrap(),
                endpoint: crate::domains::identity::EdgeEndpoint::Loopback(
                    "127.0.0.1:1".parse().unwrap(),
                ),
            });
            let links = Arc::new(
                super::super::adapters::Links::new(
                    auth,
                    "http://127.0.0.1:1".into(),
                    Arc::new(WorkspaceCipher::from_root(&[7; 32], None).unwrap()),
                    store.clone(),
                )
                .unwrap(),
            );
            let ws = Workspace {
                bots: links,
                tools: Arc::new(super::super::tools::Registry::new().unwrap()),
                origin: "http://127.0.0.1:1".into(),
                devices: Default::default(),
                public_core: "core".into(),
                workspace_core: "personal".into(),
                cipher: Arc::new(WorkspaceCipher::from_root(&[7; 32], None).unwrap()),
                vault: Arc::new(VaultKey::from_root(&[7; 32], None).unwrap()),
                zone: "Asia/Shanghai".into(),
                allowed_private_model_hosts: vec![],
            };
            let inputs = Inputs(ws.bridge());

            // 1. Local group card keeps title verbatim; external group sanitizes technical titles.
            let mut tx = store.write(&job_ctx, &fence).await.unwrap();
            let card_local = inputs
                .group_card(
                    &mut tx,
                    &json!({"id":"d1","groupId":"g-local","rootId":"r-local","botId":"b","taskId":"t1","title":"修复登录页样式"}),
                )
                .await
                .unwrap();
            let card_ext = inputs
                .group_card(
                    &mut tx,
                    &json!({"id":"d2","groupId":"g-ext","rootId":"r-ext","botId":"b","taskId":"t2","title":"dispatchId: 123 git push"}),
                )
                .await
                .unwrap();
            // Non-lead bot or missing live delivery cannot post a dispatch card.
            assert!(
                inputs
                    .group_card(
                        &mut tx,
                        &json!({"id":"d3","groupId":"g-local","rootId":"r-local","botId":"c","taskId":"t1","title":"nope"}),
                    )
                    .await
                    .is_err()
            );
            assert!(
                inputs
                    .group_card(
                        &mut tx,
                        &json!({"id":"d4","groupId":"g-local","rootId":"r-local","botId":"b","taskId":"missing-task","title":"nope"}),
                    )
                    .await
                    .is_err()
            );
            tx.commit().await.unwrap();

            let (local_content, local_route, local_source): (String, String, Option<String>) =
                sqlx::query_as(
                    "SELECT content,route,source_task FROM app.group_messages WHERE wid=$1 AND id=$2",
                )
                .bind(db.wid)
                .bind(&card_local)
                .fetch_one(&db.admin)
                .await
                .unwrap();
            assert_eq!(local_content, "开始：修复登录页样式");
            assert_eq!(local_route, "quiet");
            assert!(local_source.is_none());

            let ext_content: String = sqlx::query_scalar(
                "SELECT content FROM app.group_messages WHERE wid=$1 AND id=$2",
            )
            .bind(db.wid)
            .bind(&card_ext)
            .fetch_one(&db.admin)
            .await
            .unwrap();
            assert_eq!(ext_content, "开始：协作任务");

            // 2. Owner answers a needs_user group dispatch via team_bot_command("decide").
            db.seed(
                &store,
                &owner,
                &fence,
                &format!(
                    "INSERT INTO app.bot_cli_dispatches(wid,id,bot_id,session_key,title,status,question,question_id,sent_at,created_at,updated_at,group_id,group_root_id,group_message_id,team_runs_json)
                     VALUES(app.current_wid(),'disp-1','b','dev:pi:1','修复登录页样式','needs_user','需要改配色吗？','q-1',10,1,1,'g-local','r-local','{card_local}','[]')"
                ),
            )
            .await;

            let mut tx = store.write(&owner, &fence).await.unwrap();
            let res = tx
                .team_bot_command(
                    &cipher,
                    Some(&inputs),
                    "decide",
                    &json!({"id":"disp-1","questionId":"q-1","answer":"保持浅色主题"}),
                )
                .await
                .unwrap();
            assert_eq!(res, json!({"ok": true}));
            // Same answer replay is idempotent.
            let replay = tx
                .team_bot_command(
                    &cipher,
                    Some(&inputs),
                    "decide",
                    &json!({"id":"disp-1","questionId":"q-1","answer":"保持浅色主题"}),
                )
                .await
                .unwrap();
            assert_eq!(replay, json!({"ok": true}));
            tx.commit().await.unwrap();

            let answer_ref: String = sqlx::query_scalar(
                "SELECT answer_ref FROM app.bot_cli_dispatches WHERE wid=$1 AND id='disp-1'",
            )
            .bind(db.wid)
            .fetch_one(&db.admin)
            .await
            .unwrap();
            let (ans_content, ans_quote, ans_mentions, ans_route): (
                String,
                Option<String>,
                String,
                String,
            ) = sqlx::query_as(
                "SELECT content,quote_id,mentions,route FROM app.group_messages WHERE wid=$1 AND id=$2",
            )
            .bind(db.wid)
            .bind(&answer_ref)
            .fetch_one(&db.admin)
            .await
            .unwrap();
            assert_eq!(ans_content, "保持浅色主题");
            assert_eq!(ans_quote.as_deref(), Some(card_local.as_str()));
            assert_eq!(ans_mentions, "[\"b\"]");
            assert_eq!(ans_route, "explicit");

            let queued: i64 = sqlx::query_scalar(
                "SELECT count(*) FROM app.group_deliveries WHERE wid=$1 AND message_id=$2 AND bot_id='b' AND stage='reply' AND status='queued'",
            )
            .bind(db.wid)
            .bind(&answer_ref)
            .fetch_one(&db.admin)
            .await
            .unwrap();
            assert_eq!(queued, 1);

            // 3. Deleted card or archived group rejects answering with 409 unavailable message.
            db.seed(
                &store,
                &owner,
                &fence,
                &format!(
                    "UPDATE app.group_messages SET deleted_at=100 WHERE wid=app.current_wid() AND id='{card_ext}'"
                ),
            )
            .await;
            let mut tx = store.write(&owner, &fence).await.unwrap();
            let err = inputs
                .answer(
                    &mut tx,
                    &json!({"id":"d2","clientId":"c-del","botId":"b","groupId":"g-ext","quoteId":card_ext,"answer":"继续"}),
                )
                .await
                .unwrap_err();
            assert_eq!(
                err,
                CoreError::Legacy {
                    status: 409,
                    message: "这段对话已经结束，请直接在对话里回复".into(),
                    code: None,
                }
            );
        })
        .await;
    }
}
