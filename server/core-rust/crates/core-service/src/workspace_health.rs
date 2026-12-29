//! Independent, signed, read-only W measurement. No user impersonation or
//! mutation is needed to prove the current fence and primary projections.
use axum::{
    Json, Router,
    body::Bytes,
    extract::{DefaultBodyLimit, State},
    http::{HeaderMap, StatusCode, Uri},
    routing::post,
};
use core_domain::{
    access::{WorkspaceContext, WriteFence},
    domains::identity::{Key, Proof, now},
    site::proof::{WorkspaceCheck, sign_workspace},
};
use core_store::{Store, postgres::PgStore};
use core_wire::{
    domains::identity::{ENVELOPE, SIGNATURE},
    health::{Fence, SignedReply, WORK_PATH, WorkReply},
};
use std::{
    collections::BTreeMap,
    sync::{Arc, Mutex},
};
use uuid::Uuid;
pub struct Service {
    pub boot: Uuid,
    pub reaper: Arc<core_runner::supervisor::Reaper>,
    pub base: String,
    pub store: PgStore,
    pub context: WorkspaceContext,
    pub fence: WriteFence,
    pub key: Key,
    pub core_id: String,
    pub release: String,
    pub allowed: Box<dyn Fn() -> bool + Send + Sync>,
}

struct Guarded {
    service: Service,
    requests: Mutex<BTreeMap<Uuid, i64>>,
}
impl Service {
    pub fn router(self) -> Router {
        Router::new()
            .route(WORK_PATH, post(measure))
            .layer(DefaultBodyLimit::max(2048))
            .with_state(Arc::new(Guarded {
                service: self,
                requests: Mutex::default(),
            }))
    }
}
const DENIED: StatusCode = StatusCode::FORBIDDEN;
const BUSY: StatusCode = StatusCode::SERVICE_UNAVAILABLE;
async fn measure(
    State(g): State<Arc<Guarded>>,
    uri: Uri,
    headers: HeaderMap,
    raw: Bytes,
) -> Result<Json<SignedReply>, StatusCode> {
    let s = &g.service;
    let f = &s.fence;
    if uri.query().is_some()
        || headers.contains_key("cookie")
        || headers.contains_key("authorization")
        || !(s.allowed)()
    {
        return Err(DENIED);
    }
    let one = |name: &'static str| {
        let mut h = headers.get_all(name).iter();
        let val = h.next().ok_or(DENIED)?.to_str().map_err(|_| DENIED)?;
        if h.next().is_some() {
            return Err(DENIED);
        }
        Ok(val)
    };
    let proof = Proof::decode(one(ENVELOPE)?, one(SIGNATURE)?).map_err(|_| DENIED)?;
    let scope = WorkspaceCheck {
        boot: s.boot,
        wid: f.wid(),
        cut_id: f.cut_id(),
        epoch: f.cut_epoch(),
        release: &s.release,
    };
    let (env, round) = scope
        .authenticate(&s.key, &proof, &raw)
        .map_err(|_| DENIED)?;
    {
        let mut seen = g.requests.lock().map_err(|_| BUSY)?;
        let at = now();
        seen.retain(|_, deadline| *deadline > at);
        if seen.len() >= 4096 || env.deadline <= at || seen.contains_key(&env.request_id) {
            return Err(DENIED);
        }
        seen.insert(env.request_id, env.deadline);
    }
    let before = s.reaper.workspace_children(&s.base).map_err(|_| BUSY)?;
    s.store.validate(&s.context, f).await.map_err(|_| BUSY)?;
    s.store
        .read(&s.context)
        .await
        .map_err(|_| BUSY)?
        .primary_online()
        .await
        .map_err(|_| BUSY)?;
    s.store.validate(&s.context, f).await.map_err(|_| BUSY)?;
    if !(s.allowed)() {
        return Err(DENIED);
    }
    let reply = WorkReply {
        round,
        workspace_children: before.1,
        version: 1,
        cut_id: f.cut_id(),
        cut_epoch: f.cut_epoch(),
        release: s.release.clone(),
        request_id: env.request_id,
        observed_ms: now(),
        pid: std::process::id(),
        wid: f.wid(),
        core_id: s.core_id.clone(),
        fence: Fence {
            epoch: f.epoch(),
            owner_boot: f.owner_boot(),
        },
    };
    let signed = sign_workspace(&s.key, &env, &reply).map_err(|_| DENIED)?;
    // Even an exit followed by a spawn with the same PID changes the
    // generation. Check it after signing to cover the entire observation.
    let (generation, children) = s.reaper.workspace_children(&s.base).map_err(|_| BUSY)?;
    if generation != before.0 || children != reply.workspace_children || now() >= env.deadline {
        return Err(BUSY);
    }
    Ok(Json(signed))
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{
        body::{Body, to_bytes},
        http::Request,
    };
    use core_domain::site::proof::{private_request, verify};
    use core_store::postgres::fixture::{call, isolated};
    use core_wire::{
        health::Query,
        internal::{RouteTarget, Target},
    };
    use tower::ServiceExt;
    #[tokio::test]
    async fn workspace_site_read_needs_live_projection_and_rejects_reuse_and_loss_of_authority() {
        isolated(|db|async move{
            let store=db.store().await;
            let ctx=core_store::test_support::workspace(db.wid,1).0;
            let f=ctx.claim(&store,&call()).await.unwrap();
            let key=Key::new(&[21;32]).unwrap();
            let release="b".repeat(64);
            let boot=Uuid::new_v4();
            let reaper=Arc::new(core_runner::supervisor::Reaper::new().unwrap());
            let round=core_wire::health::children::Round{boot,request_id:Uuid::new_v4(),sample_id:Some(Uuid::new_v4())};
            let router=Service{boot,base:core_domain::site::DRILL.into(),reaper:reaper.clone(),store:store.clone(),context:ctx.clone(),fence:f.clone(),key:key.clone(),core_id:"test".into(),
                release:release.clone(),allowed:Box::new(||true)}.router();
            let request=||{
                let q=Query{workspace:Some(round),version:1,cut_id:db.cut,cut_epoch:1,release:release.clone(),request_id:Uuid::new_v4()};
                private_request(&q,RouteTarget{target:Target::Workspace,wid:db.wid}).unwrap()
            };
            let send=|env:&core_wire::internal::RouteEnvelope,data:&[u8]|{
                let (raw,mac)=key.sign(env).unwrap().encode();
                router.clone().oneshot(Request::post(WORK_PATH).header(ENVELOPE,raw).header(SIGNATURE,mac).body(Body::from(data.to_vec())).unwrap())
            };
            let (env,data)=request();
            assert_eq!(send(&env,&data).await.unwrap().status(),BUSY);
            db.seed(&store,&ctx,&f,"INSERT INTO app.sync_head(wid,boot_id) VALUES(app.current_wid(),gen_random_uuid());
              INSERT INTO app.users(wid,id,status) VALUES(app.current_wid(),'local-owner','active');
              INSERT INTO app.memberships(wid,workspace_id,user_id,status) VALUES(app.current_wid(),'personal','local-owner','active')").await;
            let (env,data)=request();
            let response=send(&env,&data).await.unwrap();
            assert_eq!(response.status(),200);
            let bytes=to_bytes(response.into_body(),4096).await.unwrap();
            let signed:WorkReply=verify(&key,&env,&bytes).unwrap();
            assert!(signed.round==round);
            assert!(signed.workspace_children.is_none());
            assert_eq!((signed.request_id,signed.fence.owner_boot,signed.fence.epoch),(env.request_id,f.owner_boot(),f.epoch()));
            assert_eq!(send(&env,&data).await.unwrap().status(),DENIED);
            db.phase("FROZEN").await;
            let (env,data)=request();
            assert_eq!(send(&env,&data).await.unwrap().status(),BUSY);
            reaper.shutdown().await;
        }).await;
    }
}
