//! Stable installation policy shared by the installer and admission.
//! Site::fingerprint separately binds all instance-specific data.
use ring::digest::{SHA256, digest};
use serde_json::Value;
use std::collections::BTreeMap;

fn hash(bytes: &[u8]) -> String {
    digest(&SHA256, bytes)
        .as_ref()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// Hash the checked JSON before writing it or immediately after reading it.
/// Never substitute the result for the fingerprint of the installed site.
pub(crate) fn sha256(site: &Value, operations: &Value) -> Result<String, &'static str> {
    let mut policy = BTreeMap::<String, Value>::new();
    policy.insert("schema".into(), Value::from(1));
    for field in [
        "release",
        "public_timeout_ms",
        "return_timeout_ms",
        "postgres/source/role",
        "postgres/restore/role",
        "postgres/backup_role",
        "inventory/budget/pg",
        "inventory/budget/wal",
        "inventory/budget/staging",
        "inventory/budget/backups",
        "inventory/budget/restore",
        "inventory/budget/growth",
    ] {
        let key = format!("/{field}");
        let v = site
            .pointer(&key)
            .filter(|v| {
                v.as_u64().is_some_and(|n| n > 0) || v.as_str().is_some_and(|s| !s.is_empty())
            })
            .ok_or("missing site policy")?;
        policy.insert(key, v.clone());
    }
    for field in ["databases", "files"] {
        let slots = site["inventory"][field]
            .as_object()
            .ok_or("missing inventory slots")?;
        let mut keys = slots.keys().map(String::as_str).collect::<Vec<_>>();
        keys.sort_unstable();
        policy.insert(format!("/inventory/{field}"), Value::from(keys));
    }
    for field in [
        "export_role",
        "issuer",
        "importer/sha256",
        "exporter/sha256",
        "cleaner/sha256",
        "cleaner_js/sha256",
        "probes/sha256",
    ] {
        let key = format!("/{field}");
        let v = operations
            .pointer(&key)
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .ok_or("missing operations policy")?;
        policy.insert(format!("ops{key}"), Value::from(v));
    }
    // Hash the LF template once. The dispatcher is rendered with a different
    // absolute root on each installation, so comparing rendered bytes across
    // the two sites would reject otherwise identical releases.
    policy.insert(
        "dispatcher".into(),
        Value::from(hash(&dispatcher("/Users/Shared/nexbot-local"))),
    );
    Ok(hash(
        &serde_json::to_vec(&policy).map_err(|_| "invalid site policy")?,
    ))
}

pub(crate) fn dispatcher(base: &str) -> Vec<u8> {
    include_str!("../../../../ops/core-site")
        .replace("\r\n", "\n")
        .replace("/Users/Shared/nexbot-local", base)
        .into_bytes()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn separate_instances_share_only_the_same_policy() {
        let mut s: Value =
            serde_json::from_str(include_str!("../../../../ops/site.example.json")).unwrap();
        let mut o: Value =
            serde_json::from_str(include_str!("../../../../ops/operations.example.json")).unwrap();
        let expected = sha256(&s, &o).unwrap();
        s["mode"] = json!("drill");
        s["wid"] = json!(uuid::Uuid::new_v4());
        s["edge"] = json!(uuid::Uuid::new_v4());
        s["initial_epoch"] = json!(123);
        s["postgres"]["source"]["socket"] = json!("/drill/run/pg");
        s["postgres"]["source"]["database"] = json!("nexbot_cut");
        s["postgres"]["source"]["port"] = json!(56432);
        s["operations_sha256"] = json!(hash(b"drill"));
        s["supervisor_sha256"] = json!(hash(b"drill script"));
        o["uid"] = json!(123);
        o["http_port"] = json!(18799);
        o["data"] = json!("/drill/source");
        o["job_prefix"] = json!("cn.nexorai.drill");
        o["label"] = json!("cn.nexorai.drill.node");
        assert_eq!(expected, sha256(&s, &o).unwrap());
        for field in [
            "/release",
            "/public_timeout_ms",
            "/inventory/budget/wal",
            "/postgres/source/role",
        ] {
            let mut changed = s.clone();
            *changed.pointer_mut(field).unwrap() = json!("changed");
            assert_ne!(expected, sha256(&changed, &o).unwrap());
        }
        o["importer"]["sha256"] = json!(hash(b"another provider"));
        assert_ne!(expected, sha256(&s, &o).unwrap());
        assert!(sha256(&s, &Value::Null).is_err());
    }

    #[test]
    fn dispatcher_only_replaces_the_installation_root() {
        let prod = dispatcher("/Users/Shared/nexbot-local");
        let drill = dispatcher("/Users/Shared/nexbot-drill");
        assert_ne!(prod, drill);
        assert_eq!(
            String::from_utf8(drill)
                .unwrap()
                .replace("/Users/Shared/nexbot-drill", "/Users/Shared/nexbot-local")
                .as_bytes(),
            prod
        );
        assert!(!prod.contains(&b'\r'));
    }
}
