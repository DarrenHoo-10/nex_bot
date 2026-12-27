use super::*;
use crate::{composition::ExternalRuntime, domains::external_bots::External};
use core_domain::{
    access::{Grant, GrantVerifier, Principal, SignedEnvelope, Verification},
    domains::external_bots::{
        net,
        organizer::{Check, Domain, Material, Source, Sources},
    },
    ports::Authorize,
};
use core_store::domains::runtime::bridge::OrganizerSources;
use core_wire::{
    internal::{ROUTE_VERSION, RouteEnvelope, RouteTarget, Target},
    public::RouteId,
};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use tokio_util::sync::CancellationToken;

struct Owner {
    domain: Domain,
    allowed: AtomicBool,
    body_reads: AtomicUsize,
}
impl Owner {
    fn new(domain: Domain) -> Arc<Self> {
        Arc::new(Self {
            domain,
            allowed: true.into(),
            body_reads: 0.into(),
        })
    }
    fn data(&self) -> Material {
        Material {
            instruction: "read".into(),
            content: self.domain.name().to_owned(),
        }
    }
}
impl Sources<PgWrite> for Owner {
    fn current<'a>(
        &'a self,
        _: &'a mut PgWrite,
        _: &'a str,
        s: &'a Source,
        digest: &'a str,
    ) -> Pending<'a, bool> {
        Box::pin(async move {
            assert_eq!(s.domain, self.domain);
            Ok(self.allowed.load(Ordering::Relaxed) && digest == self.data().digest())
        })
    }
    fn material<'a>(
        &'a self,
        _: &'a mut PgWrite,
        _: &'a str,
        _: &'a Source,
    ) -> Pending<'a, Option<Material>> {
        Box::pin(async move {
            self.body_reads.fetch_add(1, Ordering::Relaxed);
            Ok(Some(self.data()))
        })
    }
    fn apply<'a>(
        &'a self,
        _: &'a mut PgWrite,
        _: &'a str,
        s: &'a Source,
        _: &'a Value,
    ) -> Pending<'a, Check> {
        Box::pin(async move {
            assert_eq!(s.domain, self.domain);
            assert!(self.allowed.load(Ordering::Relaxed));
            Ok(Check::Applied)
        })
    }
}
struct Actor(WorkspaceId);
impl GrantVerifier for Actor {
    async fn verify(&self, req: Verification<'_>, _: &Call) -> Result<Grant> {
        Ok(req.grant(
            RouteTarget {
                wid: self.0,
                target: Target::Workspace,
            },
            Principal::ExternalBot("b".into()),
            Default::default(),
            1,
            None,
        ))
    }
}
struct Offline;
impl net::Transport for Offline {
    fn resolve<'a>(&'a self, _: &'a str) -> Pending<'a, Vec<std::net::IpAddr>> {
        Box::pin(async { Err(CoreError::Forbidden) })
    }
    fn fetch<'a>(&'a self, _: net::Fetch<'a>) -> Pending<'a, net::Received> {
        Box::pin(async { Err(CoreError::Forbidden) })
    }
    fn post<'a>(&'a self, _: net::Post<'a>) -> Pending<'a, u16> {
        Box::pin(async { Err(CoreError::Forbidden) })
    }
}

#[tokio::test]
async fn workspace_routes_same_id_by_domain_and_rejects_stale_or_revoked_material() {
    isolated(|db|async move{
 let store=db.store().await;
 let raw=serde_json::to_vec(&RouteEnvelope{version:ROUTE_VERSION,wid:db.wid,target:Target::Workspace,route:"POST /fixture".into(),session_id:None,
 session_version:None,cut_epoch:1,request_id:uuid::Uuid::new_v4(),deadline:i64::MAX,nonce:"test".into()}).unwrap();
 let ctx=Actor(db.wid).check(SignedEnvelope{raw:&raw,signature:b"fixture"},"POST",RouteId("/fixture"),&call()).await.unwrap();
 let fence=ctx.claim(&store,&call()).await.unwrap();
 db.seed(&store,&ctx,&fence,FIXTURE).await;
 let library=Owner::new(Domain::Library);
 let memory=Owner::new(Domain::Memory);
 let state=|wid|AppState::locked(CancellationToken::new()).with_external_runtime(wid,ExternalRuntime{
    bridge:bridge(), organizers:OrganizerSources{library:library.clone(),memory:memory.clone()},
    transport:Box::new(Offline),origin:"https://test.example".into(),groups:None,
 });
 let actual=state(db.wid).service::<External>().unwrap();
 let other=state(uuid::Uuid::new_v4()).service::<External>().unwrap();
 for (n,owner) in [(1_i64,&library),(2,&memory)]{
   db.seed(&store,&ctx,&fence,&format!("INSERT INTO app.organizer_requests(wid,serial,domain,bot_id,source_id,version,material_hash,instruction_hash,parts,tokens,status)
       VALUES(app.current_wid(),{n},'{}','b','same',7,'{}',repeat('a',64),1,10,'waiting')",owner.domain.name(),owner.data().digest())).await;
 }
 let mut tx=store.write(&ctx,&fence).await.unwrap();
 tx.lock_workflow().await.unwrap();
 for owner in [&library,&memory]{
   let source=Source{domain:owner.domain,id:"same".into(),version:7};
   let hash=owner.data().digest();
   let bound=actual.port.organizer(owner.domain).unwrap();
   assert!(bound.current(&mut tx,"b",&source,&hash).await.unwrap());
   assert!(!bound.current(&mut tx,"b",&source,&"0".repeat(64)).await.unwrap());
   assert!(!bound.current(&mut tx,"b",&Source{version:6,..source.clone()},&hash).await.unwrap());
   assert_eq!(owner.body_reads.load(Ordering::Relaxed),0);
   assert!(other.port.organizer(owner.domain).unwrap().current(&mut tx,"b",&source,&hash).await.is_err());
   assert!(bound.current(&mut tx,"other",&source,&hash).await.is_err());
   assert_eq!(bound.material(&mut tx,"b",&source).await.unwrap().unwrap().content,owner.domain.name());
   assert!(matches!(bound.apply(&mut tx,"b",&source,&json!({})).await.unwrap(),Check::Applied));
   owner.allowed.store(false,Ordering::Relaxed);
   assert!(!bound.current(&mut tx,"b",&source,&hash).await.unwrap());
   assert!(bound.material(&mut tx,"b",&source).await.unwrap().is_none());
   assert!(matches!(bound.apply(&mut tx,"b",&source,&json!({})).await.unwrap(),Check::Dropped));
   assert_eq!(owner.body_reads.load(Ordering::Relaxed),1);
 }
 }).await;
}
