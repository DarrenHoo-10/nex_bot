//! Isolated `local-compose` wrapper over `composition::wecom::load_required`.
//! Production G must call `composition::wecom::load_required` directly; only
//! isolated local-compose fixtures may explicitly omit both manifest fields.
use super::Settings;
use crate::{
    composition::wecom::{CutoverSpec, load_required},
    domains::wecom::Cutover,
};
use core_domain::{CoreError, Result};
use std::path::Path;

/// Load and strictly validate the cutover WeCom inventory when configured.
/// Absent handoff (`None`, `None`) returns `Ok(None)` strictly for isolated
/// local-compose fixtures (never fabricating an empty manifest).
pub(super) fn load_optional(c: &Settings, config_dir: Option<&Path>) -> Result<Option<Cutover>> {
    let (path, expected_sha) = match (&c.wecom_inventory, &c.wecom_inventory_sha256) {
        (None, None) => return Ok(None),
        (Some(path), Some(sha256)) => (path, sha256),
        (Some(_), None) | (None, Some(_)) => return Err(CoreError::Invalid),
    };
    let dir = config_dir.ok_or(CoreError::Invalid)?;
    load_required(CutoverSpec {
        wid: c.wid,
        cut_id: c.cut_id,
        cut_epoch: c.cut_epoch,
        primary: c.primary,
        legacy: &c.legacy,
        config_dir: dir,
        inventory: path,
        sha256: expected_sha,
        owner_ref: &c.root,
    })
    .map(Some)
}

#[cfg(test)]
mod tests {
    use super::*;
    use core_domain::domains::{
        identity::{hex, sha},
        wecom::{DUPLICATE, WINDOW, invalid, now},
    };
    use std::{collections::BTreeSet, fs, path::PathBuf};
    use uuid::Uuid;

    struct TempSite(PathBuf);
    impl Drop for TempSite {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }
    impl TempSite {
        fn new() -> Self {
            let root = std::env::temp_dir()
                .canonicalize()
                .unwrap()
                .join(format!("nex-wecom-cfg-{}", Uuid::new_v4()));
            fs::create_dir_all(root.join("config")).unwrap();
            Self(root)
        }
        fn config_dir(&self) -> PathBuf {
            self.0.join("config")
        }
        fn write_private(&self, path: &Path, bytes: &[u8], mode: u32) {
            #[cfg(unix)]
            if path.exists() {
                fs::remove_file(path).unwrap();
            }
            fs::write(path, bytes).unwrap();
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
            }
            #[cfg(not(unix))]
            let _ = mode;
        }
    }

    fn base_settings(site: &TempSite, cut: Uuid, primary: Uuid, legacy: Uuid) -> Settings {
        let dummy = site.config_dir().join("dummy");
        site.write_private(&dummy, &[1; 32], 0o600);
        Settings {
            wid: Uuid::new_v4(),
            cut_id: cut,
            cut_epoch: 1,
            core_id: "core".into(),
            primary,
            workspace_epoch: 1,
            legacy: [legacy].into(),
            workspace: "127.0.0.1:8801".parse().unwrap(),
            node: "127.0.0.1:8803".parse().unwrap(),
            #[cfg(unix)]
            workspace_socket: None,
            #[cfg(unix)]
            node_socket: None,
            issuer: "127.0.0.1:8804".parse().unwrap(),
            _retired_handoff: None,
            wecom_inventory: None,
            wecom_inventory_sha256: None,
            origin: "http://127.0.0.1:8800".into(),
            ui: None,
            protection: site.0.clone(),
            g_to_w: dummy.clone(),
            w_to_g: dummy.clone(),
            g_to_n: dummy.clone(),
            bridge: dummy.clone(),
            index: dummy.clone(),
            root: dummy,
        }
    }

    #[tokio::test]
    async fn site_manifest_is_required_and_one_recover_opens_both_listeners() {
        use crate::compose::{Checked, EDGE_JOBS, Endpoint, ProviderClient, compose_checked};
        use crate::domains::wecom::{NodeWecomBridge, WecomReadiness};
        use crate::http::jobs::{Authorization, Phase, Run};
        use core_domain::domains::identity::Key;
        use core_store::postgres::fixture::{call, isolated};
        use tokio_util::sync::CancellationToken;
        isolated(|db|async move{
            let site=TempSite::new();
            #[cfg(unix)]{
                use std::os::unix::fs::PermissionsExt;
                fs::set_permissions(&site.0,fs::Permissions::from_mode(0o700)).unwrap();
            }
            let primary=sqlx::query_scalar("SELECT wid FROM control.workspace WHERE wid<>$1").bind(db.wid).fetch_one(&db.admin).await.unwrap();
            let settings=base_settings(&site,db.cut,primary,Uuid::new_v4());
            let build=|wecom_cutover|Checked{
                wid:db.wid,cut_id:db.cut,cut_epoch:1,workspace_epoch:1,primary,legacy:Default::default(),
                core_id:settings.core_id.clone(),origin:settings.origin.clone(),protection:site.0.clone(),ui:None,
                provider:ProviderClient::loopback(settings.issuer,None).unwrap(),
                workspace:Endpoint::Loopback(settings.workspace),node:Endpoint::Loopback(settings.node),
                root:zeroize::Zeroizing::new([31;32]),keys:[2u8,3,4,5,6].map(|n|Key::new(&[n;32]).unwrap()),
                primary_mode:Some(Box::new(||Ok(core_domain::site::Mode::Gateway))),wecom_cutover,
            };
            let store=db.edge_store().await;
            assert!(matches!(compose_checked(store.clone(),build(None),CancellationToken::new(),&[],None).await,Err(CoreError::MissingService)));
            let data=serde_json::to_vec(&serde_json::json!({"cut_id":db.cut,"cut_epoch":1,"accounts":{(primary.to_string()):[]}})).unwrap();
            let path=site.config_dir().join(format!("wecom-{}.json",db.cut));
            site.write_private(&path,&data,0o400);
            let cutover=load_required(CutoverSpec{wid:db.wid,cut_id:db.cut,cut_epoch:1,primary,
                legacy:&Default::default(),config_dir:&site.config_dir(),inventory:&path,sha256:&hex(&sha(&data)),owner_ref:&settings.root}).unwrap();
            let app=compose_checked(store.clone(),build(Some(cutover)),CancellationToken::new(),&[],None).await.unwrap();
            let public=app.public.service::<WecomReadiness>().unwrap();
            let internal=app.internal.service::<WecomReadiness>().unwrap();
            assert!(public.is_required()&&internal.is_required());
            assert_eq!(public.check(),Err(CoreError::Busy));
            assert_eq!(internal.check(),Err(CoreError::Busy));
            app.public.service::<Cutover>().unwrap();
            app.public.service::<NodeWecomBridge>().unwrap();
            let jobs=||EDGE_JOBS.iter().flat_map(|g|g.iter());
            for name in ["wecom.registry","wecom.legacy_bridge"]{
                assert_eq!(jobs().filter(|j|j.name==name).count(),1);
            }
            let ctx=app.public.service::<Authorization>().unwrap().0.clone();
            let fence=ctx.claim(&store,&call()).await.unwrap();
            let job=jobs().find(|j|j.name=="wecom.registry").unwrap();
            (job.run)(Run{state:app.public.clone(),context:ctx,fence,stop:app.public.shutdown.child_token(),phase:Phase::Recover}).await.unwrap();
            assert!(internal.is_ready()&&public.is_ready());
        }).await;
    }

    #[test]
    fn loader_enforces_fixed_path_privacy_sha256_strict_json_and_roster() {
        let site = TempSite::new();
        let cut = Uuid::new_v4();
        let primary = Uuid::new_v4();
        let legacy = Uuid::new_v4();
        let cfg_dir = site.config_dir();
        let inv_path = cfg_dir.join(format!("wecom-{cut}.json"));
        let at = now();
        let valid_json = format!(
            r#"{{"cut_id":"{cut}","cut_epoch":1,"accounts":{{"{primary}":[{{"bot":"w1","connector":"c1","created_at":1,"verified":true}}],"{legacy}":[{{"bot":"w1","connector":"c-old","created_at":{expired},"verified":false}}]}}}}"#,
            expired = at - WINDOW - 1_000,
        );
        let valid_sha = hex(&sha(valid_json.as_bytes()));
        site.write_private(&inv_path, valid_json.as_bytes(), 0o400);

        // Absent handoff preserves isolated fixture behavior without fabricating empty data.
        let mut settings = base_settings(&site, cut, primary, legacy);
        assert!(load_optional(&settings, Some(&cfg_dir)).unwrap().is_none());

        // Official load_required rejects missing manifest file.
        assert_eq!(
            load_required(CutoverSpec {
                wid: settings.wid,
                cut_id: cut,
                cut_epoch: 1,
                primary,
                legacy: &settings.legacy,
                config_dir: &cfg_dir,
                inventory: &cfg_dir.join(format!("wecom-{}.json", Uuid::new_v4())),
                sha256: &valid_sha,
                owner_ref: &settings.root,
            }),
            Err(CoreError::Invalid)
        );

        // Partial configuration is rejected.
        settings.wecom_inventory = Some(inv_path.clone());
        assert_eq!(
            load_optional(&settings, Some(&cfg_dir)),
            Err(CoreError::Invalid)
        );
        settings.wecom_inventory = None;
        settings.wecom_inventory_sha256 = Some(valid_sha.clone());
        assert_eq!(
            load_optional(&settings, Some(&cfg_dir)),
            Err(CoreError::Invalid)
        );

        // Valid fixed path + 0400 + exact lowercase SHA-256 succeeds.
        settings.wecom_inventory = Some(inv_path.clone());
        let loaded = load_optional(&settings, Some(&cfg_dir)).unwrap().unwrap();
        assert_eq!(loaded.expected, BTreeSet::from([primary, legacy]));
        assert_eq!(loaded.inventory.cut_id, cut);

        // Missing config_dir anchor is rejected.
        assert_eq!(load_optional(&settings, None), Err(CoreError::Invalid));

        // Uppercase or mismatched SHA-256 rejected.
        settings.wecom_inventory_sha256 = Some(valid_sha.to_uppercase());
        assert_eq!(
            load_optional(&settings, Some(&cfg_dir)),
            Err(CoreError::Invalid)
        );
        settings.wecom_inventory_sha256 = Some("0".repeat(64));
        assert_eq!(
            load_optional(&settings, Some(&cfg_dir)),
            Err(CoreError::Invalid)
        );
        settings.wecom_inventory_sha256 = Some(valid_sha.clone());

        // Arbitrary paths (other directory, wrong filename, traversal) rejected.
        let other_dir = site.0.join("other/config");
        fs::create_dir_all(&other_dir).unwrap();
        let other_file = other_dir.join(format!("wecom-{cut}.json"));
        site.write_private(&other_file, valid_json.as_bytes(), 0o600);
        settings.wecom_inventory = Some(other_file);
        assert_eq!(
            load_optional(&settings, Some(&cfg_dir)),
            Err(CoreError::Invalid)
        );

        let wrong_name = cfg_dir.join(format!("wecom-{}.json", Uuid::new_v4()));
        site.write_private(&wrong_name, valid_json.as_bytes(), 0o600);
        settings.wecom_inventory = Some(wrong_name);
        assert_eq!(
            load_optional(&settings, Some(&cfg_dir)),
            Err(CoreError::Invalid)
        );

        // Joining onto a Windows verbatim path can remove `..` before validation.
        for relative in [
            format!("../config/wecom-{cut}.json"),
            format!("./wecom-{cut}.json"),
        ] {
            let mut raw = cfg_dir.as_os_str().to_owned();
            raw.push(std::path::MAIN_SEPARATOR_STR);
            raw.push(relative.replace('/', std::path::MAIN_SEPARATOR_STR));
            assert_ne!(raw, inv_path.as_os_str());
            settings.wecom_inventory = Some(raw.into());
            assert_eq!(
                load_optional(&settings, Some(&cfg_dir)),
                Err(CoreError::Invalid)
            );
        }
        settings.wecom_inventory = Some(inv_path.clone());

        // Independent roster mismatch (missing legacy account) rejected.
        let missing_account =
            format!(r#"{{"cut_id":"{cut}","cut_epoch":1,"accounts":{{"{primary}":[]}}}}"#);
        site.write_private(&inv_path, missing_account.as_bytes(), 0o600);
        settings.wecom_inventory_sha256 = Some(hex(&sha(missing_account.as_bytes())));
        assert_eq!(
            load_optional(&settings, Some(&cfg_dir)),
            Err(CoreError::Forbidden)
        );

        // Cross-account live 15-minute collision rejected at load time.
        let live_collision = format!(
            r#"{{"cut_id":"{cut}","cut_epoch":1,"accounts":{{"{primary}":[{{"bot":"w1","connector":"c1","created_at":1,"verified":true}}],"{legacy}":[{{"bot":"w1","connector":"c2","created_at":{live},"verified":false}}]}}}}"#,
            live = at - 5_000,
        );
        site.write_private(&inv_path, live_collision.as_bytes(), 0o600);
        settings.wecom_inventory_sha256 = Some(hex(&sha(live_collision.as_bytes())));
        assert_eq!(
            load_optional(&settings, Some(&cfg_dir)),
            Err(invalid(DUPLICATE))
        );

        // Future unverified created_at (> now) rejected at load time.
        let future_unverified = format!(
            r#"{{"cut_id":"{cut}","cut_epoch":1,"accounts":{{"{primary}":[{{"bot":"w1","connector":"c1","created_at":{future},"verified":false}}],"{legacy}":[]}}}}"#,
            future = at + 60_000,
        );
        site.write_private(&inv_path, future_unverified.as_bytes(), 0o600);
        settings.wecom_inventory_sha256 = Some(hex(&sha(future_unverified.as_bytes())));
        assert_eq!(
            load_optional(&settings, Some(&cfg_dir)),
            Err(CoreError::Invalid)
        );

        // Duplicate JSON key and extra field rejected.
        for bad in [
            format!(
                r#"{{"cut_id":"{cut}","cut_epoch":1,"accounts":{{"{primary}":[],"{primary}":[],"{legacy}":[]}}}}"#
            ),
            format!(
                r#"{{"cut_id":"{cut}","cut_epoch":1,"accounts":{{"{primary}":[],"{legacy}":[]}},"extra":true}}"#
            ),
        ] {
            site.write_private(&inv_path, bad.as_bytes(), 0o600);
            settings.wecom_inventory_sha256 = Some(hex(&sha(bad.as_bytes())));
            assert_eq!(
                load_optional(&settings, Some(&cfg_dir)),
                Err(CoreError::Invalid)
            );
        }

        // Explicit empty arrays [] for all accounts in the roster succeed.
        let empty_ok = format!(
            r#"{{"cut_id":"{cut}","cut_epoch":1,"accounts":{{"{primary}":[],"{legacy}":[]}}}}"#
        );
        site.write_private(&inv_path, empty_ok.as_bytes(), 0o600);
        settings.wecom_inventory_sha256 = Some(hex(&sha(empty_ok.as_bytes())));
        assert!(load_optional(&settings, Some(&cfg_dir)).unwrap().is_some());

        #[cfg(unix)]
        {
            use std::os::unix::fs::{PermissionsExt, symlink};
            // Broad permissions or exec bit rejected.
            for mode in [0o640, 0o644, 0o700] {
                fs::set_permissions(&inv_path, fs::Permissions::from_mode(mode)).unwrap();
                assert_eq!(
                    load_optional(&settings, Some(&cfg_dir)),
                    Err(CoreError::Invalid)
                );
            }
            fs::set_permissions(&inv_path, fs::Permissions::from_mode(0o600)).unwrap();

            // Hardlink rejected.
            let hard = site.0.join("hardlink.json");
            fs::hard_link(&inv_path, &hard).unwrap();
            assert_eq!(
                load_optional(&settings, Some(&cfg_dir)),
                Err(CoreError::Invalid)
            );
            fs::remove_file(&hard).unwrap();
            assert!(load_optional(&settings, Some(&cfg_dir)).unwrap().is_some());

            // File symlink rejected.
            let real = site.0.join("real.json");
            site.write_private(&real, empty_ok.as_bytes(), 0o600);
            fs::remove_file(&inv_path).unwrap();
            symlink(&real, &inv_path).unwrap();
            assert_eq!(
                load_optional(&settings, Some(&cfg_dir)),
                Err(CoreError::Invalid)
            );
            fs::remove_file(&inv_path).unwrap();

            // Parent directory symlink rejected.
            let real_dir = site.0.join("real-cfg");
            fs::create_dir(&real_dir).unwrap();
            let real_target = real_dir.join(format!("wecom-{cut}.json"));
            site.write_private(&real_target, empty_ok.as_bytes(), 0o600);
            let sym_base = site.0.join("sym-base");
            fs::create_dir(&sym_base).unwrap();
            let sym_cfg = sym_base.join("config");
            symlink(&real_dir, &sym_cfg).unwrap();
            settings.wecom_inventory = Some(sym_cfg.join(format!("wecom-{cut}.json")));
            assert_eq!(
                load_optional(&settings, Some(&sym_cfg)),
                Err(CoreError::Invalid)
            );
        }
    }
}
