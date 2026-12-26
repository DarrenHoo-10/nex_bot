use crate::import::{Column, Kind, Mapping};
pub const TABLES: &[Mapping] = &[
    Mapping::copy(
        "personal_connectors",
        "app.personal_connectors",
        &["id"],
        &[
            Column::new("id", Kind::Text),
            Column::new("workspace_id", Kind::Text),
            Column::new("owner_user_id", Kind::Text),
            Column::new("name", Kind::Text),
            Column::new("url", Kind::Text),
            Column::new("transport", Kind::Text),
            Column::new("provider", Kind::Text),
            Column {
                nullable: true,
                ..Column::new("account", Kind::Text)
            },
            Column::new("kind", Kind::Text),
            Column::new("enabled", Kind::Integer),
            Column::new("version", Kind::Integer),
            Column {
                nullable: true,
                ..Column::new("credential", Kind::Ciphertext)
            },
            Column::new("tools_json", Kind::Text),
            Column {
                nullable: true,
                ..Column::new("checked_at", Kind::Integer)
            },
            Column {
                nullable: true,
                ..Column::new("error", Kind::Text)
            },
            Column::new("created_at", Kind::Integer),
        ],
    ),
    Mapping::copy(
        "personal_connector_monitors",
        "app.personal_connector_monitors",
        &["id"],
        &[
            Column::legacy_seq(),
            Column::new("id", Kind::Text),
            Column::new("workspace_id", Kind::Text),
            Column::new("owner_user_id", Kind::Text),
            Column::new("connector_id", Kind::Text),
            Column::new("bot_id", Kind::Text),
            Column::new("name", Kind::Text),
            Column::new("repos_json", Kind::Text),
            Column::new("ci_mode", Kind::Text),
            Column::new("muted_repos_json", Kind::Text),
            Column::new("ignore_branches_json", Kind::Text),
            Column::new("delivery", Kind::Text),
            Column::new("enabled", Kind::Integer),
            Column::new("interval_seconds", Kind::Integer),
            Column {
                nullable: true,
                ..Column::new("secret_enc", Kind::Ciphertext)
            },
            Column {
                nullable: true,
                ..Column::new("last_run_at", Kind::Integer)
            },
            Column {
                nullable: true,
                ..Column::new("last_error", Kind::Text)
            },
            Column::new("state_json", Kind::Text),
            Column::new("version", Kind::Integer),
            Column::new("created_at", Kind::Integer),
        ],
    ),
    Mapping::copy(
        "personal_connector_deliveries",
        "app.personal_connector_deliveries",
        &["monitor_id", "fingerprint"],
        &[
            Column::legacy_seq(),
            Column::new("monitor_id", Kind::Text),
            Column::new("fingerprint", Kind::Text),
            Column::new("kind", Kind::Text),
            Column::new("summary", Kind::Text),
            Column::new("delivered_at", Kind::Integer),
            Column {
                nullable: true,
                ..Column::new("task_id", Kind::Text)
            },
        ],
    ),
];

#[cfg(test)]
mod tests {
    use super::*;
    use crate::import::{Plan, Secrets, Snapshot};
    use core_store::postgres::fixture::{Database, isolated};
    #[tokio::test]
    async fn legacy_connectors_recheck_ciphertext_and_resume() {
        async fn scenario(db: Database) {
            let path = std::env::temp_dir()
                .join(format!("test_connector_{}.sqlite", uuid::Uuid::new_v4()));
            let key =
                core_domain::domains::vault::VaultKey::from_root(&[17; 32], None).expect("key");
            {
                let copy = rusqlite::Connection::open(&path).expect("fixture");
                copy.execute_batch(r#"CREATE TABLE personal_connectors (
 id TEXT PRIMARY KEY, workspace_id TEXT NOT NULL, owner_user_id TEXT NOT NULL,
 name TEXT NOT NULL, url TEXT NOT NULL, transport TEXT NOT NULL CHECK(transport IN ('http','sse')),
 provider TEXT NOT NULL DEFAULT 'mcp' CHECK(provider IN ('mcp','gmail','github')),
 account TEXT, kind TEXT NOT NULL DEFAULT 'mcp',
 enabled INTEGER NOT NULL DEFAULT 1, version INTEGER NOT NULL DEFAULT 1,
 credential TEXT, tools_json TEXT NOT NULL DEFAULT '[]', checked_at INTEGER,
 error TEXT, created_at INTEGER NOT NULL
) STRICT;
CREATE TABLE personal_connector_monitors (
 id TEXT PRIMARY KEY, workspace_id TEXT NOT NULL, owner_user_id TEXT NOT NULL,
 connector_id TEXT NOT NULL REFERENCES personal_connectors(id) ON DELETE CASCADE,
 bot_id TEXT NOT NULL, name TEXT NOT NULL, repos_json TEXT NOT NULL DEFAULT '[]',
 ci_mode TEXT NOT NULL DEFAULT 'mine' CHECK(ci_mode IN ('default_branch','mine','all','off')),
 muted_repos_json TEXT NOT NULL DEFAULT '[]',
 ignore_branches_json TEXT NOT NULL DEFAULT '[]',
 delivery TEXT NOT NULL DEFAULT 'notify' CHECK(delivery IN ('notify','task')),
 enabled INTEGER NOT NULL DEFAULT 1, interval_seconds INTEGER NOT NULL DEFAULT 300,
 secret_enc TEXT, last_run_at INTEGER, last_error TEXT,
 state_json TEXT NOT NULL DEFAULT '{}', version INTEGER NOT NULL DEFAULT 1, created_at INTEGER NOT NULL
) STRICT;
CREATE TABLE personal_connector_deliveries (
 monitor_id TEXT NOT NULL REFERENCES personal_connector_monitors(id) ON DELETE CASCADE,
 fingerprint TEXT NOT NULL, kind TEXT NOT NULL, summary TEXT NOT NULL,
 delivered_at INTEGER NOT NULL, task_id TEXT, PRIMARY KEY(monitor_id, fingerprint)
) STRICT;"#).expect("tables");
                for (id, p, kind) in [
                    ("g", "github", "mcp"),
                    ("m", "gmail", "mcp"),
                    ("f", "mcp", "feishu"),
                    ("s", "mcp", "stock-finance"),
                ] {
                    let enc = if p == "mcp" {
                        None
                    } else {
                        Some(
                            key.encrypt(if p == "gmail" {
                                br#"{"accessToken":"mail","refreshToken":"fixture"}"#
                            } else {
                                b"fixture"
                            })
                            .expect("credential"),
                        )
                    };
                    copy.execute("INSERT INTO personal_connectors(id,workspace_id,owner_user_id,name,url,transport,provider,kind,credential,created_at) VALUES(?1,'personal','local-owner','sample','https://example.com','http',?2,?3,?4,1)",rusqlite::params![id,p,kind,enc]).expect("connectors");
                }
                copy.execute("INSERT INTO personal_connector_monitors(id,workspace_id,owner_user_id,connector_id,bot_id,name,secret_enc,created_at) VALUES('a','personal','local-owner','g','b','watch',?1,1)",[key.encrypt(b"fixture").expect("cipher")]).expect("monitor");
                copy.execute_batch("INSERT INTO personal_connector_deliveries VALUES('a','k','webhook.pull_request','sample',1,NULL),('a','l','pr_opened','example',1,NULL);").expect("deliveries");
            }
            db.phase("IMPORTING").await;
            let secrets = Secrets::from_root(&[17; 32], None).expect("root");
            for seal in [false, true] {
                let plan = Plan {
                    wid: db.wid,
                    version: "connectors.2",
                    chunk_size: 1,
                    secrets: Some(&secrets),
                    seal,
                };
                let report = plan
                    .run(
                        &db.import,
                        &[Snapshot {
                            path: &path,
                            tables: TABLES,
                        }],
                        |_| true,
                    )
                    .await
                    .expect("import");
                assert_eq!(report.checked, 7);
                if seal {
                    assert_eq!(report.inserted, 0)
                }
            }
            std::fs::remove_file(path).expect("cleanup");
        }
        isolated(scenario).await
    }
}
