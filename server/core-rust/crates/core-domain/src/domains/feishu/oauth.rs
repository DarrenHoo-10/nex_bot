use super::*;
use crate::domains::{
    identity::{now, random},
    shared_feishu::{
        field,
        transport::{Credentials, client},
    },
};
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use std::io::Write;

pub fn scan_token() -> Result<String> {
    crate::site::account::try_routed(URL_SAFE_NO_PAD.encode(random::<16>()?))
}
fn scopes() -> Result<Value> {
    serde_json::from_str(include_str!("lark-scopes.json")).map_err(|_| CoreError::Internal)
}
fn registration_url(raw: &str, name: &str) -> Result<String> {
    if !official(raw, false) {
        return Err(CoreError::Forbidden);
    }
    let mut url = Url::parse(raw).map_err(|_| CoreError::Invalid)?;
    let options = json!({"scopes":scopes()?["scopes"],"events":{"items":{"tenant":["im.message.receive_v1","im.chat.member.bot.added_v1","im.chat.member.bot.deleted_v1"]}},"callbacks":{"items":["card.action.trigger"]}});
    let mut gzip = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
    gzip.write_all(options.to_string().as_bytes())
        .map_err(|_| CoreError::Internal)?;
    let encoded = URL_SAFE_NO_PAD.encode(gzip.finish().map_err(|_| CoreError::Internal)?);
    url.query_pairs_mut().extend_pairs([
        ("from", "sdk"),
        ("source", "node-sdk/nexbot"),
        ("tp", "sdk"),
        ("name", name),
        ("desc", "NexBot 个人助手"),
        ("addons", &encoded),
        ("createOnly", "true"),
    ]);
    Ok(url.into())
}
pub async fn json_response(request: reqwest::RequestBuilder) -> Result<Value> {
    let response = request
        .send()
        .await
        .map_err(crate::domains::shared_feishu::transport::dispatch_error)?;
    if response.status().as_u16() == 429 {
        return Err(CoreError::Busy);
    }
    if response.status().is_server_error() {
        return Err(CoreError::UnknownEffect);
    }
    response.json().await.map_err(|_| CoreError::UnknownEffect)
}
pub async fn advance(
    flow: &Flow,
    app: Option<&Credentials>,
    existing: &Value,
    name: &str,
) -> Result<Step> {
    let registration = flow.kind == "register";
    let data = flow.payload.clone().unwrap_or_default();
    let lark = data["lark"] == true || app.is_some_and(|a| a.brand == "lark");
    let accounts = if lark {
        "https://accounts.larksuite.com"
    } else {
        "https://accounts.feishu.cn"
    };
    let http = client()?;
    if flow.expires.is_some_and(|t| t <= now()) {
        return Err(error("设备授权已过期，请重新发起"));
    }
    if flow.payload.is_none() {
        let start = if registration {
            let endpoint = format!("{accounts}/oauth/v1/app/registration");
            #[cfg(feature = "test-support")]
            let endpoint = crate::domains::shared_feishu::transport::fixture::registration()
                .unwrap_or(endpoint);
            http.post(endpoint).form(&[
                ("action", "begin"),
                ("archetype", "PersonalAgent"),
                ("auth_method", "client_secret"),
                ("request_user_info", "open_id"),
            ])
        } else {
            let app = app.ok_or(CoreError::Forbidden)?;
            let manifest = scopes()?;
            let mut user = existing.as_array().cloned().unwrap_or_default();
            for s in manifest["scopes"]["user"]
                .as_array()
                .into_iter()
                .flatten()
                .chain([&json!("offline_access")])
            {
                if !user.contains(s) {
                    user.push(s.clone())
                }
            }
            http.post(format!("{accounts}/oauth/v1/device_authorization"))
                .basic_auth(&app.app, Some(app.secret.as_str()))
                .form(&[(
                    "scope",
                    user.iter().map(value).collect::<Vec<_>>().join(" "),
                )])
        };
        let v = json_response(start).await?;
        let code = field(&v["device_code"])?;
        let url = v["verification_uri_complete"]
            .as_str()
            .or(v["verification_uri"].as_str())
            .ok_or(CoreError::Invalid)?;
        let url = if registration {
            registration_url(url, name)?
        } else {
            url.to_owned()
        };
        let seconds = number(&v["expires_in"])
            .unwrap_or(if registration { 600 } else { 300 })
            .clamp(0, if registration { 900 } else { 86400 });
        let delay = number(&v["interval"]).unwrap_or(5).clamp(1, 60) * 1000;
        return Ok(Step::Wait {
            payload: json!({"code":code,"lark":lark,"delay":delay}),
            url: Some(url),
            until: now() + seconds * 1000,
            delay,
        });
    }
    let code = field(&data["code"])?;
    let v = if registration {
        json_response(
            http.post(format!("{accounts}/oauth/v1/app/registration"))
                .form(&[("action", "poll"), ("device_code", code)]),
        )
        .await?
    } else {
        let a = app.ok_or(CoreError::Forbidden)?;
        exchange(
            a,
            json!({"grant_type":"urn:ietf:params:oauth:grant-type:device_code","device_code":code}),
        )
        .await?
    };
    let switch = registration && !lark && v["user_info"]["tenant_brand"] == "lark";
    if switch || matches!(value(&v["error"]), "slow_down" | "authorization_pending") {
        let mut delay = number(&data["delay"]).unwrap_or(5000);
        if v["error"] == "slow_down" {
            delay = (delay + 5000).min(60000)
        }
        return Ok(Step::Wait {
            payload: json!({"code":code,"lark":lark||switch,"delay":delay}),
            url: None,
            until: flow.expires.ok_or(CoreError::Invalid)?,
            delay,
        });
    }
    if registration {
        return Ok(Step::Registered {
            app: field(&v["client_id"])?.into(),
            secret: field(&v["client_secret"])?.into(),
            brand: if lark { "lark".into() } else { "feishu".into() },
            owner: v["user_info"]["open_id"].as_str().map(str::to_owned),
        });
    }
    let a = app.ok_or(CoreError::Forbidden)?;
    let grant = grant(&v, None)?;
    let user = json_response(
        http.get(format!("{}/open-apis/authen/v1/user_info", a.origin()?))
            .bearer_auth(value(&grant["accessToken"])),
    )
    .await?;
    Ok(Step::Authorized {
        actor: field(&user["data"]["open_id"])?.into(),
        grant,
    })
}
pub async fn exchange(app: &Credentials, mut params: Value) -> Result<Value> {
    params["client_id"] = app.app.clone().into();
    params["client_secret"] = app.secret.as_str().into();
    json_response(
        client()?
            .post(format!("{}/open-apis/authen/v2/oauth/token", app.origin()?))
            .json(&params),
    )
    .await
}
pub fn grant(v: &Value, previous: Option<&str>) -> Result<Value> {
    let token = v["access_token"]
        .as_str()
        .filter(|t| !t.is_empty())
        .ok_or_else(|| match value(&v["error"]) {
            "invalid_grant" => CoreError::Unauthorized,
            "access_denied" if previous.is_none() => CoreError::Unauthorized,
            _ => CoreError::UnknownEffect,
        })?;
    let refresh = v["refresh_token"]
        .as_str()
        .filter(|s| !s.is_empty())
        .or(previous)
        .unwrap_or_default();
    let scopes: Vec<&str> = value(&v["scope"])
        .split(|c: char| c.is_whitespace() || c == '+')
        .filter(|s| !s.is_empty())
        .collect();
    Ok(
        json!({"accessToken":token,"refreshToken":refresh,"expiresAt":now()+number(&v["expires_in"]).unwrap_or(7200).clamp(0,31536000)*1000,"refreshExpiresAt":now()+number(&v["refresh_token_expires_in"]).unwrap_or(604800).clamp(0,31536000)*1000,"scope":scopes}),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn token_outage_is_not_a_login_rejection() {
        assert!(matches!(
            grant(&json!({"error":"access_denied"}), Some("saved")),
            Err(CoreError::UnknownEffect)
        ));
        assert!(matches!(
            grant(&json!({"error":"invalid_grant"}), Some("saved")),
            Err(CoreError::Unauthorized)
        ));
        assert!(matches!(
            grant(&json!({"error":"server_error"}), None),
            Err(CoreError::UnknownEffect)
        ));
        assert!(matches!(
            grant(&json!({"error":"invalid_grant"}), None),
            Err(CoreError::Unauthorized)
        ));
    }
}
