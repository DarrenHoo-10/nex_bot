use crate::http::{self, ApiError, LegacyJson, Required};
use axum::{extract::State, response::Response};
use core_domain::{
    access::{Principal, WorkspaceContext, WriteFence},
    domains::identity::{Pending, error},
};
use core_store::{Store, WriteTx, postgres::PgWrite};
use core_wire::public::LegacyResponse;
use serde_json::{Value, json};
use std::sync::Arc;

/// D06 owns bot_custom_avatars and checks references before deleting a file.
pub trait CustomAvatars: Send + Sync {
    fn dimensions<'a>(
        &'a self,
        tx: &'a mut PgWrite,
        id: &'a str,
    ) -> Pending<'a, Option<(u32, u32)>>;
    fn remove_unused<'a>(&'a self, tx: &'a mut PgWrite, id: &'a str) -> Pending<'a, ()>;
}
pub struct Avatars(pub Arc<dyn CustomAvatars>);

pub(super) async fn update(
    State(state): State<http::AppState>,
    Required(ctx): Required<WorkspaceContext>,
    Required(fence): Required<WriteFence>,
    input: LegacyJson<Value>,
) -> std::result::Result<Response, ApiError> {
    if !matches!(ctx.principal(),Principal::User(id) if id=="local-owner") {
        return Err(error(403, "仅本人可更换账号头像").into());
    }
    let data = input.value;
    let a = &data["appearance"];
    let id = a["id"].as_str().unwrap_or_default();
    let kind = match a["kind"].as_str() {
        Some("preset")
            if matches!(
                id,
                "shades" | "cap" | "hoops" | "beanie" | "breeze" | "beat"
            ) =>
        {
            "preset"
        }
        Some("custom")
            if (8..=64).contains(&id.len())
                && id
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_') =>
        {
            "custom"
        }
        _ => return Err(error(400, "请选择有效的头像").into()),
    };
    if data.get("animated").is_some_and(|v| !v.is_boolean()) {
        return Err(error(400, "头像动效设置无效").into());
    }
    let mut tx = state.store()?.write(&ctx, &fence).await?;
    let version = data["version"].as_i64().unwrap_or(-1);
    let appearance = json!({"kind":kind,"id":id});
    let old = tx.replace_user_avatar(&appearance, version).await?;
    if kind == "custom" {
        match state
            .service::<Avatars>()?
            .0
            .dimensions(&mut tx, id)
            .await?
        {
            None => return Err(error(400, "自定义头像不存在或已过期，请重新上传").into()),
            Some((0, _) | (_, 0)) => return Err(error(400, "头像图片无效，请重新选择").into()),
            Some((w, h)) if u64::from(w) * u64::from(h) > 40_000_000 => {
                return Err(error(400, "图片分辨率过高，请缩小后再试").into());
            }
            _ => {}
        }
    }
    if let Some(old) = old.filter(|s| s != id) {
        state
            .service::<Avatars>()?
            .0
            .remove_unused(&mut tx, &old)
            .await?
    }
    tx.commit().await?;
    Ok(http::legacy(LegacyResponse {
        status: 200,
        body: json!({"appearance":appearance,"animated":true,"version":version+1}),
    }))
}
