use super::*;
pub(super) enum Devices {
    Installed(Weak<Gateway>, domains::cli_sessions::Hub),
    #[cfg(test)]
    Fixture,
}

fn device_gateway(weak: &Weak<Gateway>) -> Result<Arc<Gateway>> {
    weak.upgrade()
        .ok_or_else(|| missing("D03 state / device gateway"))
}
fn configured_catalog(live: &Live) -> Result<&Value> {
    live.catalog
        .as_ref()
        .ok_or_else(|| missing("D03 state / connectors"))
}

fn hosted_node() -> Value {
    json!({"status":"未连接","connectionState":"disconnected","hosted":true,
        "recoveryTimings":{"recoveryCycleId":null,"connectionGeneration":null,"syncRoundId":null,
        "wakeToAttemptMs":null,"netToBoundMs":null,"boundToSyncedMs":null,"lastWakeAt":null,
        "lastNetworkReadyAt":null,"lastBoundAt":null,"lastSyncedAt":null},
        "powerHelper":null,"origin":"","root":"","exec":false,"computer":false,"computerSupported":false,
        "cliAgents":null,"deviceId":"","connected":false,"unknownCalls":[]})
}

pub(super) async fn overview(
    tx: &mut PgRead,
    cipher: &WorkspaceCipher,
    live: &Live,
) -> Result<Value> {
    let mut online = Vec::new();
    let (host, (cli_online, archived)) = match &live.devices {
        Devices::Installed(weak, hub) => {
            let gateway = device_gateway(weak)?;
            for d in tx.devices(&gateway.owner, None).await? {
                if d.status == "bound"
                    && d.connection
                        .is_some_and(|socket| gateway.live_connection(&d.id, socket))
                {
                    online.push(d.id);
                }
            }
            (gateway.owner.host.clone(), hub.overview_devices()?)
        }
        #[cfg(test)]
        Devices::Fixture => (None, (vec![], vec![])),
    };
    let cli = tx.cli_overview(&cli_online, &archived).await?;
    Ok(
        json!({"feishu":tx.feishu_state(cipher).await?,"wecom":tx.wecom_state(cipher).await?,
      "hostDeviceId":host,"approvalRules":tx.state_approval_rules().await?,"onlineDevices":online,
      "cliAgents":cli,"workspaceAdmin":true,"node":hosted_node(),"dataDir":"","lanEnabled":false}),
    )
}

pub(super) async fn settings(tx: &mut PgRead, live: &Live) -> Result<Value> {
    let catalog = configured_catalog(live)?;
    let monitors = tx.state_connector_monitors().await?;
    Ok(
        json!({"devices":tx.state_devices().await?,"connectors":tx.connectors().await?,
        "connectorCatalog":catalog,"connectorMonitors":monitors["monitors"],"directory":tx.state_directory().await?}),
    )
}

#[test]
fn missing_gateway_or_connector_registration_is_not_a_healthy_empty_state() {
    let mut live = super::tests::fixture_live("personal");
    live.catalog = None;
    assert!(matches!(
        configured_catalog(&live),
        Err(CoreError::Legacy {
            status: 503,
            code: Some("domain_unavailable"),
            ..
        })
    ));
    assert!(matches!(
        device_gateway(&Weak::new()),
        Err(CoreError::Legacy {
            status: 503,
            code: Some("domain_unavailable"),
            ..
        })
    ));
}
