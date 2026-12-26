use super::*;
const STALE: &str = "修复确认已失效，请刷新后重试";
fn active(v: &Value) -> bool {
    matches!(
        v["phase"].as_str(),
        Some("checking" | "downloading" | "installing" | "restarting")
    )
}
fn failed(v: &mut Value, reason: &str) {
    v["phase"] = json!("failed");
    v["error"] = json!(reason);
    v["updatedAt"] = json!(now_ms())
}
fn current(v: Option<Value>, refresh: bool) -> Option<Value> {
    let mut v = v?;
    let elapsed = now_ms().saturating_sub(v["updatedAt"].as_i64().unwrap_or_default());
    if !active(&v) && (refresh || elapsed > 600000) {
        return None;
    }
    if v["phase"] == "restarting" && elapsed > 300000 {
        failed(&mut v, "等待设备重启重连超时，请检查设备运行状态")
    } else if active(&v) && elapsed > 900000 {
        failed(&mut v, "后台升级超时，请重试")
    }
    Some(v)
}
fn defaults(platform: &str, arch: &str, host: bool) -> (&'static str, Option<&'static str>) {
    if host {
        return ("core-host", None);
    }
    match platform {
        "windows" => ("windows-client", Some("windows")),
        "macos" => ("mac-app", Some("mac")),
        "linux" => (
            "linux-node",
            match arch {
                "arm64" | "aarch64" => Some("linux-arm64"),
                "x64" | "x86_64" | "amd64" => Some("linux-x64"),
                _ => None,
            },
        ),
        _ => ("unknown", None),
    }
}
async fn old(tx: &mut PgWrite, owner: &Owner, device: &str) -> Result<Option<Value>> {
    tx.lock_workflow().await?;
    Ok(tx
        .devices(owner, Some(device))
        .await?
        .pop()
        .and_then(|d| current(d.upgrade, false)))
}
pub(super) async fn disconnected(tx: &mut PgWrite, owner: &Owner, device: &str) -> Result<()> {
    let Some(mut v) = old(tx, owner, device).await? else {
        return Ok(());
    };
    match v["phase"].as_str() {
        Some("installing") => {
            v["phase"] = json!("restarting");
            v["updatedAt"] = json!(now_ms())
        }
        Some("checking" | "downloading") => failed(&mut v, "升级过程中设备断开连接"),
        _ => return Ok(()),
    }
    tx.device_upgrade(device, Some(&v)).await
}
fn newer_version(candidate: &str, current: &str) -> bool {
    fn parts(version: &str) -> Option<[f64; 3]> {
        let mut parts = version.split('.');
        let mut values = [0.; 3];
        for value in &mut values {
            let part = parts.next()?;
            if part.is_empty() || !part.bytes().all(|b| b.is_ascii_digit()) {
                return None;
            }
            *value = part.parse().ok()?;
        }
        parts.next().is_none().then_some(values)
    }
    parts(candidate).is_some_and(|next| parts(current).is_none_or(|old| next > old))
}
pub(super) async fn connected(
    tx: &mut PgWrite,
    owner: &Owner,
    device: &str,
    info: &Value,
) -> Result<()> {
    let Some(mut v) = old(tx, owner, device).await?.filter(active) else {
        return Ok(());
    };
    if info["version"].as_str().is_some_and(|version| {
        !version.is_empty()
            && (version == v["targetVersion"]
                || v["previousVersion"]
                    .as_str()
                    .is_some_and(|old| !old.is_empty() && newer_version(version, old)))
    }) {
        if let Some(request) = v["requestId"].as_str() {
            tx.upgrade_ack(device, request).await?
        }
        v["phase"] = json!("succeeded");
        v["targetVersion"] = info["version"].clone();
        if let Some(fields) = v.as_object_mut() {
            fields.remove("error");
        }
        v["progress"] = json!(1);
        v["updatedAt"] = json!(now_ms());
    } else if v["phase"] == "restarting" {
        failed(&mut v, "设备重连后版本未变化，升级可能已取消或回滚")
    } else {
        return Ok(());
    }
    tx.device_upgrade(device, Some(&v)).await
}
pub(super) async fn progress(
    tx: &mut PgWrite,
    owner: &Owner,
    device: &str,
    input: &Value,
) -> Result<()> {
    let Some(mut state) = old(tx, owner, device).await? else {
        return Ok(());
    };
    if !active(&state)
        || (!active(input) && !matches!(input["phase"].as_str(), Some("failed" | "succeeded")))
        || input
            .get("requestId")
            .is_some_and(|id| id != &state["requestId"])
    {
        return Ok(());
    }
    if input["phase"] == "failed"
        && input["error"] == "registry_missing_on_used_install"
        && input["canRepairDefaultProfile"] == true
        && state["phase"] == "installing"
        && state["requestId"] == input["requestId"]
        && state["targetVersion"] == input["targetVersion"]
    {
        state["canRepairDefaultProfile"] = json!(true)
    }
    if let Some(id) = input["requestId"].as_str() {
        tx.upgrade_ack(device, id).await?
    }
    state["phase"] = input["phase"].clone();
    state["updatedAt"] = json!(now_ms());
    if let Some(n) = input["progress"].as_f64() {
        state["progress"] = json!((n.clamp(0., 1.) * 1000.).round() / 1000.)
    }
    if let Some(s) = input["error"].as_str() {
        state["error"] = json!(limited(s.trim(), 512))
    }
    if let Some(s) = input["output"].as_str() {
        state["output"] = json!(
            s.chars()
                .rev()
                .take(8192)
                .collect::<Vec<_>>()
                .into_iter()
                .rev()
                .collect::<String>()
        )
    }
    tx.device_upgrade(device, Some(&state)).await
}
pub(super) async fn manage(r: &Request<'_>, id: &str, input: &Value, start: bool) -> Reply {
    if id.is_empty() {
        return Err(bad("请指定设备").into());
    }
    let d = r
        .devices(Some(id))
        .await?
        .pop()
        .filter(|d| d.status != "revoked")
        .ok_or(bad("设备不存在"))?;
    let host = r.g.owner.host.as_deref() == Some(id);
    let c = r.g.connection(id);
    let live = c.as_ref().and_then(|c| c.live.lock().ok()?.info.clone());
    let identity = &d.scope["identity"];
    let mut base = reported(&identity["nexbot"]);
    if let (Some(obj), Some(live)) = (
        base.as_object_mut(),
        live.as_ref().and_then(Value::as_object),
    ) {
        obj.extend(live.clone())
    }
    let (install, platform) = defaults(
        &d.platform,
        identity["architecture"].as_str().unwrap_or_default(),
        host,
    );
    if base["installKind"].is_null() {
        base["installKind"] = json!(install)
    }
    if base["updatePlatform"].is_null()
        && let Some(p) = platform
    {
        base["updatePlatform"] = json!(p)
    }
    let reason = if host || base["installKind"] == "core-host" {
        Some("Core 主机请通过服务端部署升级")
    } else if c.is_none() {
        Some("设备当前离线")
    } else if live.is_none() {
        Some("设备端版本过旧，请先在本机手动更新一次")
    } else if live.as_ref().is_some_and(|v| v["canRemoteUpgrade"] == true) {
        None
    } else {
        Some(
            live.as_ref()
                .and_then(|info| info["cannotUpgradeReason"].as_str())
                .unwrap_or("当前安装方式不支持后台升级"),
        )
    };
    base["canRemoteUpgrade"] = json!(reason.is_none());
    if let Some(reason) = reason {
        base["cannotUpgradeReason"] = json!(reason)
    } else if let Some(o) = base.as_object_mut() {
        o.remove("cannotUpgradeReason");
    }
    let refresh = input["refresh"] == true;
    let current = current(d.upgrade.clone(), refresh && !start);
    let busy = current.as_ref().is_some_and(active);
    if start && d.upgrade != current {
        let mut tx = r.write().await?;
        tx.lock_workflow().await?;
        if tx
            .devices(&r.g.owner, Some(id))
            .await?
            .pop()
            .and_then(|device| device.upgrade)
            != d.upgrade
        {
            return Err(CoreError::Conflict.into());
        }
        tx.device_upgrade(id, current.as_ref()).await?;
        tx.commit().await?;
    }
    let repair = input
        .get("confirmDefaultProfileFor")
        .map(|s| text(s.as_str(), 100))
        .transpose()?;
    if start {
        if host {
            return Err(bad("Core 主机不支持通过设备页后台升级").into());
        }
        if d.platform == "android" {
            return Err(bad("手机客户端不支持远程后台升级").into());
        }
        if let Some(confirm) = &repair
            && !(d.platform == "windows"
                && base["installKind"] == "windows-client"
                && current.as_ref().is_some_and(|s| {
                    s["phase"] == "failed"
                        && s["error"] == "registry_missing_on_used_install"
                        && s["canRepairDefaultProfile"] == true
                        && s["requestId"] == *confirm
                        && s["previousVersion"] == base["version"]
                }))
        {
            return Err(bad(STALE).into());
        }
        if !busy {
            let conn = c.as_ref().ok_or(bad("设备离线，无法发起后台升级"))?;
            if !conn.ready() {
                return Err(bad("设备正在同步状态，请稍后重试").into());
            }
            if let Some(reason) = reason {
                return Err(CoreError::Legacy {
                    status: 400,
                    message: reason.to_owned().into(),
                    code: None,
                }
                .into());
            }
            if !base["updatePlatform"].is_string() {
                return Err(bad("无法识别该设备的更新平台").into());
            }
        }
    }
    let offer = if let Some(p) = base["updatePlatform"].as_str() {
        r.g.ports
            .updates
            .offer(
                p,
                base["version"].as_str().unwrap_or("0.0.0"),
                refresh || start && !busy,
                r.call,
            )
            .await?
    } else {
        None
    };
    if let Some(release) = &offer {
        base["latestVersion"] = json!(release.version);
        if base["version"].is_string() {
            base["updateAvailable"] = json!(release.available)
        }
        if let Some(notes) = &release.notes {
            base["releaseNotes"] = json!(notes)
        }
        if let Some(at) = &release.published {
            base["publishedAt"] = at.clone()
        }
    }
    if !start || busy {
        if let Some(mut state) = current {
            if state["error"] == "registry_missing_on_used_install"
                && base["installKind"] == "windows-client"
            {
                state["error"] = json!(if state["canRepairDefaultProfile"] == true {
                    "安装登记不完整，请确认这台电脑使用的数据目录。"
                } else {
                    "安装登记不完整，请在这台电脑的 NexBot「设置 → 关于」中点「立即更新」确认数据目录。"
                })
            }
            base["upgrade"] = state
        }
        return Ok(ok(if start {
            json!({"ok":true,"nexbot":base})
        } else {
            json!({"nexbot":base})
        }));
    }
    let release = offer.ok_or(bad("发布清单暂不可用，请稍后重试"))?;
    if repair.is_some()
        && !current
            .as_ref()
            .is_some_and(|s| s["targetVersion"] == release.version)
    {
        return Err(bad(STALE).into());
    }
    let conn = c.ok_or(bad("设备连接已断开，请稍后重试"))?;
    let mut tx = r.write().await?;
    tx.lock_workflow().await?;
    tx.guard_connection(&conn.link).await?;
    if tx
        .devices(&r.g.owner, Some(id))
        .await?
        .pop()
        .and_then(|d| d.upgrade)
        != current
    {
        return Err(CoreError::Conflict.into());
    }
    if !release.available {
        tx.device_upgrade(id, None).await?;
        tx.commit().await?;
        return Ok(ok(json!({"ok":true,"alreadyCurrent":true,"nexbot":base})));
    }
    let request = Uuid::new_v4().to_string();
    let now = now_ms();
    let mut state = json!({"phase":"checking","requestId":request,"targetVersion":release.version,"startedAt":now,"updatedAt":now});
    if base["version"].is_string() {
        state["previousVersion"] = base["version"].clone()
    }
    let mut frame =
        json!({"type":"nexbot.upgrade","requestId":request,"targetVersion":release.version});
    if let Some(confirm) = repair {
        frame["confirmDefaultProfileFor"] = json!(confirm)
    }
    let key = tx.device_intent("device.upgrade", &request, id).await?;
    tx.retire_device_effects("device.upgrade", id, &key).await?;
    tx.device_upgrade(id, Some(&state)).await?;
    let a = tx.device_claim(&key).await?;
    tx.sending(&a).await?;
    tx.commit().await?;
    if !conn.ready() || conn.frame(frame).is_err() {
        let mut tx = r.app.store()?.write(r.ctx, r.fence).await?;
        tx.lock_workflow().await?;
        let reason = "设备连接已断开，请稍后重试";
        if let Some(mut pending) = old(&mut tx, &r.g.owner, id).await?
            && pending["requestId"] == request
            && active(&pending)
        {
            failed(&mut pending, reason);
            tx.device_upgrade(id, Some(&pending)).await?;
        }
        tx.finish(&a, Outcome::Failed).await?;
        tx.commit().await?;
        return Err(bad(reason).into());
    }
    base["upgrade"] = state;
    Ok(ok(json!({"ok":true,"nexbot":base})))
}
