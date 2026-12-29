pub mod receipts;
mod review;
use crate::import::{Column, Kind::*, Mapping, Value};
pub use review::COMMANDS;
pub const TABLES: &[Mapping] = &[
    Mapping::copy(
        "devices",
        "app.devices",
        &["id"],
        &[
            Column::new("id", Text),
            Column::new("workspace_id", Text),
            Column::new("owner_user_id", Text),
            Column::new("name", Text),
            Column::new("platform", Text),
            Column::new("protocol_version", Text),
            Column::new("status", Text),
            Column::new("capabilities_json", Text),
            Column {
                nullable: true,
                ..Column::new("last_seen_at", Integer)
            },
            Column::new("created_at", Integer),
            Column {
                nullable: true,
                ..Column::new("revoked_at", Integer)
            },
            Column::new("version", Integer),
            Column {
                nullable: true,
                ..Column::new("session_id", Text)
            },
            Column {
                nullable: true,
                ..Column::new("machine_id", Text)
            },
        ],
    ),
    Mapping::copy(
        "device_credentials",
        "app.device_credentials",
        &["id"],
        &[
            Column::new("id", Text),
            Column::new("device_id", Text),
            Column::new("family_id", Text),
            Column::new("generation", Integer),
            Column::new("access_hash", Text),
            Column::new("refresh_hash", Text),
            Column::new("status", Text),
            Column::new("issued_at", Integer),
            Column::new("access_expires_at", Integer),
            Column::new("refresh_idle_expires_at", Integer),
            Column::new("family_expires_at", Integer),
        ],
    ),
    Mapping::copy(
        "device_enrollments",
        "app.device_enrollments",
        &["id"],
        &[
            Column::new("id", Text),
            Column::new("poll_secret_hash", Text),
            Column::new("verification_code_hash", Text),
            Column::new("registration_json", Text),
            Column::new("status", Text),
            Column {
                nullable: true,
                ..Column::new("workspace_id", Text)
            },
            Column {
                nullable: true,
                ..Column::new("owner_user_id", Text)
            },
            Column {
                nullable: true,
                ..Column::new("approved_by_session_id", Text)
            },
            Column {
                nullable: true,
                ..Column::new("device_id", Text)
            },
            Column::new("created_at", Integer),
            Column::new("expires_at", Integer),
            Column::new("version", Integer),
        ],
    ),
    Mapping::copy(
        "device_local_grants",
        "app.device_local_grants",
        &["device_id", "local_grant_id"],
        &[
            Column::new("device_id", Text),
            Column::new("local_grant_id", Text),
            Column::new("workspace_id", Text),
            Column::new("owner_user_id", Text),
            Column::new("policy_version", Integer),
            Column::new("scope_json", Text),
            Column::new("status", Text),
            Column::new("reported_at", Integer),
        ],
    ),
    Mapping::copy(
        "device_grants",
        "app.device_grants",
        &["id"],
        &[
            Column::new("id", Text),
            Column::new("workspace_id", Text),
            Column::new("owner_user_id", Text),
            Column::new("bot_id", Text),
            Column::new("device_id", Text),
            Column::new("local_grant_id", Text),
            Column::new("local_policy_version", Integer),
            Column::new("scope_json", Text),
            Column::new("status", Text),
            Column::new("created_at", Integer),
            Column::new("expires_at", Integer),
            Column::new("version", Integer),
        ],
    ),
    Mapping {
        // The receipt proof survives without a second body. After the
        // cross-domain FK is checked, each imported call has a tool parent.
        ignored: &["result_json", "result_in_tool"],
        defaults: &["recovery_after"],
        ..Mapping::copy(
            "device_calls",
            "app.device_calls",
            &["id"],
            &[
                Column::new("id", Text),
                Column::new("workspace_id", Text),
                Column::new("owner_user_id", Text),
                Column::new("bot_id", Text),
                Column::new("target_kind", Text),
                Column::new("device_id", Text),
                Column::new("grant_id", Text),
                Column::new("local_grant_id", Text),
                Column::new("grant_version", Integer),
                Column::new("local_policy_version", Integer),
                Column::new("status", Text),
                Column::derived("legacy_unknown", Boolean, |row| {
                    Ok(Value::Integer(i64::from(
                        matches!(row.get("status")?, Value::Text(s) if s == "unknown"),
                    )))
                }),
                Column::new("delivery_count", Integer),
                Column::new("lease_seq", Integer),
                Column {
                    nullable: true,
                    ..Column::new("lease_issued_at", Integer)
                },
                Column {
                    nullable: true,
                    ..Column::new("lease_expires_at", Integer)
                },
                Column::new("deadline_at", Integer),
                Column {
                    nullable: true,
                    ..Column::new("result_hash", Text)
                },
                Column::derived("result_json", Text, |_| Ok(Value::Text("null".into()))),
                Column {
                    nullable: true,
                    ..Column::new("received_at", Integer)
                },
                Column::new("created_at", Integer),
                Column::new("version", Integer),
                Column::derived("result_in_tool", Boolean, |row| {
                    let received = !matches!(row.get("received_at")?, Value::Null);
                    let terminal = matches!(row.get("status")?, Value::Text(s)
                        if matches!(s.as_str(), "succeeded" | "failed"));
                    Ok(Value::Integer(i64::from(received && terminal)))
                }),
                Column {
                    nullable: true,
                    ..Column::new("wire_hash", Text)
                },
            ],
        )
    },
    Mapping::copy(
        "device_resource_leases",
        "app.device_resource_leases",
        &["device_id", "resource"],
        &[
            Column::new("device_id", Text),
            Column::new("resource", Text),
            Column::new("task_id", Text),
            Column::new("acquired_at", Integer),
        ],
    ),
];

#[cfg(test)]
mod tests {
    use super::*;
    use crate::import::{Plan, Snapshot};
    #[tokio::test]
    async fn legacy_devices() {
        core_store::postgres::fixture::isolated(|db| async move {
            let path = std::env::temp_dir().join(format!("core_test_{}.db", uuid::Uuid::new_v4()));
            rusqlite::Connection::open(&path)
                .unwrap()
                .execute_batch(concat!(
                    include_str!("../../../../../fixtures/D04/legacy.sql"),
                    "UPDATE device_calls SET result_in_tool=1 WHERE id='op';"
                ))
                .unwrap();
            db.phase("IMPORTING").await;
            let plan = Plan {
                wid: db.wid,
                version: "D04-recovery-v3",
                chunk_size: 1,
                secrets: None,
                seal: false,
            };
            let snapshots = [Snapshot {
                path: &path,
                tables: TABLES,
            }];
            crate::import::tests::cross_domain::seed_import_parents(&db, &plan, &path, TABLES)
                .await;
            let report = plan.run(&db.import, &snapshots, |_| true).await;
            std::fs::remove_file(path).unwrap();
            assert_eq!(report.unwrap().inserted, 7);
            let pending: bool = sqlx::query_scalar(
                "SELECT legacy_unknown AND status='unknown' AND received_at IS NULL
                 AND NOT result_in_tool AND result_json='null'
                 FROM app.device_calls WHERE wid=$1 AND id='op'",
            )
            .bind(db.wid)
            .fetch_one(&db.admin)
            .await
            .unwrap();
            assert!(pending);
        })
        .await
    }
}
