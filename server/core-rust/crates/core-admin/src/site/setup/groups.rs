use std::collections::BTreeMap;

pub(super) fn exact_members(
    members: &BTreeMap<String, Vec<u32>>,
    gid: u32,
    expected: &[&str],
) -> bool {
    members
        .iter()
        .all(|(user, gids)| gids.contains(&gid) == expected.contains(&user.as_str()))
        && expected.iter().all(|name| members.contains_key(*name))
}

pub(super) fn parse_legacy_acl(text: &str) -> Result<bool, String> {
    let mut found = false;
    for line in text.lines().skip(1) {
        if !line.trim().is_empty() {
            if found || !line.trim().ends_with(": user:_nex_edge allow search") {
                return Err("unexpected legacy ACL".into());
            }
            found = true;
        }
    }
    Ok(found)
}

// Root remains 0700. Named, non-inheritable search-only ACEs allow services
// to traverse it without being able to list the installation.
#[cfg(any(target_os = "macos", all(windows, test)))]
pub(super) fn missing_search(
    text: &str,
    desktop: &str,
) -> std::result::Result<Vec<String>, String> {
    let mut users = std::collections::BTreeSet::from([
        "_nex_edge",
        "_nex_work",
        "_nex_pg",
        "_nex_shadow",
        desktop,
    ]);
    for line in text.lines().skip(1).filter(|s| !s.trim().is_empty()) {
        let user = line
            .trim()
            .split_once(": user:")
            .and_then(|(_, rule)| rule.strip_suffix(" allow search"))
            .ok_or("unexpected site ACL")?;
        if !users.remove(user) {
            return Err("unexpected site ACL".into());
        }
    }
    Ok(users.into_iter().map(str::to_owned).collect())
}
