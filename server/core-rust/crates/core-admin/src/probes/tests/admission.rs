use super::*;
use std::fs;

struct Evidence(Context);
impl Drop for Evidence {
    fn drop(&mut self) {
        let _ = fs::remove_file(self.0.batch_root.join("probe-admission.json"));
        let _ = fs::remove_file(self.0.root.join("site.json"));
        let _ = fs::remove_dir(&self.0.batch_root);
        let _ = fs::remove_dir(&self.0.root);
    }
}
fn save(path: &Path, j: &Value) {
    fs::write(path, j.to_string()).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(0o600)).unwrap();
    }
}
impl Evidence {
    fn new(n: usize) -> Self {
        let ctx = context(n, Action::Admission);
        for dir in [&ctx.root, &ctx.batch_root] {
            fs::create_dir(dir).unwrap();
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                fs::set_permissions(dir, fs::Permissions::from_mode(0o700)).unwrap();
            }
        }
        #[cfg(unix)]
        let ctx = Context {
            root: ctx.root.canonicalize().unwrap(),
            batch_root: ctx.batch_root.canonicalize().unwrap(),
            ..ctx
        };
        ctx.validate(Action::Admission).unwrap();
        save(
            &ctx.root.join("site.json"),
            &json!({"wid":ctx.wid,"edge":ctx.edge,"release":ctx.release,"supervisor_sha256":"1".repeat(64)}),
        );
        Self(ctx)
    }
    fn store(&self, j: &Value) {
        save(&self.0.batch_root.join("probe-admission.json"), j)
    }
    fn report(&self) -> Value {
        let ctx = &self.0;
        let observed = now() - 2_000;
        let flows = [
            "login_refresh",
            "history",
            "message_ack",
            "device_admission",
            "worker_ack",
        ];
        let facts = [
            "sqlite_restored",
            "pg_restored",
            "config_objects_verified",
            "keys_verified",
            "import_rehearsed",
            "timers",
            "feishu",
            "wecom",
            "device_actions",
            "team_dispatch",
            "other_effects",
            "stale_denied",
            "restart_denied",
            "replay_denied",
            "unknown_held",
            "fs_denied",
            "roles_denied",
            "objects_denied",
            "missing_filter_denied",
            "wrong_credentials_denied",
            "crash_continuity",
            "hang_continuity",
            "public_recovery",
            "offline_return",
            "reentrant_return",
            "independent_terminal",
            "return_binary_verified",
        ]
        .into_iter()
        .chain(flows)
        .collect::<Vec<_>>();
        let drill = |offline: bool| {
            json!({"id":Uuid::new_v4(),"wid":ctx.wid,"edge":ctx.edge,"offline":offline,"result":0,
            "replays":0,"release":ctx.release,"supervisor_sha256":"1".repeat(64),"config_digest":"2".repeat(64),
            "pg_system_id":9,"completed_ms":observed,"report_hash":format!("{:064x}",u8::from(offline))})
        };
        json!({"cut_id":ctx.cut_id,"epoch":ctx.epoch,"release":ctx.release,"observed_ms":observed,"facts":facts,
            "audit":{"backup_hash":ctx.backup_hash,"pg_hash":ctx.pg_hash,"restored_files":5,"restore_errors":0,
                "flows":flows.map(|flow|json!({"flow":flow,"observed_ms":observed,"passed":1,"failed":0})),
                "resources":([1,2,3,4,5,6]).map(|class|json!({"class":class,"key":"3".repeat(64),"node":1,"rust":0,"unresolved":0})),
                "active_workers":0,"unconfirmed_starts":0,"isolation":ctx.accounts.keys().map(|account|json!({
                    "account":account,"denied_reads":1,"denied_writes":1,"successful_cross_scope":0,
                    "login_while_down":1,"writes_while_down":1,"events_while_down":1})).collect::<Vec<_>>(),
                "drills":[drill(false),drill(true)],"isolation_ms":observed,"config_digest":"4".repeat(64)}})
    }
}

#[tokio::test]
async fn admission_returns_only_unmodified_measured_samples() {
    for n in [0, 3] {
        let f = Evidence::new(n);
        assert!(super::super::admission::read(&f.0).is_err());
        let report = f.report();
        f.store(&report);
        let (result, log) = exercise(&f.0, Action::Admission, "").await;
        assert_eq!(result.unwrap(), report);
        assert_eq!(log.lock().unwrap().closes, 0);
        assert!(
            exercise(&f.0, Action::Admission, "redirect")
                .await
                .0
                .is_err()
        );
    }
}

#[test]
fn stale_foreign_partial_or_failed_admission_reports_are_not_refreshed() {
    let f = Evidence::new(2);
    for (field, bad) in [
        ("/observed_ms", json!(now() - 61000)),
        ("/epoch", json!(7)),
        ("/facts/0", json!("node_only")),
        ("/audit/backup_hash", json!("9".repeat(64))),
        ("/audit/resources/0/rust", json!(1)),
        ("/audit/flows/1/failed", json!(1)),
        ("/audit/isolation", json!([])),
        ("/audit/drills/1/offline", json!(false)),
        ("/audit/drills/0/pg_system_id", json!(76)),
        ("/audit/drills/1/supervisor_sha256", json!("0".repeat(64))),
    ] {
        let mut report = f.report();
        *report.pointer_mut(field).unwrap() = bad;
        f.store(&report);
        assert!(super::super::admission::read(&f.0).is_err(), "{field}");
    }
}
