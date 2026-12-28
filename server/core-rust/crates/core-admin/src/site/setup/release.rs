//! The release identifier is over the original manifest bytes. Asset hashes
//! must come from that manifest, never from an inventory made at install time.
use super::*;
use crate::switch::mode::Mode;
use serde::Deserialize;
use std::{collections::BTreeSet, io::Read};
use unicode_normalization::UnicodeNormalization;

const ENTRIES: [&str; 3] = ["index.html", "personal.html", "html-preview.html"];
const MANIFEST_BYTES: u64 = 1 << 20;
const NODE_BYTES: u64 = 64 << 20;
const UI_BYTES: u64 = 1 << 30;
const MAX_ENTRIES: usize = 16_384;
const MAX_DEPTH: usize = 32;
const MAX_PATH_BYTES: usize = 1024;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Manifest {
    #[serde(deserialize_with = "object")]
    ui: Ui,
    #[serde(deserialize_with = "object")]
    node_return: NodeReturn,
    #[serde(flatten, deserialize_with = "unique_map")]
    _other: BTreeMap<String, serde::de::IgnoredAny>,
}

// A derived struct alone also accepts positional JSON arrays. Require named
// fields, without first collapsing duplicates into serde_json::Value.
fn object<'de, D: serde::Deserializer<'de>, T: Deserialize<'de>>(
    d: D,
) -> std::result::Result<T, D::Error> {
    struct Object<T>(std::marker::PhantomData<T>);
    impl<'de, T: Deserialize<'de>> serde::de::Visitor<'de> for Object<T> {
        type Value = T;
        fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str("a release manifest object")
        }
        fn visit_map<M: serde::de::MapAccess<'de>>(
            self,
            map: M,
        ) -> std::result::Result<T, M::Error> {
            T::deserialize(serde::de::value::MapAccessDeserializer::new(map))
        }
    }
    d.deserialize_map(Object(std::marker::PhantomData))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Ui {
    version: u8,
    #[serde(deserialize_with = "unique_map")]
    files: BTreeMap<String, String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct NodeReturn {
    version: u8,
    service_sha256: String,
    workspaces_sha256: String,
}

// Preserve other release metadata while rejecting duplicate fields before a
// map can silently overwrite them, including escaped spellings of the same key.
fn unique_map<'de, D: serde::Deserializer<'de>, T: Deserialize<'de>>(
    d: D,
) -> std::result::Result<BTreeMap<String, T>, D::Error> {
    struct Entries<T>(std::marker::PhantomData<T>);
    impl<'de, T: Deserialize<'de>> serde::de::Visitor<'de> for Entries<T> {
        type Value = BTreeMap<String, T>;
        fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str("unique manifest fields")
        }
        fn visit_map<M: serde::de::MapAccess<'de>>(
            self,
            mut input: M,
        ) -> std::result::Result<Self::Value, M::Error> {
            let mut entries = BTreeMap::new();
            while let Some((name, value)) = input.next_entry()? {
                if entries.insert(name, value).is_some() {
                    return Err(serde::de::Error::custom("duplicate manifest field"));
                }
            }
            Ok(entries)
        }
    }
    d.deserialize_map(Entries(std::marker::PhantomData))
}

// Compare the exact spelling to read_dir. Folding is only for detecting
// aliases. A normalized or decoded key is never passed to a filesystem API.
fn alias(leaf: &str) -> Result<String> {
    let key: String = leaf.nfkc().flat_map(char::to_lowercase).collect();
    if key.is_empty()
        || key.trim() != key
        || key.ends_with('.')
        || key.contains(['/', '\\', ':', '%', '?', '#'])
        || key.chars().any(char::is_control)
    {
        return Err("invalid UI path component".into());
    }
    Ok(key)
}

fn check_files(files: &BTreeMap<String, String>) -> Result<()> {
    if ENTRIES.iter().any(|name| !files.contains_key(*name))
        || files["index.html"] != files["personal.html"]
    {
        return Err("missing or inconsistent UI entry points".into());
    }
    let mut names = BTreeSet::new();
    for (name, hash) in files {
        if name.len() > MAX_PATH_BYTES
            || name.split('/').count() > MAX_DEPTH
            || hash.len() != 64
            || !hash
                .bytes()
                .all(|b| b.is_ascii_digit() || matches!(b, b'a'..=b'f'))
        {
            return Err("invalid UI file or digest".into());
        }
        let folded = name
            .split('/')
            .map(alias)
            .collect::<Result<Vec<_>>>()?
            .join("/");
        if !names.insert(folded) {
            return Err("aliased UI paths".into());
        }
    }
    Ok(())
}

// On macOS extended ACLs can grant write access independently of the mode.
// Release artifacts have no reason to carry per-service ACLs. Inspect bounded
// batches without a shell; the site's own search-only ACL is outside this tree.
#[cfg(target_os = "macos")]
fn check_acl(paths: &[PathBuf]) -> Result<()> {
    for batch in paths.chunks(64) {
        let listing = std::process::Command::new("/bin/ls")
            .env_clear()
            .args(["-lde"])
            .args(batch)
            .output()
            .map_err(|_| "release ACL")?;
        if !listing.status.success()
            || listing.stdout.iter().filter(|b| **b == b'\n').count() != batch.len()
        {
            return Err("unexpected release ACL".into());
        }
    }
    Ok(())
}

#[cfg(not(target_os = "macos"))]
fn check_acl(_: &[PathBuf]) -> Result<()> {
    Ok(())
}

#[cfg(windows)]
fn no_reparse(path: &Path) -> Result<()> {
    use std::os::windows::fs::MetadataExt;
    for component in path.ancestors() {
        if component
            .symlink_metadata()
            .map_err(|_| "release metadata")?
            .file_attributes()
            & 0x400
            != 0
        {
            return Err("linked release path".into());
        }
    }
    Ok(())
}

fn directory(path: &Path) -> Result<()> {
    check_node(path, true, ROOT, 0)?;
    #[cfg(windows)]
    no_reparse(path)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let mode = path
            .symlink_metadata()
            .map_err(|_| "release directory")?
            .mode();
        if mode & 0o7001 != 1 {
            return Err("unsafe release directory".into());
        }
    }
    Ok(())
}

fn open(path: &Path, service_readable: bool) -> Result<fs::File> {
    #[cfg(windows)]
    no_reparse(path)?;
    let file = objects::open(path, ROOT, 0)?;
    #[cfg(windows)]
    if winapi_util::file::information(&file)
        .map_err(|_| "link count")?
        .number_of_links()
        != 1
    {
        return Err("linked release file".into());
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let mode = file.metadata().map_err(|_| "release metadata")?.mode();
        if mode & 0o7000 != 0 || service_readable && mode & 4 == 0 {
            return Err("unsafe release file".into());
        }
    }
    #[cfg(not(unix))]
    let _ = service_readable;
    Ok(file)
}

fn artifact(path: &Path, expected: &str, required: bool, remaining: &mut u64) -> Result<()> {
    let input = open(path, true)?;
    let size = input.metadata().map_err(|_| "release metadata")?.len();
    if size > *remaining || required && size == 0 {
        return Err("release artifact size".into());
    }
    let mut input = input.take(size + 1);
    let mut context = digest::Context::new(&digest::SHA256);
    let mut buf = [0u8; 32768];
    loop {
        let n = input.read(&mut buf).map_err(|_| "release file read")?;
        if n == 0 {
            break;
        }
        context.update(&buf[..n]);
    }
    let actual: String = context
        .finish()
        .as_ref()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    if input.limit() != 1 || actual != expected {
        return Err("release file missing or changed".into());
    }
    *remaining -= size;
    Ok(())
}

fn ui(root: PathBuf, mut files: BTreeMap<String, String>) -> Result<()> {
    check_files(&files)?;
    let mut pending = vec![(root, String::new(), 1usize)];
    let mut remaining = UI_BYTES;
    let mut entries = MAX_ENTRIES;
    while let Some((dir, prefix, depth)) = pending.pop() {
        directory(&dir)?;
        let mut seen = BTreeSet::new();
        let mut children = Vec::new();
        for item in fs::read_dir(&dir).map_err(|_| "UI directory")? {
            // The manifest lists files only. An empty directory consumes an
            // entry and a path segment, including at the maximum depth.
            entries = entries.checked_sub(1).ok_or("too many UI entries")?;
            if depth > MAX_DEPTH {
                return Err("UI entry too deep".into());
            }
            let item = item.map_err(|_| "UI entry")?;
            let leaf = item.file_name().into_string().map_err(|_| "UI name")?;
            if !seen.insert(alias(&leaf)?) || prefix.len() + leaf.len() > MAX_PATH_BYTES {
                return Err("invalid or aliased UI entry".into());
            }
            let name = format!("{prefix}{leaf}");
            let kind = item.file_type().map_err(|_| "UI type")?;
            if kind.is_dir() {
                pending.push((item.path(), format!("{name}/"), depth + 1));
            } else if kind.is_file() {
                let expected = files.remove(&name).ok_or("unlisted UI file")?;
                artifact(
                    &item.path(),
                    &expected,
                    ENTRIES.contains(&name.as_str()),
                    &mut remaining,
                )?;
            } else {
                return Err("linked or non-regular UI entry".into());
            }
            children.push(item.path());
        }
        check_acl(&children)?;
    }
    if !files.is_empty() {
        return Err("missing UI files".into());
    }
    Ok(())
}

/// Once the pins exist, resolve the actual launcher again for both setup
/// and doctor. Never use the plan's cached path after a database callback.
pub(crate) fn installed(
    base: &Path,
    mode: Mode,
    label: &str,
    plist: &Path,
    data: &Path,
    uid: u32,
) -> Result<String> {
    let profile = if mode == Mode::Drill {
        DRILL
    } else {
        PRODUCTION
    };
    if uid != GUI || label != profile.label {
        return Err("unexpected ordinary Node identity".into());
    }
    #[cfg(unix)]
    let service = legacy_env::return_service(base, mode, label, plist, data, uid)
        .map_err(|_| "ordinary Node launcher or pin")?;
    #[cfg(not(unix))]
    let service = fixture_service(base, profile, plist, data)?;
    if mode == Mode::Drill {
        if service != base.join("node/core/service.js") {
            return Err("drill Node service".into());
        }
        return verify(base);
    }
    with_launcher(base, &service)
}

// The Windows rehearsal has no Unix owner metadata. Use the shared
// LaunchAgent resolver and the same root-pinned bytes as the installer.
#[cfg(not(unix))]
fn fixture_service(base: &Path, profile: Profile, plist: &Path, data: &Path) -> Result<PathBuf> {
    if !cfg!(all(test, windows)) {
        return Err("unsupported installation host".into());
    }
    let drill = profile == DRILL;
    let original = file(
        plist,
        if drill { ROOT } else { GUI },
        if drill { 0o600 } else { 0 },
    )?;
    let pins = base.join("launchd");
    let pin = |name: &str| file(&pins.join(format!("{}.{name}", profile.label)), ROOT, 0o600);
    if pin("sha256")? != sha(&original).as_bytes() {
        return Err("launch agent pin".into());
    }
    if drill {
        if original != DRILL.render(include_str!("drill-node.plist")).as_bytes() {
            return Err("drill launch agent".into());
        }
        return Ok(base.join("node/core/service.js"));
    }
    let home = data.parent().and_then(Path::parent);
    let selected = legacy_env::resolve(&original, profile.label, home, base, false, |path| {
        file(path, GUI, 0).map(Zeroizing::new)
    })?;
    if pin("launcher.sha256")?
        != selected
            .launcher_sha256
            .ok_or("launcher digest")?
            .as_bytes()
    {
        return Err("launcher pin".into());
    }
    selected
        .launcher_service
        .ok_or_else(|| "missing launcher".into())
}

pub(crate) fn verify(base: &Path) -> Result<String> {
    images(base, None)
}

pub(super) fn with_launcher(base: &Path, service: &Path) -> Result<String> {
    images(base, Some(service))
}

fn images(base: &Path, selected: Option<&Path>) -> Result<String> {
    check_node(base, true, ROOT, 0o700)?;
    let current = base.join("current");
    check_node(&current, true, ROOT, 0o755)?;
    let path = current.join("manifest.json");
    let root = current.join("ui");
    check_acl(&[current.clone(), path.clone(), root.clone()])?;
    let mut raw = Vec::new();
    open(&path, false)?
        .take(MANIFEST_BYTES + 1)
        .read_to_end(&mut raw)
        .map_err(|_| "release manifest")?;
    if raw.is_empty() || raw.len() as u64 > MANIFEST_BYTES {
        return Err("release manifest size".into());
    }
    let mut parser = serde_json::Deserializer::from_slice(&raw);
    let contents: Manifest = object(&mut parser)
        .and_then(|value| parser.end().map(|()| value))
        .map_err(|_| "invalid release manifest (ui and nodeReturn required)")?;
    let node = contents.node_return;
    if contents.ui.version != 1 || node.version != 1 {
        return Err("release manifest version".into());
    }
    ui(root, contents.ui.files)?;
    let node_dir = base.join("node/core");
    let depot = base.join("node");
    directory(&depot)?;
    directory(&node_dir)?;
    check_acl(&[
        depot,
        node_dir.clone(),
        node_dir.join("service.js"),
        node_dir.join("workspaces.js"),
    ])?;
    let release = sha(&raw);
    #[cfg(unix)]
    if let Some(service) = selected {
        crate::site::return_gate::verify_launcher_pair(&raw, &release, service, GUI)
            .map_err(|_| "missing or changed ordinary Node image")?;
    }
    for (name, sum) in [
        ("service.js", node.service_sha256),
        ("workspaces.js", node.workspaces_sha256),
    ] {
        let mut budget = NODE_BYTES;
        artifact(&node_dir.join(name), &sum, true, &mut budget)
            .map_err(|_| format!("missing or changed node/core/{name}"))?;
        #[cfg(not(unix))]
        if let Some(service) = selected {
            let mut budget = NODE_BYTES;
            artifact(&service.with_file_name(name), &sum, true, &mut budget)
                .map_err(|_| format!("missing or changed ordinary Node {name}"))?;
        }
    }
    Ok(release)
}
