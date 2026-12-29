use super::*;
use core_domain::domains::library::projects::folder;
use std::collections::HashMap;

fn normalize_path(raw: &str) -> String {
    let s = raw.trim().replace('\\', "/");
    let s = s.strip_prefix("//?/").unwrap_or(&s);
    let mut path = if s == "/" || s.len() == 3 && s.ends_with(":/") {
        s.to_owned()
    } else {
        s.trim_end_matches('/').to_owned()
    };
    if path.as_bytes().get(1) == Some(&b':') && path.as_bytes()[0].is_ascii_alphabetic() {
        path[..1].make_ascii_lowercase();
    }
    path
}
pub(super) struct ProjectMap {
    roots: HashMap<(String, String), String>,
    aliases: HashMap<String, String>,
}
impl ProjectMap {
    pub(super) fn resolve(
        &self,
        cwd: &str,
        root: Option<&str>,
        device: Option<&str>,
    ) -> Option<String> {
        let clean = normalize_path(cwd);
        let path = root
            .filter(|s| !s.is_empty())
            .or_else(|| {
                self.roots
                    .get(&(device.unwrap_or_default().into(), clean.clone()))
                    .map(String::as_str)
            })
            .unwrap_or(&clean);
        let (key, loose) = folder(path);
        if loose {
            return None;
        }
        let key = key?;
        Some(self.aliases.get(&key).cloned().unwrap_or(key))
    }
}
impl<M: Send> PgTx<M> {
    pub(super) async fn project_map(&mut self) -> Result<ProjectMap> {
        let aliases = sqlx::query_as::<_, (String, String)>(
            "SELECT project_key,target FROM app.matter_aliases WHERE wid=app.current_wid()",
        )
        .fetch_all(self.connection())
        .await
        .map_err(db_error)?
        .into_iter()
        .collect();
        let mut roots = HashMap::new();
        let sessions: bool = val!(
            self,
            "SELECT to_regclass('app.cli_agent_sessions') IS NOT NULL"
        );
        if sessions {
            let rows:Vec<(String,String,Option<String>)>=sqlx::query_as("SELECT device_id,cwd,to_jsonb(s)->>'repo_root' FROM app.cli_agent_sessions s WHERE wid=app.current_wid() AND hidden=0
                AND NOT EXISTS(SELECT FROM app.group_cli_sessions g WHERE g.wid=s.wid AND g.session_key=s.key)
                AND NOT EXISTS(SELECT FROM app.cli_team_workers t WHERE t.wid=s.wid AND t.session_key=s.key)
                ORDER BY last_activity_at,key").fetch_all(self.connection()).await.map_err(db_error)?;
            for (device, cwd, root) in rows {
                let path = normalize_path(&cwd);
                if path.is_empty() {
                    continue;
                }
                let resolved = root.unwrap_or_else(|| path.clone());
                roots.insert((device, path.clone()), resolved.clone());
                roots.insert((String::new(), path), resolved);
            }
        }
        Ok(ProjectMap { roots, aliases })
    }
    pub async fn memory_project(
        &mut self,
        cwd: &str,
        root: Option<&str>,
        device: Option<&str>,
    ) -> Result<Option<String>> {
        Ok(self.project_map().await?.resolve(cwd, root, device))
    }
    pub(super) async fn recent_memory_projects(&mut self) -> Result<Vec<String>> {
        let roots:Vec<String>=vals!(self,"SELECT s.repo_root FROM app.cli_agent_sessions s
            WHERE s.wid=app.current_wid() AND s.hidden=0 AND s.repo_root IS NOT NULL AND s.last_activity_at>=$1
            AND NOT EXISTS(SELECT FROM app.group_cli_sessions g WHERE g.wid=s.wid AND g.session_key=s.key)
            AND NOT EXISTS(SELECT FROM app.cli_team_workers t WHERE t.wid=s.wid AND t.session_key=s.key)
            GROUP BY s.repo_root ORDER BY max(s.last_activity_at) DESC,s.repo_root LIMIT 256",now()-90*86400000i64);
        let books:Vec<String>=vals!(self,"SELECT project_key FROM app.kb_books WHERE wid=app.current_wid()
            AND project_key IS NOT NULL UNION SELECT project_key FROM app.matter_aliases WHERE wid=app.current_wid()");
        let mut projects = Vec::new();
        for path in roots {
            if let (Some(name), false) = folder(&path)
                && !books.contains(&name)
                && !projects.contains(&name)
                && validate_content("", &name).is_ok()
                && !permission_memory(&name)
            {
                projects.push(name)
            }
        }
        Ok(projects)
    }
    pub(super) async fn folder_targets(&mut self) -> Result<HashMap<String, Vec<String>>> {
        let map = self.project_map().await?;
        let mut out = HashMap::<String, Vec<String>>::new();
        for ((dev, path), root) in &map.roots {
            if dev.is_empty() {
                continue;
            }
            if let Some(key) = folder(path).0 {
                let dest = map.resolve(path, Some(root), Some(dev)).unwrap_or_default();
                let values = out.entry(key).or_default();
                if !values.contains(&dest) {
                    values.push(dest);
                }
            }
        }
        Ok(out)
    }
}
#[test]
fn directory_and_worktree_resolution() {
    let map = ProjectMap {
        aliases: HashMap::from([("repo".into(), "alias".into())]),
        roots: HashMap::from([(("dev".into(), "c:/src/child".into()), "C:/src/repo".into())]),
    };
    assert_eq!(
        map.resolve(r"\\?\C:\src\child\", None, Some("dev"))
            .as_deref(),
        Some("alias")
    );
    assert_eq!(
        map.resolve("/home/u/repo/.claude/worktrees/feature", None, None)
            .as_deref(),
        Some("alias")
    );
    assert_eq!(map.resolve("/tmp/folder", None, None), None);
    assert_eq!(
        map.resolve("/home/u/.codex/worktrees/x/repo", None, None)
            .as_deref(),
        Some("alias")
    );
    assert_eq!(
        map.resolve("/home/u/x", Some("/home/u/project"), None)
            .as_deref(),
        Some("project")
    );
}
