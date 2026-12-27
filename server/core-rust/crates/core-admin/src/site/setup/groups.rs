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
