//! Only a workspace with the current writer lease may receive private events.
//! The signed W→G link remains available for private QR registration.
use super::*;
use crate::composition::feishu::WorkspaceFeishu;
use core_domain::{
    domains::{finance::Reply, shared_feishu::Link},
    legacy_digest::hash,
};
use core_store::{Store, domains::runtime::bridge::Workspace};
use core_wire::domains::shared_feishu::{REGISTER_SCAN, ScanRoute};
use domains::feishu::Channels;
use serde_json::Value;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Shared {
    app: String,
    #[serde(rename = "bot")]
    _bot: Option<String>,
    #[serde(rename = "open_id")]
    _open_id: Option<String>,
}

impl From<core_domain::site::config::Shared> for Shared {
    fn from(s: core_domain::site::config::Shared) -> Self {
        Self {
            app: s.app,
            _bot: Some(s.bot),
            _open_id: Some(s.open_id),
        }
    }
}
#[cfg(unix)]
impl Shared {
    pub(super) fn reservation(
        binding: Option<core_domain::site::config::Shared>,
        id: Option<String>,
    ) -> Result<Option<Self>> {
        if let Some(binding) = binding {
            if id.as_ref().is_some_and(|old| old != &binding.app) {
                return Err(CoreError::Invalid);
            }
            return Ok(Some(binding.into()));
        }
        Ok(id.map(|app| Self {
            app,
            _bot: None,
            _open_id: None,
        }))
    }
}
pub struct ChannelKeys {
    pub(super) cli_images: Arc<domains::attachments::oss::ImageTickets>,
    feishu: WorkspaceCipher,
    vault: VaultKey,
    wecom: WorkspaceCipher,
    wecom_vault: VaultKey,
}
impl ChannelKeys {
    pub fn from_root(root: &[u8]) -> Result<Self> {
        Ok(Self {
            cli_images: Arc::new(domains::attachments::oss::ImageTickets::new(root)?),
            feishu: WorkspaceCipher::from_root(root, None)?,
            vault: VaultKey::from_root(root, None)?,
            wecom: WorkspaceCipher::from_root(root, None)?,
            wecom_vault: VaultKey::from_root(root, None)?,
        })
    }
}

struct Ports {
    retired_app: Option<String>,
    workspace: Arc<Workspace>,
    store: PgStore,
    job: WorkspaceContext,
    link: Link,
    interaction: feishu_interaction::FeishuInteraction,
    avatar_dirs: Vec<PathBuf>,
}

const MAX_PRESET_AVATAR_BYTES: u64 = 2 * 1024 * 1024;

fn preset_avatar_filename(id: &str) -> Option<&'static str> {
    match id {
        "blue" => Some("plush-blue.png"),
        "green" => Some("plush-green.png"),
        "apricot" => Some("plush-apricot.png"),
        "iris" => Some("plush-iris.png"),
        "petal" => Some("plush-petal.png"),
        "slate" => Some("plush-slate.png"),
        "gold" => Some("plush-gold.png"),
        "lagoon" => Some("plush-lagoon.png"),
        "berry" => Some("plush-berry.png"),
        _ => None,
    }
}

fn validate_preset_filename(name: &str) -> Option<&'static str> {
    preset_avatar_filename(name.strip_prefix("plush-")?.strip_suffix(".png")?)
}

fn default_plush(bot_id: &str, first_id: &str) -> &'static str {
    const PLUSH: &[&str] = &["blue", "green", "apricot", "iris", "petal", "slate"];
    if bot_id.is_empty() || bot_id == first_id {
        return "blue";
    }
    let mut seed: u32 = 0;
    for unit in bot_id.encode_utf16() {
        seed = seed.wrapping_mul(31).wrapping_add(u32::from(unit));
    }
    PLUSH[(seed as usize) % PLUSH.len()]
}

fn resolve_preset_filename(
    saved: Option<&str>,
    bot_id: &str,
    first_id: Option<&str>,
) -> Option<&'static str> {
    if let Some(raw) = saved
        && let Ok(parsed) = serde_json::from_str::<Value>(raw)
        && let Ok(valid) = core_domain::domains::bots::appearance(&parsed)
    {
        return match (valid["kind"].as_str(), valid["id"].as_str()) {
            (Some("plush"), Some(id)) => preset_avatar_filename(id),
            // Custom images are handled before profile_asset; external bots have no preset PNG.
            _ => None,
        };
    }
    preset_avatar_filename(default_plush(bot_id, first_id.unwrap_or("")))
}

fn preset_avatar_dirs() -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    let mut push = |p: PathBuf| {
        if !p.as_os_str().is_empty() && !dirs.contains(&p) {
            dirs.push(p);
        }
    };
    if let Some(dir) = std::env::var_os("NEX_FEISHU_AVATARS_DIR") {
        push(PathBuf::from(dir));
    }
    for var in ["NEXBOT_UI_DIR", "CORE_UI_DIR"] {
        if let Some(dir) = std::env::var_os(var) {
            push(PathBuf::from(dir).join("feishu-avatars"));
        }
    }
    if let Ok(exe) = std::env::current_exe()
        && let Some(dir) = exe.parent()
    {
        push(dir.join("feishu-avatars"));
        push(dir.join("ui").join("feishu-avatars"));
        if let Some(parent) = dir.parent() {
            push(parent.join("ui").join("feishu-avatars"));
            if let Some(grand) = parent.parent() {
                push(grand.join("ui").join("feishu-avatars"));
            }
        }
    }
    if let Ok(cwd) = std::env::current_dir() {
        push(cwd.join("dist").join("personal").join("feishu-avatars"));
        push(cwd.join("ui").join("feishu-avatars"));
        push(cwd.join("public").join("feishu-avatars"));
    }
    dirs
}

fn read_preset_avatar(dirs: &[PathBuf], filename: &str) -> Option<Vec<u8>> {
    let safe_name = validate_preset_filename(filename)?;
    for dir in dirs {
        let Ok(canon_dir) = std::fs::canonicalize(dir) else {
            continue;
        };
        let candidate = canon_dir.join(safe_name);
        let Ok(canon_file) = std::fs::canonicalize(&candidate) else {
            continue;
        };
        if !canon_file.starts_with(&canon_dir) {
            continue;
        }
        let Ok(meta) = std::fs::metadata(&canon_file) else {
            continue;
        };
        if !meta.is_file() || meta.len() == 0 || meta.len() > MAX_PRESET_AVATAR_BYTES {
            continue;
        }
        let Ok(bytes) = std::fs::read(&canon_file) else {
            continue;
        };
        if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
            return Some(bytes);
        }
    }
    None
}

impl Channels for Ports {
    fn retired_app(&self) -> Option<&str> {
        self.retired_app.as_deref()
    }
    fn private(&self, app: &str) -> Result<CancellationToken> {
        let token = self.store.revoked();
        if token.is_cancelled() || app.trim().is_empty() || self.retired_app() == Some(app) {
            return Err(CoreError::StaleFence);
        }
        Ok(token.child_token())
    }
    fn scan<'a>(&'a self, token: &'a str, expires: i64) -> Reply<'a, ()> {
        Box::pin(async move {
            let reply: Value = self
                .link
                .post(
                    REGISTER_SCAN,
                    &ScanRoute {
                        digest: hash(token),
                        expires,
                    },
                )
                .await?;
            if reply["ok"] != true {
                return Err(CoreError::Busy);
            }
            Ok(())
        })
    }
    fn profile<'a>(&'a self, bot: &'a str) -> Reply<'a, String> {
        Box::pin(async move {
            self.workspace
                .channel_profile(&mut self.store.read(&self.job).await?, bot)
                .await
        })
    }
    fn profile_asset<'a>(&'a self, bot: &'a str) -> Reply<'a, Option<Vec<u8>>> {
        // Custom images are handled by D19 before this optional built-in preset lookup.
        Box::pin(async move {
            self.profile(bot).await?;
            let (saved, first_id) = self
                .store
                .read(&self.job)
                .await?
                .push_bot_appearance(bot)
                .await?;
            let Some(filename) =
                resolve_preset_filename(saved.as_deref(), bot, first_id.as_deref())
            else {
                return Ok(None);
            };
            let dirs = self.avatar_dirs.clone();
            tokio::task::spawn_blocking(move || read_preset_avatar(&dirs, filename))
                .await
                .map_err(|_| CoreError::Internal)
        })
    }
    fn configured(&self) -> bool {
        self.interaction.configured()
    }
    fn judge<'a>(&'a self, input: &'a Value) -> Reply<'a, Value> {
        self.interaction.judge(input)
    }
}
pub(super) fn install(
    state: http::AppState,
    auth: Arc<WorkspaceAuth>,
    keys: ChannelKeys,
    shared: Option<Shared>,
) -> Result<http::AppState> {
    let address = match &auth.endpoint {
        EdgeEndpoint::Loopback(addr) => addr.to_string(),
        #[cfg(unix)]
        EdgeEndpoint::Unix(path) => path.to_str().ok_or(CoreError::Invalid)?.to_owned(),
    };
    let wid = auth.wid;
    let link = || {
        Link::new(
            RouteTarget {
                wid,
                target: Target::Workspace,
            },
            auth.epoch,
            auth.outgoing.clone(),
            auth.incoming.clone(),
            &address,
        )
    };
    let workspace = state.service::<Arc<Workspace>>()?.as_ref().clone();
    let interaction = feishu_interaction::FeishuInteraction::from_env(
        &workspace.public_core,
        &workspace.workspace_core,
    );
    let ports = Arc::new(Ports {
        // Accept old config for exclusion only. Never construct a shared receiver.
        retired_app: shared.map(|s| s.app),
        store: state.store()?.clone(),
        job: state.service::<http::jobs::Authorization>()?.0.clone(),
        workspace: workspace.clone(),
        link: link()?,
        interaction,
        avatar_dirs: preset_avatar_dirs(),
    });
    let state = state.with_feishu(WorkspaceFeishu {
        wid,
        auth: auth.clone(),
        cipher: keys.feishu,
        vault: keys.vault,
        hooks: workspace.clone(),
        channels: ports,
        shared: None,
    })?;
    let state = super::wecom::install(state, auth.clone(), keys.wecom, keys.wecom_vault)?;
    Ok(state)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preset_avatar_whitelist_blocks_path_traversal_and_reads_valid_png() {
        assert_eq!(
            validate_preset_filename("plush-blue.png"),
            Some("plush-blue.png")
        );
        for bad in [
            "../plush-blue.png",
            "plush-blue.png/..",
            "feishu-avatars/plush-blue.png",
            "custom-123.png",
            "plush-red.png",
            "",
        ] {
            assert_eq!(validate_preset_filename(bad), None, "{bad}");
        }

        let dir = std::env::temp_dir().join(format!("nex-feishu-avatar-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let png = b"\x89PNG\r\n\x1a\nfake-png-body";
        std::fs::write(dir.join("plush-blue.png"), png).unwrap();
        std::fs::write(dir.join("plush-green.png"), b"not-a-png").unwrap();

        assert_eq!(
            read_preset_avatar(std::slice::from_ref(&dir), "plush-blue.png").as_deref(),
            Some(png.as_slice())
        );
        assert_eq!(
            read_preset_avatar(std::slice::from_ref(&dir), "plush-green.png"),
            None
        );
        assert_eq!(
            read_preset_avatar(std::slice::from_ref(&dir), "plush-apricot.png"),
            None
        );
        assert_eq!(
            read_preset_avatar(std::slice::from_ref(&dir), "../plush-blue.png"),
            None
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn resolve_preset_filename_matches_appearance_and_earliest_bot_default() {
        for id in ["gold", "lagoon", "berry"] {
            let saved = format!(r#"{{"kind":"plush","id":"{id}"}}"#);
            let name = format!("plush-{id}.png");
            assert_eq!(
                resolve_preset_filename(Some(&saved), "b1", Some("b1")),
                Some(name.as_str())
            );
            assert_eq!(validate_preset_filename(&name), Some(name.as_str()));
        }
        assert_eq!(
            resolve_preset_filename(None, "c", Some("b1")),
            Some("plush-iris.png")
        );
        assert_eq!(
            resolve_preset_filename(Some(r#"{"kind":"plush","id":"iris"}"#), "b2", Some("b1")),
            Some("plush-iris.png")
        );
        assert_eq!(
            resolve_preset_filename(
                Some(r#"{"kind":"custom","id":"avatar_123456"}"#),
                "b2",
                Some("b1")
            ),
            None
        );
        assert_eq!(
            resolve_preset_filename(None, "b1", Some("b1")),
            Some("plush-blue.png")
        );
        assert!(resolve_preset_filename(None, "b2", Some("b1")).is_some());
    }
}
