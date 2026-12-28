//! The site services consume the release pinned by setup. W never opens UI
//! files. Only G walks the installed tree and streams its contents.
use crate::domains::identity::{hex, sha};
use core_wire::health::{digest, unique_map};
use ring::digest as ring_digest;
use serde::Deserialize;
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    io::{self, Read},
    path::{Path, PathBuf},
};
use unicode_normalization::UnicodeNormalization;

pub const MANIFEST_BYTES: u64 = 1 << 20;
const ENTRIES: [&str; 3] = ["index.html", "personal.html", "html-preview.html"];
fn invalid() -> io::Error {
    io::ErrorKind::InvalidData.into()
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Manifest {
    #[serde(deserialize_with = "named")]
    ui: Ui,
    #[serde(deserialize_with = "named")]
    node_return: NodeReturn,
    #[serde(flatten, deserialize_with = "unique_map")]
    _metadata: BTreeMap<String, serde::de::IgnoredAny>,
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
// As in the setup reader, reject positional arrays before serde can
// deserialize them as structs. Keep duplicate keys visible to the visitor.
fn named<'de, D: serde::Deserializer<'de>, T: Deserialize<'de>>(d: D) -> Result<T, D::Error> {
    struct Named<T>(std::marker::PhantomData<T>);
    impl<'de, T: Deserialize<'de>> serde::de::Visitor<'de> for Named<T> {
        type Value = T;
        fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str("a release manifest object")
        }
        fn visit_map<A: serde::de::MapAccess<'de>>(self, map: A) -> Result<T, A::Error> {
            T::deserialize(serde::de::value::MapAccessDeserializer::new(map))
        }
    }
    d.deserialize_map(Named(std::marker::PhantomData))
}

fn alias(part: &str) -> io::Result<String> {
    let fold: String = part.nfkc().flat_map(char::to_lowercase).collect();
    if fold.is_empty()
        || fold.trim() != fold
        || fold.ends_with('.')
        || fold.contains(['/', '\\', ':', '%', '?', '#'])
        || fold.chars().any(char::is_control)
    {
        return Err(invalid());
    }
    Ok(fold)
}
impl Manifest {
    pub fn pinned(bytes: &[u8], expected: &str) -> io::Result<Self> {
        if bytes.is_empty() || bytes.len() as u64 > MANIFEST_BYTES || hex(&sha(bytes)) != expected {
            return Err(invalid());
        }
        let mut de = serde_json::Deserializer::from_slice(bytes);
        let record: Self = named(&mut de)?;
        de.end()?;
        let files = &record.ui.files;
        if record.ui.version != 1
            || record.node_return.version != 1
            || !digest(&record.node_return.service_sha256)
            || !digest(&record.node_return.workspaces_sha256)
            || files.len() > 16384
            || ENTRIES.iter().any(|n| !files.contains_key(*n))
            || files["personal.html"] != files["index.html"]
        {
            return Err(invalid());
        }
        let mut names = BTreeSet::new();
        for (path, hash) in files {
            if !digest(hash) || path.len() > 1024 || path.split('/').count() > 32 {
                return Err(invalid());
            }
            let key = path.split('/').map(alias).collect::<io::Result<Vec<_>>>()?;
            if !names.insert(key) {
                return Err(invalid());
            }
        }
        Ok(record)
    }
    pub fn verify_ui(
        self,
        root: &Path,
        dir: impl Fn(&Path) -> io::Result<()>,
        open: impl Fn(&Path) -> io::Result<fs::File>,
    ) -> io::Result<()> {
        self.scan(root, dir, open, 16_384)
    }
    fn scan(
        self,
        root: &Path,
        dir: impl Fn(&Path) -> io::Result<()>,
        open: impl Fn(&Path) -> io::Result<fs::File>,
        mut left: usize,
    ) -> io::Result<()> {
        let mut files = self.ui.files;
        let mut bytes = 1_u64 << 30;
        let mut pending = vec![(root.to_owned(), String::new(), 1)];
        while let Some((path, prefix, depth)) = pending.pop() {
            dir(&path)?;
            let mut seen = BTreeSet::new();
            let mut children = Vec::new();
            for item in fs::read_dir(path)? {
                left = left.checked_sub(1).ok_or_else(invalid)?;
                if depth > 32 {
                    return Err(invalid());
                }
                let item = item?;
                let part = item.file_name().into_string().map_err(|_| invalid())?;
                if prefix.len() + part.len() > 1024 || !seen.insert(alias(&part)?) {
                    return Err(invalid());
                }
                let name = format!("{prefix}{part}");
                let kind = item.file_type()?;
                if kind.is_dir() {
                    // Empty directories are allowed, including the last
                    // segment. Only actual children consume another level.
                    pending.push((item.path(), format!("{name}/"), depth + 1));
                } else if kind.is_file() {
                    let hash = files.remove(&name).ok_or_else(invalid)?;
                    let f = open(&item.path())?;
                    let len = f.metadata()?.len();
                    if len == 0 && ENTRIES.contains(&name.as_str()) {
                        return Err(invalid());
                    }
                    bytes = bytes.checked_sub(len).ok_or_else(invalid)?;
                    let mut input = f.take(len + 1);
                    let mut hasher = ring_digest::Context::new(&ring_digest::SHA256);
                    let mut buf = [0; 32 * 1024];
                    loop {
                        let n = input.read(&mut buf)?;
                        if n == 0 {
                            break;
                        }
                        hasher.update(&buf[..n]);
                    }
                    if input.limit() != 1 || hex(hasher.finish().as_ref()) != hash {
                        return Err(invalid());
                    }
                } else {
                    return Err(invalid());
                }
                children.push(item.path());
            }
            check_acl(&children)?;
        }
        if !files.is_empty() {
            return Err(invalid());
        }
        Ok(())
    }
}
pub fn check_acl(paths: &[PathBuf]) -> io::Result<()> {
    #[cfg(target_os = "macos")]
    for batch in paths.chunks(64) {
        let listing = std::process::Command::new("/bin/ls")
            .env_clear()
            .arg("-lde")
            .args(batch)
            .output()?;
        if !listing.status.success()
            || listing.stdout.iter().filter(|b| **b == b'\n').count() != batch.len()
        {
            return Err(invalid());
        }
    }
    #[cfg(not(target_os = "macos"))]
    let _ = paths;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    const SAMPLE: &[u8] = include_bytes!("../../../../fixtures/switch/site-manifest.json");
    const RELEASE: &str = "493c69acee8027575d678584cd6e15626ad00d209fee9dd8a9aafe28bf45f902";
    const INDEX: &str = "<html>fixture</html>";
    const PREVIEW: &str = "<html>preview</html>";

    #[test]
    fn release_is_pinned_before_parsing_and_requires_named_sections() {
        assert_eq!(SAMPLE.len(), 598);
        assert!(Manifest::pinned(SAMPLE, RELEASE).is_ok());
        let mut changed = SAMPLE.to_vec();
        changed.push(b' ');
        assert!(Manifest::pinned(&changed, RELEASE).is_err());
        changed.resize(MANIFEST_BYTES as usize + 1, b' ');
        assert!(Manifest::pinned(&changed, &hex(&sha(&changed))).is_err());
        let raw = std::str::from_utf8(SAMPLE).unwrap();
        for bad in [
            raw.replace("\"build\":", r#""bu\u0069ld": 1, "build":"#),
            raw.replace("\"ui\":", r#""\u0075i": {}, "ui":"#),
            raw.replace("\"index.html\":", r#""\u0069ndex.html": "", "index.html":"#),
            raw.replace("nodeReturn", "node"),
            raw.replace("\"version\": 1", "\"version\": 2"),
            raw.replace("assets/main.js", "assets/../main.js"),
            raw.replace("assets/main.js", "PERSONAL.HTML"),
            raw.replace("assets/main.js", &format!("{}b", "a/".repeat(32))),
            raw.replace("assets/main.js", &"z".repeat(1025)),
        ] {
            let bytes = bad.as_bytes();
            assert!(Manifest::pinned(bytes, &hex(&sha(bytes))).is_err());
        }
        for section in ["nodeReturn", "ui", "personal.html"] {
            let mut m: serde_json::Value = serde_json::from_slice(SAMPLE).unwrap();
            match section {
                "ui" => m["ui"] = json!([1, m["ui"]["files"]]),
                "nodeReturn" => {
                    m["nodeReturn"] = json!([
                        1,
                        m["nodeReturn"]["serviceSha256"],
                        m["nodeReturn"]["workspacesSha256"]
                    ])
                }
                _ => {
                    m["ui"]["files"]["personal.html"] =
                        m["ui"]["files"]["html-preview.html"].clone()
                }
            }
            let bytes = serde_json::to_vec(&m).unwrap();
            assert!(Manifest::pinned(&bytes, &hex(&sha(&bytes))).is_err());
        }
    }

    #[test]
    fn ui_scan_matches_real_entries_and_hashes_both_identical_pages() {
        let root = std::env::temp_dir().join(format!("nex-ui-{}", uuid::Uuid::new_v4()));
        fs::create_dir(&root).unwrap();
        fs::create_dir(root.join("assets")).unwrap();
        let sources = [
            ("index.html", INDEX),
            ("personal.html", INDEX),
            ("html-preview.html", PREVIEW),
            ("assets/main.js", "fixture-ui"),
        ];
        for (name, data) in sources {
            fs::write(root.join(name), data).unwrap();
        }
        let verify = || {
            Manifest::pinned(SAMPLE, RELEASE).unwrap().verify_ui(
                &root,
                |_| Ok(()),
                |p| fs::File::open(p),
            )
        };
        verify().unwrap();
        for (name, data) in sources {
            fs::write(root.join(name), b"changed").unwrap();
            assert!(verify().is_err());
            fs::write(root.join(name), data).unwrap();
        }
        let empty = root.join("empty");
        fs::create_dir(&empty).unwrap();
        verify().unwrap();
        let bounded = |n| {
            Manifest::pinned(SAMPLE, RELEASE).unwrap().scan(
                &root,
                |_| Ok(()),
                |p| fs::File::open(p),
                n,
            )
        };
        bounded(6).unwrap();
        assert!(bounded(5).is_err());
        fs::write(empty.join("extra"), []).unwrap();
        assert!(verify().is_err());
        fs::remove_file(empty.join("extra")).unwrap();
        let mut deepest = empty.clone();
        for _ in 1..32 {
            deepest.push("x");
            fs::create_dir(&deepest).unwrap();
        }
        verify().unwrap();
        fs::create_dir(deepest.join("x")).unwrap();
        assert!(verify().is_err());
        fs::remove_dir(deepest.join("x")).unwrap();
        for _ in 1..32 {
            fs::remove_dir(&deepest).unwrap();
            deepest.pop();
        }
        fs::remove_dir(root.join("empty")).unwrap();
        fs::write(root.join("extra"), []).unwrap();
        assert!(verify().is_err());
        fs::remove_file(root.join("extra")).unwrap();
        for (name, _) in sources {
            fs::remove_file(root.join(name)).unwrap();
        }
        assert!(verify().is_err());
        fs::remove_dir(root.join("assets")).unwrap();
        fs::remove_dir(root).unwrap();
    }
}
