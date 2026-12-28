//! Fixed destinations. No command-line option, environment variable or
//! working directory can select a site or supply an alternate endpoint.
use super::*;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Profile {
    pub name: &'static str,
    pub root: &'static str,
    pub prefix: &'static str,
    pub label: &'static str,
    pub http: u16,
    pub primary: u16,
    pub restore: u16,
}
pub(crate) const PRODUCTION: Profile = Profile {
    name: "production",
    root: BASE,
    prefix: "cn.nexorai.core",
    label: LABEL,
    http: 8799,
    primary: 55432,
    restore: 55433,
};
pub(crate) const DRILL: Profile = Profile {
    name: "drill",
    root: "/Users/Shared/nexbot-drill",
    prefix: "cn.nexorai.drill",
    label: "cn.nexorai.drill.node",
    http: 18799,
    primary: 56432,
    restore: 56433,
};

#[cfg(all(test, unix))]
pub(crate) fn rendered_drill_node() -> String {
    DRILL.render(include_str!("drill-node.plist"))
}

impl Profile {
    pub(super) fn render(self, s: &str) -> String {
        if self == PRODUCTION {
            return s.to_owned();
        }
        s.replace(BASE, self.root)
            .replace(LABEL, self.label)
            .replace(PRODUCTION.prefix, self.prefix)
            .replace("55432", &self.primary.to_string())
            .replace("55433", &self.restore.to_string())
            .replace("8799", &self.http.to_string())
    }
    pub(super) fn root_matches(self, path: &Path) -> bool {
        path == Path::new(self.root)
    }
    pub(super) fn job(self, id: &str) -> String {
        format!("{}.{}", self.prefix, id)
    }
}

// Both scripts are data read by the workspace's Node executable.
// Require a traversable, non-writable release path down to the PDF.js entry.
#[cfg(any(unix, test))]
pub(crate) fn check_runner(base: &Path) -> Result<()> {
    let runner = base.join("current/server/core-rust/pi-runner");
    for dir in [
        "current/server",
        "current/server/core-rust",
        "current/server/core-rust/pi-runner",
    ] {
        check_node(&base.join(dir), true, ROOT, 0o755)?;
    }
    for dir in [
        "node_modules",
        "node_modules/pdfjs-dist",
        "node_modules/pdfjs-dist/legacy",
        "node_modules/pdfjs-dist/legacy/build",
    ] {
        check_node(&runner.join(dir), true, ROOT, 0o755)?;
    }
    for name in [
        "index.ts",
        "pdf.mjs",
        "node_modules/pdfjs-dist/legacy/build/pdf.mjs",
    ] {
        let path = runner.join(name);
        check_node(&path, false, ROOT, 0o644).map_err(|_| format!("invalid runner file {name}"))?;
        if fs::metadata(path).map_err(|_| "runner metadata")?.len() == 0 {
            return Err(format!("empty runner file {name}"));
        }
    }
    Ok(())
}

#[cfg(unix)]
pub(super) fn installed() -> Result<Profile> {
    let exe = std::env::current_exe().map_err(|_| "installer executable")?;
    for site in [PRODUCTION, DRILL] {
        let base = Path::new(site.root);
        for program in ["current/bin/core-admin", "ops/core-admin"] {
            if exe != base.join(program) {
                continue;
            }
            check_node(base, true, ROOT, 0o700)?;
            for parent in exe.ancestors().skip(1).take_while(|p| *p != base) {
                check_node(parent, true, ROOT, 0)?;
            }
            for dir in ["current", "current/bin", "current/migrations"] {
                check_node(&base.join(dir), true, ROOT, 0o755)?;
            }
            check_runner(base)?;
            let staged = base.join("current/bin/core-admin");
            check_node(&staged, false, ROOT, 0o755)?;
            // The private dispatcher must run the exact staged release.
            if program == "ops/core-admin"
                && file(&exe, ROOT, 0o700)? != file(&staged, ROOT, 0o755)?
            {
                return Err("installer release mismatch".into());
            }
            return Ok(site);
        }
    }
    Err("installer outside pinned site".into())
}

impl Host {
    pub(super) fn validate_root(&self) -> Result<()> {
        if ![PRODUCTION, DRILL].contains(&self.profile) {
            return Err("unrecognized site settings".into());
        }
        if !self.profile.root_matches(&self.base) {
            #[cfg(all(test, windows))]
            if self.base.file_name() == Path::new(self.profile.root).file_name() {
                return check_node(&self.base, true, ROOT, 0o700);
            }
            return Err("wrong site root".into());
        }
        check_node(&self.base, true, ROOT, 0o700)
    }
    pub(super) fn data(&self) -> PathBuf {
        if self.profile == DRILL {
            self.base.join("source")
        } else {
            self.home.join("nexbot/data")
        }
    }
    pub(super) fn node_plist(&self) -> PathBuf {
        let dir = if self.profile == DRILL {
            self.base.join("launchd")
        } else {
            self.home.join("Library/LaunchAgents")
        };
        dir.join(format!("{}.plist", self.profile.label))
    }
    pub(super) fn marker(&self, p: &mut Plan, ids: &mut layout::Identities) -> Result<()> {
        let marker = self.data().join(".nexbot-drill");
        objects::parents(&marker)?;
        if self.profile == PRODUCTION {
            if self.data().starts_with(DRILL.root)
                || marker.try_exists().map_err(|_| "marker metadata")?
            {
                return Err("drill source cannot be used in production".into());
            }
            return Ok(());
        }
        if self.node != self.base.join("node/bin/node") || self.origin != "https://127.0.0.1:18799"
        {
            return Err("drill endpoints must be local".into());
        }
        let (wid, edge) = if marker.try_exists().map_err(|_| "marker metadata")? {
            #[derive(serde::Deserialize)]
            #[serde(deny_unknown_fields)]
            struct Marker {
                wid: Uuid,
                edge: Uuid,
            }
            let m: Marker =
                serde_json::from_slice(&file(&marker, ROOT, 0o600)?).map_err(|_| "drill marker")?;
            (m.wid, m.edge)
        } else {
            if self
                .base
                .join("control/operations.json")
                .try_exists()
                .map_err(|_| "operations metadata")?
                || self
                    .base
                    .join("control/site.json")
                    .try_exists()
                    .map_err(|_| "site metadata")?
            {
                return Err("missing drill marker".into());
            }
            (Uuid::new_v4(), Uuid::new_v4())
        };
        if wid == edge
            || [wid, edge]
                .iter()
                .any(|u| u.get_version_num() != 4 || [ids.main, ids.edge].contains(u))
        {
            return Err("drill marker identifiers".into());
        }
        ids.main = wid;
        ids.edge = edge;
        ids.accounts = ids
            .accounts
            .values()
            .map(|k| (layout::id("drill", &format!("{wid}/{k}")), k.clone()))
            .collect();
        // First durable item. Every interrupted install must reuse these IDs.
        p.config(
            "source/.nexbot-drill",
            ROOT,
            &json!({"wid":wid,"edge":edge}),
        )?;
        Ok(())
    }
}

#[cfg(target_os = "macos")]
pub(super) fn search(h: &Host, fix: bool) -> Result<Vec<String>> {
    let check = || {
        let ls = std::process::Command::new("/bin/ls")
            .env_clear()
            .arg("-lde")
            .arg(&h.base)
            .output()
            .map_err(|_| "site ACL inspect")?;
        if !ls.status.success() {
            return Err("site ACL inspect".to_owned());
        }
        super::groups::missing_search(
            std::str::from_utf8(&ls.stdout).map_err(|_| "site ACL encoding")?,
            &h.desktop,
        )
    };
    let missing = check()?;
    if fix && !missing.is_empty() {
        for user in &missing {
            if !std::process::Command::new("/bin/chmod")
                .env_clear()
                .arg("+a")
                .arg(format!("user:{user} allow search"))
                .arg(&h.base)
                .status()
                .is_ok_and(|e| e.success())
            {
                return Err("site traversal ACL".into());
            }
        }
        if !check()?.is_empty() {
            return Err("site traversal ACL incomplete".into());
        }
        crate::switch::files::sync_dir(&h.base).map_err(|_| "site ACL sync")?;
    }
    Ok(missing)
}
#[cfg(not(target_os = "macos"))]
pub(super) fn search(_h: &Host, _fix: bool) -> Result<Vec<String>> {
    Ok(Vec::new())
}
