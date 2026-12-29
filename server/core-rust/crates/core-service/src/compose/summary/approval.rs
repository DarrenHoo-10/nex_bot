//! Owner-selected auxiliary completion. D09 owns the durable usage intent
//! and its receipt, so the D21 summary reservation must not run here.
use super::*;
use core_domain::domains::approvals::{Completion, CompletionPort, Model, Pending, Prompt};
use core_store::postgres::PgTx;

fn selected(c: &models::ModelConfig) -> Model {
    Model {
        connection_id: c.selection.connection_id.clone(),
        model: c.selection.model.clone(),
        version: c.version,
        context_window: c.context_window,
        max_output: c.max_output_tokens,
    }
}

async fn config<M: Send>(
    tx: &mut PgTx<M>,
    cipher: &WorkspaceCipher,
    network: &Network,
    selection: &Value,
) -> Result<Option<models::ModelConfig>> {
    let owner = Bot {
        id: "",
        connection: None,
        external: false,
    };
    let default = json!({});
    let input = if selection.is_null() {
        &default
    } else {
        selection
    };
    match tx.task_model(cipher, &owner, None, Some(input)).await {
        Ok(c)
            if selected(&c).matches(selection)
                && !c.api_key.trim().is_empty()
                && c.context_window > 256
                && c.max_output_tokens > 0
                && completion_url(&c.selection.provider, &c.selection.endpoint, network)
                    .is_ok() =>
        {
            Ok(Some(c))
        }
        Ok(_) | Err(CoreError::Legacy { status: 400, .. }) => Ok(None),
        Err(e) => Err(e),
    }
}

pub(in crate::compose) async fn resolve<M: Send>(
    tx: &mut PgTx<M>,
    cipher: &WorkspaceCipher,
    network: &Network,
    selection: &Value,
) -> Result<Option<Model>> {
    Ok(config(tx, cipher, network, selection)
        .await?
        .as_ref()
        .map(selected))
}

impl CompletionPort for Summary {
    fn complete<'a>(&'a self, request: &'a Prompt) -> Pending<'a, Completion> {
        Box::pin(async move {
            let m = &request.model;
            let selection = json!({"connectionId":m.connection_id, "model":m.model});
            let c = {
                let mut read = self.store.read(&self.job).await?;
                config(&mut read, &self.cipher, &self.network, &selection)
                    .await?
                    .filter(|c| selected(c) == *m)
                    .ok_or(CoreError::Conflict)?
            };
            let anthropic = c.selection.provider == "anthropic";
            let url = completion_url(&c.selection.provider, &c.selection.endpoint, &self.network)?;
            let http = provider::client(&self.network, &url, Purpose::List).await?;
            let mut payload = build_payload(
                anthropic,
                &m.model,
                &request.instruction,
                &request.content,
                request.max_output,
            );
            let name = m
                .model
                .rsplit('/')
                .next()
                .unwrap_or_default()
                .to_ascii_lowercase();
            let low = name == "minimax-m3.1-flash"
                || if anthropic {
                    [
                        "claude-3-7",
                        "claude-sonnet-4",
                        "claude-opus-4",
                        "claude-haiku-4",
                        "claude-4",
                    ]
                    .iter()
                    .any(|prefix| name.starts_with(prefix))
                } else {
                    prefers_max_completion_tokens(&name)
                        || ["gpt-5", "gpt-6"].iter().any(|prefix| {
                            name.strip_prefix(prefix)
                                .is_some_and(|tail| tail.is_empty() || tail.starts_with(['-', '.']))
                        })
                };
            if low {
                if anthropic {
                    payload["output_config"] = json!({"effort":"low"});
                } else {
                    payload["reasoning_effort"] = json!("low");
                }
            }
            let prepared = build_request(&http, url, anthropic, &c.api_key, &payload)?;
            drop(c);
            if self.store.revoked().is_cancelled() {
                return Err(CoreError::StaleFence);
            }
            let (output, usage) = match send_once(http, prepared, anthropic).await {
                SendOutcome::NotSent(e) | SendOutcome::Failed(e) => return Err(e),
                SendOutcome::Unknown => return Err(CoreError::UnknownEffect),
                SendOutcome::Invalid(usage) => (String::new(), usage),
                SendOutcome::Succeeded(text, usage) => (text, usage),
            };
            Ok(Completion {
                output,
                input: usage.input.unwrap_or(0),
                output_tokens: usage.output.unwrap_or(0),
                cache_read: usage.read.unwrap_or(0),
                cache_write: usage.write.unwrap_or(0),
            })
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{Json, Router, routing::post};
    use core_store::postgres::fixture::{call, isolated};
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[tokio::test]
    async fn review_model_is_pinned_to_the_owner_connection_and_sends_once() {
        isolated(|db| async move {
            let store=db.store().await;
            let (ctx,_)=core_store::test_support::workspace(db.wid,1);
            let f=ctx.claim(&store,&call()).await.unwrap();
            let cipher=Arc::new(WorkspaceCipher::from_root(&[7;32],None).unwrap());
            let listener=tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let url=format!("http://{}",listener.local_addr().unwrap());
            let secret=cipher.encrypt("fixture-model-key").unwrap();
            db.seed(&store,&ctx,&f,&format!("INSERT INTO app.sync_head(wid) VALUES(app.current_wid());
            INSERT INTO app.users VALUES(app.current_wid(),'local-owner','active');
            INSERT INTO app.memberships VALUES(app.current_wid(),'personal','local-owner','active');
            INSERT INTO app.secrets(wid,id,ciphertext) VALUES(app.current_wid(),'k','{secret}');
            INSERT INTO app.model_connections(wid,id,workspace_id,owner_user_id,display_name,provider_id,endpoint,credential_ref,default_model,status,created_at,enabled,is_default,sort_order)
            VALUES(app.current_wid(),'default','personal','local-owner','Test','openai','{url}','k','gpt-5','active',1,true,true,1);")).await;
            let calls=Arc::new(AtomicUsize::new(0));
            let hit=calls.clone();
            let router=Router::new().route("/v1/chat/completions",post(move |Json(body): Json<Value>|{
                hit.fetch_add(1,Ordering::SeqCst);
                async move {
                    assert_eq!(body["model"],"gpt-5");
                    assert_eq!(body["reasoning_effort"],"low");
                    assert_eq!(body["max_tokens"],256);
                    assert_eq!(body["messages"][0]["content"],"rules");
                    assert!(body.get("tools").is_none());
                    Json(json!({"choices":[{"finish_reason":"stop","message":{"role":"assistant","content":"decision"}}],
                        "usage":{"prompt_tokens":23,"completion_tokens":3}}))
                }
            }));
            let server=tokio::spawn(async move{axum::serve(listener,router).await.unwrap()});
            let mut tx=store.read(&ctx).await.unwrap();
            let model=resolve(&mut tx,&cipher,&Network::Local,&Value::Null).await.unwrap().unwrap();
            assert!(resolve(&mut tx,&cipher,&Network::Public{exceptions:vec![]},&Value::Null).await.unwrap().is_none());
            drop(tx);
            let port=Summary::new(store.clone(),ctx.clone(),cipher,Network::Local);
            let req=Prompt{instruction:"rules".into(),content:"{}".into(),model,max_output:256,reserved:300};
            let response=CompletionPort::complete(&port,&req).await.unwrap();
            assert_eq!((response.output.as_str(),response.input,response.output_tokens),("decision",23,3));
            db.seed(&store,&ctx,&f,"UPDATE app.model_connections SET version=version+1 WHERE id='default'").await;
            assert!(CompletionPort::complete(&port,&req).await.is_err());
            assert_eq!(calls.load(Ordering::SeqCst),1);
            server.abort();
        }).await;
    }
}
