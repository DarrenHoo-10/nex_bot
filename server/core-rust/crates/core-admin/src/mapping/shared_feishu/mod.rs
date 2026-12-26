use crate::import::{Column,Disposition,Kind,Mapping};
const fn optional(name:&'static str,kind:Kind)->Column {Column{nullable:true,..Column::new(name,kind)}}
pub const TABLES:&[Mapping]=&[
Mapping{disposition:Disposition::Split,filter:|r|Ok(crate::mapping::shared_feishu::shared(r)?),..Mapping::copy("personal_feishu_apps","control.shared_feishu_apps",&["connector_id"],&[
Column::new("connector_id",Kind::Text),
Column::new("app_id",Kind::Text),
Column::new("brand",Kind::Text),
Column::new("app_secret",Kind::Ciphertext),
optional("owner_open_id",Kind::Text),
optional("bind_code",Kind::Text),
optional("bind_expires_at",Kind::Integer),
Column::new("bot_id",Kind::Text),
optional("bot_open_id",Kind::Text),
optional("user_token",Kind::Ciphertext),
Column::new("user_scopes_json",Kind::Text),
optional("user_token_expires_at",Kind::Integer),
Column::new("connection",Kind::Text),
optional("error",Kind::Text),
Column::new("created_at",Kind::Integer),
optional("bot_name",Kind::Text),
optional("bot_avatar",Kind::Text),
Column::new("profile_revision",Kind::Integer),
optional("profile_status",Kind::Text)])},
Mapping::copy("feishu_account_bindings","control.feishu_account_bindings",&["app_id","tenant_key","open_id"],&[
Column::new("app_id",Kind::Text),
Column::new("tenant_key",Kind::Text),
Column::new("open_id",Kind::Text),
Column::new("issuer",Kind::Text),
Column::new("subject",Kind::Text),
Column::new("enabled",Kind::Boolean),
Column::new("version",Kind::Integer)]),
Mapping::copy("feishu_account_codes","control.feishu_account_codes",&["code_hash"],&[
Column::new("code_hash",Kind::Text),
Column::new("app_id",Kind::Text),
Column::new("issuer",Kind::Text),
Column::new("subject",Kind::Text),
Column::new("expires_at",Kind::Integer),
optional("consumed_at",Kind::Integer)]),
Mapping{defaults:&["version"],..Mapping::copy("feishu_group_claims","control.feishu_group_claims",&["app_id","tenant_key","chat_id"],&[
Column::new("app_id",Kind::Text),
Column::new("tenant_key",Kind::Text),
Column::new("chat_id",Kind::Text),
Column::new("issuer",Kind::Text),
Column::new("subject",Kind::Text),
Column::new("actor_open_id",Kind::Text),
Column::new("enabled",Kind::Boolean)])},
Mapping::copy("feishu_group_members","control.feishu_group_members",&["app_id","tenant_key","chat_id","open_id"],&[
Column::new("app_id",Kind::Text),
Column::new("tenant_key",Kind::Text),
Column::new("chat_id",Kind::Text),
Column::new("open_id",Kind::Text),
Column::new("seen_at",Kind::Integer)]),
Mapping{defaults:&["target_wid","identity_version","kind","next_at","receipt_id","digest"],..Mapping::copy("feishu_router_inbox","control.feishu_router_inbox",&["app_id","tenant_key","chat_id","message_id"],&[
Column::new("app_id",Kind::Text),
Column::new("tenant_key",Kind::Text),
Column::new("message_id",Kind::Text),
Column::new("chat_id",Kind::Text),
Column::new("payload",Kind::Text),
Column::new("state",Kind::Text),
optional("target_issuer",Kind::Text),
optional("target_subject",Kind::Text),
optional("binding_version",Kind::Integer),
optional("actor_open_id",Kind::Text)])},
];

// A frozen import uses exactly one configuration for both projections.
// The importer must explicitly opt out if no channel is shared.
static APP: std::sync::OnceLock<Option<String>>=std::sync::OnceLock::new();
pub fn configure(app: Option<String>)->crate::import::Result<()> {
 if app.as_ref().is_some_and(|s|s.trim().is_empty()) {return Err(crate::import::Error::Mapping)}
 if APP.get_or_init(||app.clone())!=&app {return Err(crate::import::Error::Mapping)}
 Ok(())
}
pub(super) fn shared(r:crate::import::RowView<'_>)->crate::import::Result<bool>{
 use crate::import::{Error,Value};
 let Value::Text(id)=r.get("app_id")? else{return Err(Error::Invalid)};
 Ok(APP.get().ok_or(Error::Mapping)?.as_ref()==Some(id))
}
