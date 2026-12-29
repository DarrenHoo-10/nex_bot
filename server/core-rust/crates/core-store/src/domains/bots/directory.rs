//! Public assistant directory and its legacy revision preimage.
use super::*;
use crate::postgres::PgRead;
use core_domain::legacy_digest::{canonical, hash};

impl PgRead {
    pub async fn state_directory(&mut self) -> Result<Vec<Value>> {
        self.bot_directory(false).await
    }
}

impl<M: Send> PgTx<M> {
    pub(in crate::domains) async fn bot_directory(&mut self, private: bool) -> Result<Vec<Value>> {
        let rows=sqlx::query_as::<_,(Value,bool)>(
            "SELECT jsonb_build_object('id',b.id,'name',b.name,
             'instructions',coalesce(nullif(e.intro,''),b.instructions),'version',b.version,
             'policy_version',p.version,'policy_json',p.policy_json,'expertise_json',x.expertise_json,
             'external_platform',e.platform), EXISTS(SELECT FROM app.tasks t WHERE t.bot_id=b.id AND t.ended_at IS NULL)
             FROM app.bots b JOIN app.bot_policies p ON p.bot_id=b.id
             JOIN app.bot_public_profiles x ON x.bot_id=b.id LEFT JOIN app.external_bots e ON e.bot_id=b.id
             WHERE b.status='active' AND b.workspace_id='personal' AND b.owner_user_id='local-owner'
             AND NOT EXISTS(SELECT FROM app.agent_roles r WHERE (r.wid,r.bot_id)=(b.wid,b.id) AND r.role='finance_assistant')
             ORDER BY b.created_at,b.id")
            .fetch_all(self.connection()).await.map_err(db_error)?;
        let grants=sqlx::query_scalar::<_,Value>(
            "SELECT jsonb_build_object('device_id',g.device_id,'policy_version',g.policy_version,
               'status',g.status,'scope_json',g.scope_json,'device_status',d.status)
             FROM app.device_local_grants g JOIN app.devices d ON g.device_id=d.id
             WHERE d.owner_user_id='local-owner' AND d.workspace_id='personal' ORDER BY g.device_id,g.local_grant_id")
            .fetch_all(self.connection()).await.map_err(db_error)?;
        // Only an owner's private prompt may name user topics. A bot-specific
        // grant overrides the wildcard, including an explicit denial.
        let assignments: std::collections::HashMap<String, Vec<String>> = if private {
            sqlx::query_as::<_, (String, Vec<String>)>("SELECT b.id,array_agg(m.title ORDER BY t.legacy_seq)
                FROM app.bots b JOIN app.assistant_topics t ON t.wid=b.wid
                JOIN app.assistant_memories m ON (m.wid,m.id)=(t.wid,t.topic_id)
                WHERE b.wid=app.current_wid() AND b.status='active' AND b.owner_user_id='local-owner'
                  AND t.owner='user' AND t.parent_id IS NULL AND t.special IS NULL AND m.status='active'
                  AND NOT EXISTS(SELECT FROM app.memory_blocked h WHERE (h.kind='memories' AND h.id=m.id)
                    OR (h.kind='bots' AND h.id=m.bot_id))
                  AND (SELECT role FROM app.user_topic_access u WHERE (u.wid,u.topic_id)=(t.wid,t.topic_id)
                    AND u.principal IN ('*',b.id) ORDER BY (u.principal=b.id) DESC LIMIT 1)='steward'
                GROUP BY b.id")
                .fetch_all(self.connection()).await.map_err(db_error)?.into_iter().collect()
        } else {
            Default::default()
        };
        let bots = rows.iter().map(|(b, _)| b).collect::<Vec<_>>();
        let duties = bots
            .iter()
            .map(|b| {
                json!([
                    b["id"],
                    assignments
                        .get(b["id"].as_str().unwrap_or_default())
                        .map(Vec::as_slice)
                        .unwrap_or_default()
                ])
            })
            .collect::<Vec<_>>();
        let revision = hash(&canonical(
            &json!({"bots":bots,"grants":grants,"duties":duties}),
        ));
        let mut tools = skills::CATALOG.actions.clone();
        for action in &skills::CATALOG.universal_actions {
            if !tools.contains(action) {
                tools.push(action.clone())
            }
        }
        tools.retain(|name| name != "agent.feishuDelivery");
        let mut directory = Vec::with_capacity(rows.len());
        for (b, busy) in rows {
            let expertise = serde_json::from_str::<Value>(
                b["expertise_json"].as_str().ok_or(CoreError::Internal)?,
            )
            .map_err(|_| CoreError::Internal)?;
            let mut item = json!({"id":b["id"],"bot_id":b["id"],"name":b["name"],"instructions":b["instructions"],
                "description":b["instructions"],"version":b["version"],"expertise":expertise,"capabilities":tools,
                "profile_version":b["version"],"capability_version":b["policy_version"],"directory_version":revision,
                "availability":if busy{"busy"}else{"ready"}});
            if let Some(platform) = b["external_platform"].as_str() {
                item["external"] = json!(true);
                item["platform"] = json!(platform);
                item["reply_mode"] = json!(if platform == "dot" {
                    "scheduled"
                } else {
                    "realtime"
                });
                item["availability"] = json!("ready");
                item["capabilities"] =
                    json!(["external_chat", "group", "memory", "kb", "todo", "cli"]);
            }
            if let Some(titles) = assignments.get(b["id"].as_str().unwrap_or_default()) {
                item["responsibilities"] = json!(titles);
            }
            directory.push(item)
        }
        Ok(directory)
    }
}
