//! The proposal and both checks (approval and execution) run this same
//! selector. No note text, source text or approval supplied by a model
//! is copied into the authority snapshot.
use super::*;
const OWNER: &str = "local-owner";
impl<M: Send> PgTx<M> {
    pub(super) async fn note_forget_plan(&mut self, owner: &str, id: &str) -> Result<ForgetPlan> {
        self.check_manager(owner)?;
        let keys = self.chains(owner, &[], &[id.to_owned()]).await?;
        if keys.is_empty() {
            return Err(CoreError::Forbidden);
        }
        let states:Vec<Value>=vals!(self,"SELECT jsonb_build_array(id,version,status,content_hash,superseded_by)
              FROM app.workspace_memories WHERE owner_user_id=$1 AND id=ANY($2) ORDER BY id COLLATE \"C\"",owner,&keys);
        Ok(ForgetPlan {
            revision: hash(&canonical(&json!(states))),
            selector_hash: hash(&canonical(&json!({"note":id}))),
            workspace_memories: keys,
            ..Default::default()
        })
    }

    pub(in crate::domains) async fn memory_review(
        &mut self,
        task: &str,
        bot: &str,
        public: bool,
        access: bool,
        selector: &Value,
    ) -> Result<Value> {
        let id = required(selector, "documentId", 100)?;
        // D27's preview accepts prefixed identifiers too. A second parse
        // must not change the object selected by the broker.
        if id.starts_with("memory:") || id.starts_with("personal:") {
            return Err(CoreError::Invalid);
        }
        let search = self.memory_tool_search_allowed(bot).await?;
        let mut reader = self.task_memory_reader(OWNER, bot, task, search).await?;
        reader.public |= public;
        let ids = [id.to_owned()];
        let filter = Filter {
            ids: &ids,
            exact: true,
            all: true,
            ..Default::default()
        };
        let doc = self
            .memory_rows(&reader, Pool::Document, &filter, 1)
            .await?
            .pop();
        let (row, kind) = match doc {
            Some(doc) => {
                if doc.extra["scope"] != "workspace" && doc.extra["botId"] != bot {
                    return Err(CoreError::Forbidden);
                }
                if reader.public && (access || !self.memory_public_writer(id).await?) {
                    return Err(CoreError::Forbidden);
                }
                (doc, "document")
            }
            None if !access && !reader.public && self.memory_local_request(task).await? => {
                let note = self
                    .memory_rows(&reader, Pool::Note, &filter, 1)
                    .await?
                    .pop()
                    .ok_or(CoreError::Forbidden)?;
                (note, "note")
            }
            _ => return Err(CoreError::Forbidden),
        };
        let mut facts = json!({"target":kind,"id":id,"version":row.version,"bot":bot});
        if access {
            let before = string(&row.extra, "accessLevel");
            let after = required(selector, "accessLevel", 2)?;
            if !matches!(before, "L1" | "L2" | "L3")
                || !matches!(after, "L1" | "L2" | "L3")
                || after < before
                    && !sensitive_words(&format!("{}\n{}", row.title, row.content)).is_empty()
            {
                return Err(CoreError::Forbidden);
            }
            facts["before"] = json!(before);
            facts["after"] = json!(after);
            facts["state"] = json!(hash(&canonical(&json!([
                row.title,
                row.content,
                row.extra,
                row.updated
            ]))));
        } else {
            if (kind == "document" || selector.get("expectedVersion").is_some())
                && selector["expectedVersion"] != row.version
            {
                return Err(CoreError::Forbidden);
            }
            let plan = if kind == "document" {
                self.memory_preview(OWNER, &json!({"botId":bot,"documentId":id}))
                    .await?
            } else {
                self.note_forget_plan(OWNER, id).await?
            };
            if !plan.tasks.is_empty() || !plan.messages.is_empty() || !plan.bots.is_empty() {
                return Err(CoreError::Forbidden);
            }
            facts["selector"] = json!(plan.selector_hash);
            facts["forgetRevision"] = json!(plan.revision);
        }
        Ok(facts)
    }
}
