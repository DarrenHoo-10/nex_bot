//! Static service inputs only. No preview accounts, live credentials or cut fields.
use super::*;
use crate::switch::{host::Site, mode::Mode};

const PINS: &str = "control/inventory/service-keys.json";

fn present(path: &Path) -> Result<bool> {
    objects::parents(path)?;
    path.try_exists()
        .map_err(|_| "service file metadata".into())
}

/// Assembly writes the configuration inventory after all four templates.
/// Later files also prove that boundary was crossed, even if an earlier
/// file has since disappeared. The key inventory alone predates the templates.
pub(super) fn configuration_sealed(base: &Path) -> Result<bool> {
    let site = present(&base.join("control/site.json"))?;
    let supervisor = present(&base.join("ops/core-site"))?;
    let policy = present(&base.join("control/template.sha256"))?;
    if (site && !supervisor) || (supervisor && !policy) {
        return Err("incomplete published site".into());
    }
    if policy {
        return Ok(true);
    }
    for name in [
        "configuration",
        "deletion_intents",
        "object_versions",
        "handoff",
        "protection",
    ] {
        if present(&base.join(format!("control/inventory/{name}.json")))? {
            return Ok(true);
        }
    }
    has_preview(base)
}

pub(super) fn has_preview(base: &Path) -> Result<bool> {
    // The directory itself is created before the first template. Only a
    // completed preview, not its changing digest, is evidence of publication.
    let dir = base.join("control/preflight");
    if present(&dir)? {
        check_node(&dir, true, ROOT, 0o700)?;
        return fs::read_dir(dir)
            .map_err(|_| "preflight metadata")?
            .next()
            .transpose()
            .map(|entry| entry.is_some())
            .map_err(|_| "preflight entry".into());
    }
    Ok(false)
}

/// Setup may complete a partially written pair only before the root-owned
/// inventory is committed. Doctor never creates a key or repairs a missing pin.
pub(super) fn keys(
    base: &Path,
    data: &Path,
    edge: u32,
    work: u32,
    mut plan: Option<&mut Plan>,
) -> Result<()> {
    if edge == work || [edge, work].iter().any(|id| [ROOT, GUI].contains(id)) {
        return Err("invalid service owners".into());
    }
    check_node(base, true, ROOT, 0o700)?;
    check_node(data, true, GUI, 0o700)?;
    check_node(&base.join("config"), true, ROOT, 0o711)?;
    for (dir, uid) in [
        ("control", ROOT),
        ("control/inventory", ROOT),
        ("legacy", GUI),
    ] {
        if plan.is_none() || present(&base.join(dir))? {
            check_node(&base.join(dir), true, uid, 0o700)?;
        }
    }
    let mut sealed = plan.is_none() || present(&base.join(PINS))?;
    for name in [
        "ops/core-site",
        "legacy/config.json",
        "control/site.json",
        "control/operations.json",
        "control/inventory/configuration.json",
        "config/edge.json",
        "config/workspace.json",
    ] {
        sealed |= present(&base.join(name))?;
    }
    // The GUI vault and both service copies are trusted prerequisites, never outputs.
    let root = private_key(&data.join("vault-key.bin"), GUI).map_err(|_| "vault-key.bin")?;
    for (path, uid) in [
        ("config/edge-root.bin", edge),
        ("config/workspace-root.bin", work),
    ] {
        if private_key(&base.join(path), uid).map_err(|_| path)? != root {
            return Err("original root key mismatch".into());
        }
    }
    let mut pins = BTreeMap::from([("root", sha(&root))]);
    let mut purpose = |label, copies: &[(&str, u32)]| -> Result<()> {
        let mut known = None;
        for &(name, uid) in copies {
            let path = base.join(name);
            if present(&path)? {
                let key = private_key(&path, uid).map_err(|_| format!("invalid key {name}"))?;
                if known.as_ref().is_some_and(|other| other != &key) {
                    return Err("signing key conflict".into());
                }
                known = Some(key);
            } else if sealed {
                return Err(format!("existing installation missing {name}"));
            }
        }
        let key = if let Some(key) = known {
            key
        } else {
            let mut bytes = Zeroizing::new(vec![0; 32]);
            SystemRandom::new()
                .fill(&mut bytes)
                .map_err(|_| "system random")?;
            if bytes.iter().all(|b| *b == 0) {
                return Err("system random".into());
            }
            bytes
        };
        let sum = sha(&key);
        if pins.values().any(|old| *old == sum) {
            return Err("key reused across purposes".into());
        }
        pins.insert(label, sum);
        if let Some(p) = plan.as_deref_mut() {
            for &(name, uid) in copies {
                p.seed(name, uid, key.to_vec());
            }
        }
        Ok(())
    };
    purpose("export", &[("control/independent-export.bin", ROOT)])?;
    purpose("routes", &[("config/routes.bin", edge)])?;
    purpose(
        "legacy",
        &[("config/legacy.bin", edge), ("legacy/signing.bin", GUI)],
    )?;
    for name in ["g-to-w", "w-to-g", "bridge"] {
        purpose(
            name,
            &[
                (&format!("config/edge-{name}.bin"), edge),
                (&format!("config/workspace-{name}.bin"), work),
            ],
        )?;
    }
    let record = encode(&json!({"version":1,"sha256":pins}))?;
    if sealed && file(&base.join(PINS), ROOT, 0o600)? != record {
        return Err("service key inventory mismatch".into());
    }
    if let Some(p) = plan {
        p.put(PINS, ROOT, 0o600, record);
    }
    Ok(())
}

// Match the controller's owner selection before publishing a template.
pub(super) fn check_core(core: &str, wid: Uuid, primary: &str) -> Result<()> {
    if core.is_empty()
        || core == "personal"
        || core == wid.to_string()
        || core == primary
        || core.trim() != core
        || core.chars().any(char::is_control)
    {
        return Err("invalid public core identity".into());
    }
    Ok(())
}

pub(super) struct Inputs<'a> {
    pub main: Uuid,
    pub edge: Uuid,
    pub core: &'a str,
    pub release: &'a str,
    pub origin: &'a str,
    pub shared: Option<&'a str>,
}

pub(super) fn templates(base: &Path, profile: Profile, input: &Inputs<'_>) -> (Value, Value) {
    let work_socket = base.join("run/workspace/workspace.sock");
    let edge_socket = base.join("run/edge/edge.sock");
    let mut edge = json!({
        "wid":input.edge, "primaryWid":input.main, "issuer":ISSUER, "publicOrigin":input.origin,
        "address":format!("127.0.0.1:{}",profile.http), "socket":edge_socket,
        "legacySocket":base.join("legacy/legacy.sock"), "workspaceSocket":work_socket,
        "routingKey":base.join("config/routes.bin"), "legacyKey":base.join("config/legacy.bin"),
        "uiRoot":base.join("current/ui"),
    });
    let mut work = json!({
        "wid":input.main, "edge":input.edge, "origin":input.origin,
        "socket":work_socket, "edgeSocket":edge_socket, "workspaceCoreId":input.core,
    });
    for (role, config) in [("edge", &mut edge), ("workspace", &mut work)] {
        config["shared_feishu_app_id"] = json!(input.shared);
        config["publicCoreId"] = json!(input.core);
        config["release"] = json!(input.release);
        config["postgres"] = json!({"socket":base.join("run/pg"),"port":profile.primary,
            "database":"nex_core","role":format!("nex_{role}")});
        config["protection"] = json!(base.join("recovery").join(role));
        for (field, suffix) in [
            ("rootKey", "root"),
            ("gToWKey", "g-to-w"),
            ("wToGKey", "w-to-g"),
            ("bridgeKey", "bridge"),
        ] {
            config[field] = json!(base.join(format!("config/{role}-{suffix}.bin")));
        }
    }
    (edge, work)
}

// Service-owned files may have changed since installation. Use the same
// size bound as the controller and hash the bytes that will be decoded.
fn read_template(base: &Path, role: &str, owner: u32) -> Result<Vec<u8>> {
    use std::io::Read;
    let mut bytes = Vec::new();
    objects::open(&base.join(role), owner, 0o600)?
        .take((1 << 20) + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| "service template read")?;
    if bytes.len() > 1 << 20 {
        return Err("oversized service template".into());
    }
    Ok(bytes)
}

pub(super) fn verify_policy(base: &Path, expected: &str) -> Result<()> {
    if read_template(base, "control/template.sha256", ROOT)? != expected.as_bytes() {
        return Err("template pin changed during database setup".into());
    }
    Ok(())
}

/// Derive the expected templates from trusted installation inputs, never
/// from either service file. The root-only configuration inventory pins
/// the legacy identity without opening a live SQLite database as root.
pub(crate) fn verify(base: &Path, site: &Site, data: &Path, edge: u32, work: u32) -> Result<()> {
    keys(base, data, edge, work, None)?;
    if sha(&file(&base.join("control/operations.json"), ROOT, 0o600)?) != site.operations_sha256 {
        return Err("service operations binding".into());
    }
    let profile = match site.mode {
        Mode::Production => PRODUCTION,
        Mode::Drill => DRILL,
    };
    let legacy = read_template(base, "legacy/config.json", GUI)?;
    let g = read_template(base, "config/edge.json", edge)?;
    let w = read_template(base, "config/workspace.json", work)?;
    let inventory = base.join("control/inventory/configuration.json");
    if site.inventory.files.get("configuration") != Some(&inventory)
        || file(&inventory, ROOT, 0o600)?
            != encode(&json!({
                "edge":sha(&g),"workspace":sha(&w),"legacy":sha(&legacy),
                "operations":site.operations_sha256
            }))?
    {
        return Err("service configuration inventory".into());
    }
    #[derive(serde::Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct Legacy {
        primary_wid: Uuid,
        primary_key: String,
        public_core_id: String,
        public_origin: String,
        shared_feishu_app_id: Option<String>,
    }
    let old: Legacy = serde_json::from_slice(&legacy).map_err(|_| "legacy template")?;
    check_core(&old.public_core_id, site.wid, &old.primary_key)?;
    if old.primary_wid != site.wid {
        return Err("legacy identity".into());
    }
    let (expected_g, expected_w) = templates(
        base,
        profile,
        &Inputs {
            main: site.wid,
            edge: site.edge,
            core: &old.public_core_id,
            release: &site.release,
            origin: &old.public_origin,
            shared: old.shared_feishu_app_id.as_deref(),
        },
    );
    if g != encode(&expected_g)? || w != encode(&expected_w)? {
        return Err("invalid service template".into());
    }
    Ok(())
}
