use super::*;
use crate::domains::{cli_sessions::Hub, devices, library, memory};
use core_store::domains::cli_sessions::Dispatch;

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Reserved {
    id: String,
    device: String,
    socket: Uuid,
    op: String,
    args: Value,
    timeout: i64,
}

impl Run<'_> {
    pub(super) async fn dispatch_cli(
        &self,
        tx: PgWrite,
        r: &Request,
        hash: &str,
        ticket: &str,
    ) -> Result<ext::Response> {
        let Reserved {
            id,
            device,
            socket,
            op,
            args,
            timeout,
        } = serde_json::from_str(ticket).map_err(|_| CoreError::Internal)?;
        if !matches!(
            (r.op, op.as_str()),
            (Op::Start, "start") | (Op::SendCli, "send") | (Op::Interrupt, "interrupt")
        ) {
            return Err(CoreError::Forbidden);
        }
        let hub = self.state.service::<Hub>()?;
        let link = hub
            .live_link(&device)?
            .filter(|l| l.socket == socket && l.installed && (l.ready || op == "interrupt"))
            .ok_or_else(|| ext::error(400, "设备尚未就绪"))?;
        Hub::validate_launch(self.ctx, &link.cap, &op, &args)?;
        if op == "start"
            && !link
                .cap
                .engines
                .iter()
                .any(|engine| args["engine"] == *engine)
        {
            return Err(ext::error(400, "设备不支持此引擎"));
        }
        hub.commit_dispatch(
            tx,
            Dispatch {
                device,
                id: id.clone(),
                op,
                args,
                timeout,
            },
            socket,
            self.call,
        )
        .await?;
        let mut reply = self
            .complete(r, Some(hash), ext::Response::Pending(id))
            .await?;
        if r.op == Op::Start
            && let Some(text) = r.data["prompt"]
                .as_str()
                .map(str::trim)
                .filter(|v| !v.is_empty())
            && let ext::Response::Json(start) = &mut reply
        {
            // Use a new credential check, workflow lock and group exclusion
            // snapshot for the first prompt, exactly like a standalone send.
            let send = Request {
                op: Op::SendCli,
                object: start["key"]
                    .as_str()
                    .ok_or(CoreError::UnknownEffect)?
                    .into(),
                sub: String::new(),
                data: json!({"text":text}),
            };
            let result = Box::pin(self.execute(&send, Some(hash))).await?;
            if !matches!(result,ext::Response::Json(ref v) if v["sent"]==true) {
                return Err(CoreError::UnknownEffect);
            }
            start["promptSent"] = json!(true);
        }
        Ok(reply)
    }

    pub(super) async fn search(&self, op: Op, ticket: &str, hash: &str) -> Result<ext::Response> {
        let input: Value = serde_json::from_str(ticket).map_err(|_| CoreError::Internal)?;
        let store = self.state.store()?;
        self.call.check()?;
        let mut value = if op == Op::Search {
            self.state
                .service::<library::Services>()?
                .search(
                    self.state,
                    self.ctx,
                    input["query"].as_str().ok_or(CoreError::Invalid)?,
                    Some(input["book"].as_str().unwrap_or("")),
                    input["limit"].as_u64().unwrap_or(10) as usize,
                )
                .await?
        } else {
            let config = self.state.service::<memory::Config>()?;
            let result =
                memory::lookup(store, self.ctx, None, &config, "items/recall", &input).await?;
            project_hits(op, result)?
        };
        self.call.check()?;
        let mut tx = store.read(self.ctx).await?;
        tx.external_query(
            &*self.external.reader,
            Some(hash),
            &Request {
                op: Op::Me,
                object: String::new(),
                sub: String::new(),
                data: json!({}),
            },
        )
        .await?;
        value = tx.vault_masks(self.svc.key).await?.mask_deep(&value).0;
        Ok(ext::Response::Json(value))
    }

    // The optional cloud grant must not cost the caller its one-time token
    // when the device pairing limit is reached or directory delivery lags.
    pub(super) async fn offer_linux(&self, v: &mut Value) {
        let issue = async {
            let mut tx = self.write().await?;
            let ticket = tx
                .pairing_code(&format!("{} 云电脑", v["name"].as_str().unwrap_or("")))
                .await?;
            tx.commit().await?;
            let code = devices::confirmed_pairing(self.state.store()?, self.ctx, ticket, self.call)
                .await?;
            let command = core_domain::domains::todos::nex::linux_command(self.svc.origin, &code)?;
            Ok::<_, CoreError>((command, code))
        };
        if let Ok(Ok((command, code))) = timeout(Duration::from_secs(2), issue).await {
            v["linuxInstallCommand"] = json!(command);
            v["linuxPairingCode"] = json!(code);
        }
    }
}

// The underlying unified search also returns owner/CLI metadata. An
// external lookup can open a note or a workspace document, never a source.
fn project_hits(op: Op, mut result: Value) -> Result<Value> {
    let mut projected = Vec::new();
    for hit in result["hits"].as_array().ok_or(CoreError::Internal)? {
        let label = match hit["source"].as_str() {
            Some("kb") if hit["scope"] == "workspace" && hit["generated"] != true => "知识库",
            Some("memory")
                if hit["sensitivity"] == "normal"
                    && matches!(hit["scope"].as_str(), Some("workspace" | "project")) =>
            {
                "笔记"
            }
            _ => continue,
        };
        let id = hit["id"].as_str().ok_or(CoreError::Internal)?;
        if op == Op::Find {
            let date = core_domain::domains::library::matters::format_date(
                hit["updatedAt"].as_i64().ok_or(CoreError::Internal)?,
            );
            projected.push(
                json!({"ref":format!("memory:{id}"),"title":hit["title"],"date":date,
               "source":label,"conclusion":hit["snippet"]}),
            );
        } else {
            let mut out = json!({});
            for field in [
                "id",
                "source",
                "scope",
                "projectKey",
                "kind",
                "title",
                "content",
                "snippet",
                "tags",
                "score",
                "stages",
                "version",
                "updatedAt",
                "bookSlug",
                "pageSlug",
            ] {
                if let Some(value) = hit.get(field) {
                    out[field] = value.clone()
                }
            }
            projected.push(out);
        }
    }
    if op == Op::Find {
        return Ok(json!({"hits":projected,"hint":"使用 open 查看正文"}));
    }
    result["hits"] = Value::Array(projected);
    Ok(result)
}

#[test]
fn external_find_excludes_private_and_source_material() {
    let value = json!({"hits":[
        {"id":"private","scope":"bot","source":"memory","sensitivity":"normal"},
        {"id":"sensitive","scope":"project","source":"memory","sensitivity":"restricted"},
        {"id":"log","source":"message"},
        {"id":"shared","scope":"workspace","source":"kb","title":"shared","snippet":"ok","content":"private","updatedAt":100}
    ]});
    let hits = project_hits(Op::Find, value).unwrap();
    assert_eq!(hits["hits"].as_array().unwrap().len(), 1);
    assert_eq!(hits["hits"][0]["ref"], "memory:shared");
    assert!(!hits.to_string().contains("private"));
}
