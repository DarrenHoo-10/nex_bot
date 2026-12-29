//! Validate every file from the installed UI against the pinned release.
//! Walk actual directory entries: no manifest-controlled path is ever opened.
use super::*;
use std::fs;

const MAX_ENTRIES: usize = 16_384;
const MAX_BYTES: u64 = 1 << 30;
fn relative(name: &str) -> bool {
    name.len() <= 1024
        && name.split('/').count() <= 32
        && !name.split('/').any(|p| matches!(p, "" | "." | ".."))
        && !name.contains('\\')
        && !name.chars().any(char::is_control)
}

#[derive(Default)]
struct Budget {
    entries: usize,
    bytes: u64,
}
impl Budget {
    fn entry(&mut self, name: &str) -> Result<()> {
        if !relative(name) || self.entries >= MAX_ENTRIES {
            return Err(Failure::InvalidConfig);
        }
        self.entries += 1;
        Ok(())
    }
    fn file(&mut self, len: u64) -> Result<()> {
        self.bytes = self
            .bytes
            .checked_add(len)
            .filter(|v| *v <= MAX_BYTES)
            .ok_or(Failure::InvalidConfig)?;
        Ok(())
    }
}
const REQUIRED: [&str; 3] = ["index.html", "personal.html", "html-preview.html"];

#[derive(Deserialize)]
struct Release {
    #[serde(deserialize_with = "files::named")]
    ui: Ui,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Ui {
    version: u8,
    #[serde(deserialize_with = "unique_digests")]
    files: BTreeMap<String, String>,
}

fn unique_digests<'de, D: serde::Deserializer<'de>>(
    d: D,
) -> std::result::Result<BTreeMap<String, String>, D::Error> {
    struct Entries;
    impl<'de> serde::de::Visitor<'de> for Entries {
        type Value = BTreeMap<String, String>;
        fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str("distinct relative UI paths with SHA-256 digests")
        }
        fn visit_map<M: serde::de::MapAccess<'de>>(
            self,
            mut input: M,
        ) -> std::result::Result<Self::Value, M::Error> {
            let mut files = BTreeMap::new();
            while let Some((path, hash)) = input.next_entry::<String, String>()? {
                if files.len() >= MAX_ENTRIES
                    || !relative(&path)
                    || !valid_hash(&hash)
                    || files.insert(path, hash).is_some()
                {
                    return Err(serde::de::Error::custom("invalid UI file entry"));
                }
            }
            Ok(files)
        }
    }
    d.deserialize_map(Entries)
}

fn directory(path: &Path, _owner: u32) -> Result<()> {
    let m = path.symlink_metadata().map_err(|_| Failure::Permission)?;
    if !m.is_dir() {
        return Err(Failure::Permission);
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if m.uid() != _owner || m.mode() & 0o7022 != 0 || m.mode() & 1 == 0 {
            return Err(Failure::Permission);
        }
    }
    Ok(())
}

fn artifact(path: &Path, owner: u32, required: bool, public: bool) -> Result<fs::File> {
    fn checked(m: &fs::Metadata, _owner: u32, required: bool, _public: bool) -> Result<()> {
        if !m.is_file() || required && m.len() == 0 {
            return Err(Failure::InvalidConfig);
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            if m.uid() != _owner
                || m.nlink() != 1
                || m.mode() & 0o7022 != 0
                || (_public && m.mode() & 4 == 0)
            {
                return Err(Failure::Permission);
            }
        }
        Ok(())
    }
    checked(
        &path.symlink_metadata().map_err(|_| Failure::Permission)?,
        owner,
        required,
        public,
    )?;
    let mut op = fs::OpenOptions::new();
    op.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        op.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    let f = op.open(path).map_err(|_| Failure::Permission)?;
    checked(
        &f.metadata().map_err(|_| Failure::Permission)?,
        owner,
        required,
        public,
    )?;
    Ok(f)
}

pub(super) fn verify(base: &Path, release: &str) -> Result<()> {
    check(&base.join("current"), release, 0)
}
fn check(current: &Path, release: &str, owner: u32) -> Result<()> {
    if !current.is_absolute()
        || current
            .ancestors()
            .any(|p| !p.symlink_metadata().is_ok_and(|m| m.is_dir()))
    {
        return Err(Failure::Permission);
    }
    directory(current, owner)?;
    let mut raw = Vec::new();
    artifact(&current.join("manifest.json"), owner, true, false)?
        .take((1 << 20) + 1)
        .read_to_end(&mut raw)
        .map_err(|_| Failure::InvalidConfig)?;
    if raw.len() > 1 << 20 || digest(&raw) != release {
        return Err(Failure::Stale);
    }
    let mut parser = serde_json::Deserializer::from_slice(&raw);
    let Release {
        ui: Ui { version, mut files },
    } = files::named(&mut parser).map_err(|_| Failure::InvalidConfig)?;
    parser.end().map_err(|_| Failure::InvalidConfig)?;
    if version != 1
        || REQUIRED.iter().any(|name| !files.contains_key(*name))
        || files["index.html"] != files["personal.html"]
    {
        return Err(Failure::InvalidConfig);
    }
    let mut budget = Budget::default();
    let mut dirs = vec![(current.join("ui"), String::new())];
    while let Some((path, prefix)) = dirs.pop() {
        directory(&path, owner)?;
        for item in fs::read_dir(&path).map_err(|_| Failure::Permission)? {
            let item = item.map_err(|_| Failure::Permission)?;
            let leaf = item
                .file_name()
                .into_string()
                .map_err(|_| Failure::InvalidConfig)?;
            let name = format!("{prefix}{leaf}");
            budget.entry(&name)?;
            let ty = item.file_type().map_err(|_| Failure::Permission)?;
            if ty.is_dir() {
                dirs.push((item.path(), format!("{name}/")));
                continue;
            }
            if !ty.is_file() {
                return Err(Failure::Permission);
            }
            let expected = files.remove(&name).ok_or(Failure::Stale)?;
            let mut file = artifact(&item.path(), owner, REQUIRED.contains(&name.as_str()), true)?;
            let len = file.metadata().map_err(|_| Failure::Permission)?.len();
            budget.file(len)?;
            if files::hash_stream(&mut file)? != expected
                || file.metadata().map_err(|_| Failure::Permission)?.len() != len
            {
                return Err(Failure::Stale);
            }
        }
    }
    if !files.is_empty() {
        return Err(Failure::Stale);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    fn content(name: &str) -> &str {
        match name {
            "index.html" | "personal.html" => "<html>fixture</html>",
            "html-preview.html" => "<html>preview</html>",
            "assets/main.js" => "fixture-ui",
            _ => panic!("unexpected fixture"),
        }
    }
    fn tree() -> (files::Temporary, PathBuf, u32, String) {
        let tmp = files::Temporary::dir(&std::env::temp_dir()).unwrap();
        let current = tmp.path().canonicalize().unwrap().join("current");
        let ui = current.join("ui");
        fs::create_dir_all(ui.join("assets")).unwrap();
        #[cfg(unix)]
        let uid = {
            use std::os::unix::fs::{MetadataExt, PermissionsExt};
            for dir in [&current, &ui, &ui.join("assets")] {
                fs::set_permissions(dir, fs::Permissions::from_mode(0o755)).unwrap();
            }
            current.metadata().unwrap().uid()
        };
        #[cfg(not(unix))]
        let uid = 0;
        let mut files = BTreeMap::new();
        for path in REQUIRED.into_iter().chain(["assets/main.js"]) {
            write(&ui.join(path), content(path));
            files.insert(path, digest(content(path).as_bytes()));
        }
        let raw = json!({"ui":{"version":1,"files":files},"build":"fixture"}).to_string();
        write(&current.join("manifest.json"), &raw);
        (tmp, current, uid, raw)
    }
    fn write(file: &Path, bytes: &str) {
        fs::write(file, bytes).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(file, fs::Permissions::from_mode(0o644)).unwrap();
        }
    }
    #[test]
    fn release_covers_three_entries_and_exact_nested_assets() {
        let (_tmp, dir, uid, raw) = tree();
        let ui = dir.join("ui");
        let verify = || check(&dir, &digest(raw.as_bytes()), uid);
        verify().unwrap();
        for name in REQUIRED {
            let file = ui.join(name);
            write(&file, "");
            assert!(verify().is_err());
            write(&file, content(name));
            let mut missing: Value = serde_json::from_str(&raw).unwrap();
            missing["ui"]["files"].as_object_mut().unwrap().remove(name);
            let text = missing.to_string();
            fs::remove_file(&file).unwrap();
            write(&dir.join("manifest.json"), &text);
            assert_eq!(
                check(&dir, &digest(text.as_bytes()), uid),
                Err(Failure::InvalidConfig)
            );
            write(&dir.join("manifest.json"), &raw);
            write(&file, content(name));
        }
        write(&ui.join("assets/main.js"), "changed");
        assert!(verify().is_err());
        write(&ui.join("assets/main.js"), content("assets/main.js"));
        write(&ui.join("unlisted"), "more");
        assert!(verify().is_err());
        fs::remove_file(ui.join("unlisted")).unwrap();
        verify().unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(dir.join("manifest.json"), fs::Permissions::from_mode(0o600))
                .unwrap();
            verify().unwrap();
            fs::set_permissions(ui.join("personal.html"), fs::Permissions::from_mode(0o600))
                .unwrap();
            assert_eq!(verify(), Err(Failure::Permission));
            fs::set_permissions(ui.join("personal.html"), fs::Permissions::from_mode(0o644))
                .unwrap();
            assert!(check(&dir, &digest(raw.as_bytes()), uid + 1).is_err());
            let file = ui.join("assets/main.js");
            let moved = dir.join("outside");
            fs::rename(&file, &moved).unwrap();
            std::os::unix::fs::symlink(&moved, &file).unwrap();
            assert!(verify().is_err());
            fs::remove_file(&file).unwrap();
            fs::hard_link(&moved, &file).unwrap();
            assert!(verify().is_err());
        }
    }
    #[test]
    fn ui_rejects_duplicate_names_or_fields_and_unpinned_manifest_bytes() {
        let (_tmp, dir, uid, raw) = tree();
        let file = dir.join("manifest.json");
        write(&file, &format!("{raw}\n"));
        assert_eq!(
            check(&dir, &digest(raw.as_bytes()), uid),
            Err(Failure::Stale)
        );
        for text in [
            raw.replace("\"version\":1", "\"version\":1,\"version\":1"),
            raw.replace(
                "\"files\":{",
                &format!(
                    "\"files\":{{\"index.html\":\"{}\",",
                    digest(content("index.html").as_bytes())
                ),
            ),
            raw.replace("\"ui\":", "\"ui\":{},\"ui\":"),
            raw.replace("\"version\":1", "\"version\":1,\"extra\":0"),
            raw.replace("assets/main.js", "../outside"),
            raw.replace(
                &digest(content("index.html").as_bytes()),
                &digest(content("index.html").as_bytes()).to_uppercase(),
            ),
        ] {
            write(&file, &text);
            assert!(check(&dir, &digest(text.as_bytes()), uid).is_err());
        }
    }

    #[test]
    fn exact_shared_manifest_and_bounded_release_tree() {
        let (_tmp, dir, uid, _) = tree();
        let same = r#"{"build": "fixture", "ui": {"version": 1, "files": {"index.html": "3ec85d118c49f07362673b7837c60410d3f39e6fa73414a7c6fcd58094f87eb4", "personal.html": "3ec85d118c49f07362673b7837c60410d3f39e6fa73414a7c6fcd58094f87eb4", "html-preview.html": "f963f20be3594ca39129a2c9aa5234de25de4c420f1573df02b9ba1a299a2dd5", "assets/main.js": "fe9aded7cd602fc4de58dd86c60cee433b1797702db1fb563c59933c5828815a"}}, "nodeReturn": {"version": 1, "serviceSha256": "44136fa355b3678a1146ad16f7e8649e94fb4fc21fe77e8310c060f61caaff8a", "workspacesSha256": "685c275313851d69640edb2e016897909381d5a4fbc4b37fe30c77eca5198095"}}"#;
        let manifest = dir.join("manifest.json");
        write(&manifest, same);
        check(
            &dir,
            "493c69acee8027575d678584cd6e15626ad00d209fee9dd8a9aafe28bf45f902",
            uid,
        )
        .unwrap();
        let mut wrong: Value = serde_json::from_str(same).unwrap();
        wrong["ui"]["files"]["personal.html"] = wrong["ui"]["files"]["html-preview.html"].clone();
        let replacement = wrong.to_string();
        write(&manifest, &replacement);
        write(&dir.join("ui/personal.html"), content("html-preview.html"));
        assert_eq!(
            check(&dir, &digest(replacement.as_bytes()), uid),
            Err(Failure::InvalidConfig)
        );
        let mut budget = Budget {
            entries: MAX_ENTRIES - 1,
            bytes: MAX_BYTES - 1,
        };
        budget.entry("empty-directory").unwrap();
        assert!(budget.entry("another-directory").is_err());
        budget.file(1).unwrap();
        assert!(budget.file(1).is_err());
        assert!(relative(&"x".repeat(1024)));
        assert!(!relative(&"x".repeat(1025)));
        assert!(relative(&["x"; 32].join("/")));
        assert!(!relative(&["x"; 33].join("/")));
        for alias in ["../x", "./x", "a//b", "/x", "a\\b", ""] {
            assert!(!relative(alias));
        }
    }
}
