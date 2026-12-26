//! Trusted, signed links between G and the selected backend.
use crate::{CoreError,Result,legacy_digest::{hash,canonical},domains::identity::{Key,Proof,envelope}};
use core_wire::{internal::{ROUTE_VERSION,RouteTarget,RouteEnvelope},domains::shared_feishu::*};
use serde::{Serialize,de::DeserializeOwned};
use serde_json::{json,Value};
use uuid::Uuid;

fn bound(path:&str,body:&str)->String{format!("{path}#{}",hash(body))}
pub fn sign<T:Serialize>(key:&Key,target:RouteTarget,epoch:u64,path:&str,data:&T)->Result<Packet>{
 let body=serde_json::to_string(data).map_err(|_|CoreError::Invalid)?;
 let env=envelope(target,epoch,Uuid::new_v4(),None,format!("POST {path}"),&bound(path,&body))?;
 let (envelope,signature)=key.sign(&env)?.encode();
 Ok(Packet{envelope,signature,body})
}
pub fn verify<T:DeserializeOwned>(key:&Key,target:RouteTarget,epoch:u64,path:&str,packet:&Packet)->Result<(RouteEnvelope,T)>{
 let proof=Proof::decode(&packet.envelope,&packet.signature)?;
 let e:RouteEnvelope=serde_json::from_slice(proof.signed().raw).map_err(|_|CoreError::Unauthorized)?;
 key.verify(proof.signed(),&e,target,epoch,&bound(path,&packet.body))?;
 if e.version!=ROUTE_VERSION||e.route!=format!("POST {path}")||e.session_id.is_some()||e.session_version.is_some(){return Err(CoreError::Unauthorized)}
 Ok((e,serde_json::from_str(&packet.body).map_err(|_|CoreError::Invalid)?))
}
pub fn source(scope:&Scope,kind:&str,id:&str)->String {
 hash(&json!([scope.app_id,scope.tenant_key,scope.chat_id,kind,id]).to_string())
}
pub fn digest(d:&Delivery)->String {
 hash(&canonical(&json!([d.destination,d.scope,d.kind,d.message_id,d.event])))
}
pub fn send_digest(s:&Send)->String { hash(&canonical(&json!(s))) }
pub fn code()->Result<String>{
 use base64::{Engine,engine::general_purpose::URL_SAFE_NO_PAD};
 Ok(format!("NEX-{}",URL_SAFE_NO_PAD.encode(crate::domains::identity::random::<18>()?)))
}

pub struct Incoming {
 pub app:String,pub tenant:String,pub chat:String,pub id:String,pub actor:String,pub group:bool,
 pub kind:&'static str,pub event:Value,pub code_hash:Option<String>
}
pub fn field(v:&Value)->Result<&str>{
 v.as_str().filter(|s|!s.trim().is_empty()&&s.len()<=512&&!s.contains('\0')).ok_or(CoreError::Invalid)
}
impl Incoming {
 /// Only called by the authenticated provider adapter. Reject an ambiguous
 /// card action instead of deduplicating based on the clicked button's text.
 pub fn parse(app:&str,raw:&Value,card:bool)->Result<Self>{
 let h=&raw["header"];
 let e=raw.get("event").unwrap_or(raw);
 let expected=if card{"card.action.trigger"}else{"im.message.receive_v1"};
 if h.get("app_id").is_some_and(|v|v!=app)||h.get("event_type").is_some_and(|v|v!=expected){return Err(CoreError::Forbidden)}
 let m=&e["message"];
 let (tenant,actor,chat,id,group,kind)=if card{
 let op=&e["operator"];
 let id=h.get("event_id").or(e.get("event_id")).or(e.get("token")).ok_or(CoreError::Invalid)?;
 (field(&op["tenant_key"])?,field(&op["open_id"])?,field(&e["context"]["open_chat_id"])?,format!("card:{}",field(id)?),false,"card")
 }else{
 let s=&e["sender"];
 if s["sender_type"]!="user"||!matches!(m["chat_type"].as_str(),Some("group"|"p2p")){return Err(CoreError::Forbidden)}
 (field(&s["tenant_key"])?,field(&s["sender_id"]["open_id"])?,field(&m["chat_id"])?,field(&m["message_id"])?.to_owned(),m["chat_type"]=="group","message")
 };
 if h.get("tenant_key").is_some_and(|v|v!=tenant){return Err(CoreError::Forbidden)}
 let mut code_hash=None;
 if !group&&!card&&let Some(s)=m["content"].as_str()&&let Ok(body)=serde_json::from_str::<Value>(s)&&let Some(code)=body["text"].as_str().map(str::trim).filter(|s|s.starts_with("NEX-")){code_hash=Some(hash(code))}
 Ok(Self{app:app.into(),tenant:tenant.into(),chat:chat.into(),actor:actor.into(),id,group,kind,event:e.clone(),code_hash})
 }
}

#[cfg(test)]
mod tests{
 use super::*;
 use core_wire::internal::Target;
 #[test]fn signed_body_epoch_and_direction(){
 let k=Key::new(&[7;32]).unwrap();let t=RouteTarget{wid:Uuid::new_v4(),target:Target::Legacy};
 let mut p=sign(&k,t,1,RECEIVE,&json!({"x":1})).unwrap();
 assert!(verify::<Value>(&k,t,1,RECEIVE,&p).is_ok());
 assert!(verify::<Value>(&k,t,2,RECEIVE,&p).is_err());
 assert!(verify::<Value>(&k,t,1,COMMAND,&p).is_err());
 p.body.push(' ');assert!(verify::<Value>(&k,t,1,RECEIVE,&p).is_err());
 }
}
