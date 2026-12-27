use super::*;
use core_domain::domains::connectors;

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
    let mut host = None;
    if let Some(gateway) = live.gateway.upgrade() {
        host = gateway.owner.host.clone();
        for d in tx.devices(&gateway.owner, None).await? {
            if d.status == "bound"
                && d.connection
                    .is_some_and(|socket| gateway.live_connection(&d.id, socket))
            {
                online.push(d.id);
            }
        }
    }
    let cli = tx.cli_overview(&online, &[]).await?;
    Ok(
        json!({"feishu":tx.feishu_state(cipher).await?,"wecom":tx.wecom_state(cipher).await?,
      "hostDeviceId":host,"approvalRules":tx.state_approval_rules().await?,"onlineDevices":online,
      "cliAgents":cli,"workspaceAdmin":true,"node":hosted_node(),"dataDir":"","lanEnabled":false}),
    )
}

pub(super) async fn settings(tx: &mut PgRead, live: &Live) -> Result<Value> {
    let catalog = if let Some(service) = live.connectors.as_ref() {
        connectors::catalog(&service.config)
    } else {
        connectors::catalog(&connectors::Config {
            origin: String::new(),
            google: None,
            github: None,
            allow_private: false,
        })
    };
    let monitors = tx.state_connector_monitors().await?;
    Ok(
        json!({"devices":tx.state_devices().await?,"connectors":tx.connectors().await?,
        "connectorCatalog":catalog,"connectorMonitors":monitors["monitors"],"directory":tx.state_directory().await?}),
    )
}
