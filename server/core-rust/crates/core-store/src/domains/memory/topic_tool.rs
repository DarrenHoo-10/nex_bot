//! D27 topic commands. Build the candidate set with the same live source,
//! evidence and audience checks as opening an automatic memory.
use super::*;

fn resolve<'a>(topics: &'a [Value], name: &str) -> Result<&'a Value> {
    let id = name.strip_prefix("memory:").unwrap_or(name);
    if let Some(v) = topics.iter().find(|t| t["id"] == id) {
        return Ok(v);
    }
    let term = normalize_topic(id);
    let mut found = topics.iter().filter(|t| {
        term.chars().count() >= 2
            && [string(t, "title"), string(t, "anchor")]
                .into_iter()
                .chain(
                    t["aliases"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .filter_map(Value::as_str),
                )
                .any(|s| normalize_topic(s) == term)
    });
    let v = found.next().ok_or_else(|| error("主题不存在或不可见"))?;
    if found.next().is_some() {
        return Err(error("对应不止一个用户主题，请用 id 指明"));
    }
    Ok(v)
}
fn own<'a>(topics: &'a [Value], bot: &str, key: &str, role: &str) -> Result<&'a Value> {
    let v = resolve(topics, key)?;
    if v["bot"] != bot || v["role"] != role || !v["special"].is_null() {
        return Err(error("该主题不能在这里调整"));
    }
    Ok(v)
}
fn metadata(args: &Value, old: &Value, topics: &[Value]) -> Result<(String, String, Value)> {
    let field = |k: &str, prev: &str, len| {
        clip(
            if args.get(k).is_none() {
                string(old, prev)
            } else {
                string(args, k)
            },
            len,
        )
    };
    let name = field("name", "title", 30);
    let anchor = field("anchor", "anchor", 60);
    if name.is_empty() || normalize_topic(&anchor).chars().count() < 2 {
        return Err(error("容器须有名称和具体的锚点"));
    }
    let aliases: Vec<_> = args
        .get("aliases")
        .unwrap_or(&old["aliases"])
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .take(10)
        .map(|s| clip(s, 60))
        .collect();
    validate_content(&name, &format!("{anchor} {}", aliases.join(" ")))?;
    for v in [&name, &anchor].into_iter().chain(&aliases) {
        if topics.iter().any(|t| {
            t["role"] == "container"
                && t["id"] != old["id"]
                && [string(t, "title"), string(t, "anchor")]
                    .into_iter()
                    .chain(
                        t["aliases"]
                            .as_array()
                            .into_iter()
                            .flatten()
                            .filter_map(Value::as_str),
                    )
                    .any(|s| normalize_topic(s) == normalize_topic(v))
        }) {
            return Err(error("已有容器使用了相同的名称、锚点或别名"));
        }
    }
    Ok((name, anchor, json!(aliases)))
}
fn tree(topics: &[Value], moves: Vec<Value>) -> Value {
    let mut containers = Vec::new();
    let mut leaves = Vec::new();
    for t in topics {
        let mut out = json!({"id":t["id"]});
        if t["owner"] == "user" {
            out["owner"] = json!("user")
        }
        if t["role"] == "container" {
            for (k, val) in [
                ("name", "title"),
                ("anchor", "anchor"),
                ("aliases", "aliases"),
                ("by", "placedBy"),
            ] {
                out[k] = t[val].clone()
            }
            out["children"] = json!(
                topics
                    .iter()
                    .filter(|v| v["parent"] == t["id"])
                    .map(|v| json!({"id":v["id"],"title":v["title"]}))
                    .collect::<Vec<_>>()
            );
            containers.push(out);
        } else if t["parent"].is_null() {
            out["title"] = t["title"].clone();
            leaves.push(out)
        }
    }
    json!({"containers":containers,"topics":leaves,"moves":moves})
}

impl PgWrite {
    async fn topic_change(
        &mut self,
        bot: &str,
        key: &str,
        action: &str,
        before: Value,
        after: Value,
    ) -> Result<String> {
        let change = id();
        exec!(self,"INSERT INTO app.assistant_topic_moves(wid,id,bot_id,topic_id,action,before_json,after_json,actor,created_at)
            VALUES(app.current_wid(),$1,$2,$3,$4,$5,$6,'model',$7)",&change,bot,key,action,before.to_string(),after.to_string(),now());
        exec!(
            self,
            "DELETE FROM app.user_topic_indexed WHERE topic_id=$1",
            key
        );
        self.notify_on_commit("memory.due");
        Ok(change)
    }
    async fn topic_catalog(&mut self, r: &Reader<'_>) -> Result<Vec<Value>> {
        let sql=format!("WITH live AS ({}) SELECT jsonb_build_object('id',m.id,'bot',t.bot_id,'title',m.title,'summary',t.summary,
           'owner',t.owner,'role',t.role,'parent',t.parent_id,'special',t.special,'anchor',t.anchor,'aliases',t.aliases_json::jsonb,
           'refs',m.extra->'refs',
           'placedBy',t.placed_by,'resident',t.resident=1,'sensitivity',t.sensitivity,
           'rights',coalesce((SELECT jsonb_object_agg(principal,role) FROM app.user_topic_access WHERE topic_id=t.topic_id),'{{}}'::jsonb))
           FROM live m JOIN app.assistant_topics t ON t.topic_id=m.id WHERE (t.bot_id=$3 OR t.owner='user') ORDER BY t.legacy_seq",
           read::permitted_memories_for(
               "SELECT t.wid,t.topic_id AS id
                FROM app.assistant_topics t
                JOIN app.assistant_memories m ON m.wid=t.wid AND m.id=t.topic_id
                WHERE t.wid=app.current_wid() AND m.status='active' AND (t.bot_id=$3 OR t.owner='user')"
           ));
        Ok(vals!(self, &sql, r.owner, false, r.bot))
    }

    // Rebuild from the current authorized children; never copy an old
    // overview back out of the movement log after a withdrawal.
    async fn refresh_parent(&mut self, id: &str) -> Result<()> {
        if id.is_empty() {
            return Ok(());
        }
        let body:String=val!(self,"SELECT coalesce(string_agg('- '||m.title||'：'||t.summary,E'\n' ORDER BY t.legacy_seq),'')
            FROM app.assistant_topics t JOIN app.assistant_memories m ON t.topic_id=m.id
            WHERE t.parent_id=$1 AND m.status='active'",id);
        self.version_memory(id).await?;
        exec!(
            self,
            "UPDATE app.assistant_memories SET content=$2,version=version+1,updated_at=$3 WHERE id=$1 AND status='active'",
            id,
            limit_tokens(&body, 400),
            now()
        );
        exec!(
            self,
            "UPDATE app.assistant_topics SET overview_stale=0,overview_at=$2 WHERE topic_id=$1",
            id,
            now()
        );
        exec!(
            self,
            "DELETE FROM app.memory_vectors WHERE ref_id=$1 AND kind='memory'",
            id
        );
        Ok(())
    }
    pub async fn memory_topic_tool(
        &mut self,
        r: &Reader<'_>,
        task: &str,
        args: &Value,
    ) -> Result<Value> {
        self.check_manager(r.owner)?;
        if r.public {
            return Err(error("群聊中不能查看或调整记忆主题"));
        }
        let bot = r.bot;
        self.memory_bot(r.owner, bot).await?;
        let topics = self.topic_catalog(r).await?;
        let op = string(args, "op");
        if op == "tree" {
            let refs = topics
                .iter()
                .flat_map(|t| t["refs"].as_array().into_iter().flatten())
                .filter_map(|v| v["id"].as_str().map(str::to_owned))
                .collect::<Vec<_>>();
            self.memory_tool_evidence(task, &refs).await?;
            let moves:Vec<Value>=vals!(self,"SELECT jsonb_build_object('id',id,'topic',topic_id,'action',action,'actor',actor,'reverted',reverted_by IS NOT NULL,'at',created_at)
               FROM app.assistant_topic_moves WHERE bot_id=$1 AND topic_id=ANY($2)
                 ORDER BY created_at DESC,legacy_seq DESC LIMIT 20",bot,topics.iter().map(|t|string(t,"id")).collect::<Vec<_>>());
            return Ok(tree(&topics, moves));
        }
        if op == "revert" {
            return self.revert_topic(r, task, args, &topics).await;
        }
        if op == "group" {
            let mut keys = Vec::new();
            let mut children = Vec::new();
            let mut first: Option<&Value> = None;
            for id in args["topics"]
                .as_array()
                .ok_or_else(|| error("topics 须为主题 id 列表"))?
            {
                let leaf = own(&topics, bot, id.as_str().unwrap_or_default(), "leaf")?;
                if !leaf["parent"].is_null() {
                    return Err(error("主题已在容器中，请先用 move 取出"));
                }
                if let Some(t) = first
                    && (t["owner"] != leaf["owner"]
                        || t["rights"] != leaf["rights"]
                        || t["sensitivity"] != leaf["sensitivity"])
                {
                    return Err(error("访问范围不同的主题不能放进同一个容器"));
                }
                first = Some(leaf);
                let key = string(leaf, "id");
                if !keys.contains(&key) {
                    keys.push(key);
                    children.push(json!({"id":key,"placedBy":leaf["placedBy"]}))
                }
            }
            if !(3..=40).contains(&keys.len()) {
                return Err(error("一个容器至少 3 个、至多 40 个子主题"));
            }
            if topics
                .iter()
                .filter(|t| t["role"] == "container" && t["bot"] == bot)
                .count()
                >= 10
            {
                return Err(error("容器已达 10 个上限，只能合并"));
            }
            let (name, anchor, aliases) = metadata(args, &Value::Null, &topics)?;
            let first = first.ok_or(CoreError::Invalid)?;
            let key = id();
            let summary = if string(args, "summary").is_empty() {
                name.clone()
            } else {
                clip(string(args, "summary"), 60)
            };
            validate_content("", &summary)?;
            exec!(self,"INSERT INTO app.assistant_memories(wid,id,bot_id,kind,title,content,refs_json,created_at,updated_at,sensitivity)
                VALUES(app.current_wid(),$1,$2,'topic',$3,$4,'[]',$5,$5,$6)",&key,bot,name,&summary,now(),string(first,"sensitivity"));
            exec!(self,"INSERT INTO app.assistant_topics(wid,topic_id,bot_id,summary,owner,role,anchor,aliases_json,placed_by,sensitivity)
                VALUES(app.current_wid(),$1,$2,$3,$4,'container',$5,$6,'owner',$7)",&key,bot,summary,string(first,"owner"),anchor,aliases.to_string(),string(first,"sensitivity"));
            exec!(
                self,
                "INSERT INTO app.user_topic_access SELECT wid,$1,principal,role,'system','','',$3 FROM app.user_topic_access WHERE topic_id=$2",
                &key,
                keys[0],
                now()
            );
            exec!(
                self,
                "UPDATE app.assistant_topics SET parent_id=$1,placed_by='owner' WHERE topic_id=ANY($2)",
                &key,
                &keys
            );
            self.refresh_parent(&key).await?;
            self.topic_change(bot, &key, "create", json!({"children":children}), json!({}))
                .await?;
            return Ok(json!({"created":key,"children":keys}));
        }
        let topic = string(args, "topic");
        if matches!(op, "access" | "grant" | "revoke" | "resident") {
            let row = resolve(&topics, topic)?;
            if row["owner"] != "user" {
                return Err(error("仅可调整用户主题"));
            }
            return self.topic_access(r, task, args, row).await;
        }
        let row = own(
            &topics,
            bot,
            topic,
            if op == "move" { "leaf" } else { "container" },
        )?;
        let key = string(row, "id");
        match op {
            "rename" => {
                let (name, anchor, aliases) = metadata(args, row, &topics)?;
                self.version_memory(key).await?;
                exec!(
                    self,
                    "UPDATE app.assistant_memories SET title=$2,version=version+1,updated_at=$3 WHERE id=$1",
                    key,
                    &name,
                    now()
                );
                exec!(
                    self,
                    "UPDATE app.assistant_topics SET anchor=$2,aliases_json=$3,placed_by='owner' WHERE topic_id=$1",
                    key,
                    anchor,
                    aliases.to_string()
                );
                self.topic_change(bot,key,"rename",json!({"title":row["title"],"anchor":row["anchor"],"aliases":row["aliases"],"placedBy":row["placedBy"]}),json!({"title":name})).await?;
                Ok(json!({"renamed":key,"name":name}))
            }
            "move" => {
                let old = string(row, "parent");
                let to = string(args, "to");
                let dest = if to.is_empty() {
                    None
                } else {
                    let target = own(&topics, bot, to, "container")?;
                    same_rights(row, target)?;
                    Some(string(target, "id"))
                };
                if old == dest.unwrap_or_default() {
                    return Err(error("主题已在目标位置"));
                }
                if !old.is_empty() {
                    same_rights(row, own(&topics, bot, old, "container")?)?
                }
                exec!(
                    self,
                    "UPDATE app.assistant_topics SET parent_id=$2,placed_by='owner' WHERE topic_id=$1",
                    key,
                    dest
                );
                self.refresh_parent(old).await?;
                self.refresh_parent(dest.unwrap_or_default()).await?;
                self.topic_change(
                    bot,
                    key,
                    if dest.is_some() { "contain" } else { "release" },
                    json!({"parent":row["parent"],"placedBy":row["placedBy"]}),
                    json!({"parent":dest}),
                )
                .await?;
                Ok(json!({"moved":key,"to":dest}))
            }
            "merge" => {
                let keep = own(&topics, bot, string(args, "into"), "container")?;
                same_rights(row, keep)?;
                let into = string(keep, "id");
                if key == into {
                    return Err(error("不能把容器并入自己"));
                }
                let children: Vec<String> = vals!(
                    self,
                    "UPDATE app.assistant_topics SET parent_id=$2 WHERE parent_id=$1 RETURNING topic_id",
                    key,
                    into
                );
                exec!(
                    self,
                    "UPDATE app.assistant_memories SET status='retired',updated_at=$2 WHERE id=$1",
                    key,
                    now()
                );
                self.refresh_parent(into).await?;
                self.topic_change(
                    bot,
                    into,
                    "merge",
                    json!({"dropId":key,"drop":{"children":children}}),
                    json!({}),
                )
                .await?;
                Ok(json!({"merged":key,"into":into}))
            }
            _ => Err(CoreError::Invalid),
        }
    }

    async fn topic_access(
        &mut self,
        r: &Reader<'_>,
        task: &str,
        args: &Value,
        row: &Value,
    ) -> Result<Value> {
        let key = string(row, "id");
        let op = string(args, "op");
        let bots:Vec<(String,String,String)>=sqlx::query_as("SELECT b.id,b.name,coalesce((SELECT role FROM app.user_topic_access u
             WHERE u.topic_id IN ($1,$2) AND u.principal IN ('*',b.id)
             ORDER BY (u.topic_id=$1) DESC,(u.principal=b.id) DESC LIMIT 1),'reader')
             FROM app.bots b WHERE b.status='active' AND b.owner_user_id=$3 AND b.workspace_id='personal' ORDER BY b.id")
             .bind(key).bind(string(row,"parent")).bind(r.owner).fetch_all(self.connection()).await.map_err(db_error)?;
        if op == "access" {
            let names = |role: &str| {
                bots.iter()
                    .filter(|(_, _, k)| k == role)
                    .map(|(_, n, _)| n)
                    .collect::<Vec<_>>()
            };
            let grants: Vec<_> = row["rights"]
                .as_object()
                .into_iter()
                .flatten()
                .map(|(id, k)| {
                    let who = bots
                        .iter()
                        .find(|(s, _, _)| s == id)
                        .map_or(id, |(_, name, _)| name);
                    json!({"principal":who,"role":k})
                })
                .collect();
            return Ok(
                json!({"topic":{"id":key,"name":row["title"]},"you":bots.iter().find(|(id,_,_)|id==r.bot).map(|x|&x.2),
                "resident":row["resident"]==true||row["special"]=="about_me","stewards":names("steward"),"readers":names("reader"),"grants":grants}),
            );
        }
        let quote = string(args, "quote");
        self.memory_user_quote(r.bot, task, quote).await?;
        if op == "resident" {
            let on = args["on"]
                .as_bool()
                .ok_or_else(|| error("on 须为 true 或 false"))?;
            if !row["special"].is_null() {
                return Err(error("「关于我」始终常驻"));
            }
            self.set_resident(key, on).await?;
            if on {
                for (bot, _, role) in bots {
                    if role != "none"
                        && self.memory_core(r.owner, &bot).await?["tokens"]
                            .as_i64()
                            .unwrap_or(i64::MAX)
                            > 1500
                    {
                        return Err(error("设为常驻会让核心记忆超过 1500 Token，请先精简"));
                    }
                }
            }
            let mv = self
                .topic_change(
                    r.bot,
                    key,
                    op,
                    json!({"on":row["resident"]}),
                    json!({"on":on,"quote":quote}),
                )
                .await?;
            return Ok(json!({"resident":key,"on":on,"move":mv}));
        }
        let requested = string(args, "bot");
        let principal = if requested == "*" || bots.iter().any(|(id, _, _)| id == requested) {
            requested
        } else {
            let mut names = bots
                .iter()
                .filter(|(_, name, _)| name == requested && !name.is_empty());
            let id = names.next().ok_or_else(|| error("助手不存在"))?;
            if names.next().is_some() {
                return Err(error("有多个同名助手，请用 id 指明"));
            }
            &id.0
        };
        let role = if op == "revoke" {
            "none"
        } else {
            string(args, "role")
        };
        if op == "grant" && !matches!(role, "reader" | "steward") {
            return Err(error("role 须为 steward（负责）或 reader（可读）"));
        }
        let children:Value=val!(self,"SELECT coalesce(jsonb_object_agg(u.topic_id,u.role),'{}'::jsonb) FROM app.user_topic_access u
            JOIN app.assistant_topics t ON t.topic_id=u.topic_id WHERE parent_id=$1 AND principal=$2",key,principal);
        let before =
            json!({"principal":principal,"role":row["rights"][principal],"children":children});
        exec!(self,"INSERT INTO app.user_topic_access VALUES(app.current_wid(),$1,$2,$3,$4,$5,$6,$7)
            ON CONFLICT(wid,topic_id,principal) DO UPDATE SET role=$3,granted_by_bot=$4,task_id=$5,quote=$6,updated_at=$7",key,principal,role,r.bot,task,quote,now());
        exec!(self,"UPDATE app.user_topic_access SET role=$3,updated_at=$4,granted_by_bot='system',task_id='',quote=''
            WHERE principal=$2 AND topic_id IN (SELECT topic_id FROM app.assistant_topics WHERE parent_id=$1)",key,principal,role,now());
        let mv = self
            .topic_change(
                r.bot,
                key,
                op,
                before,
                json!({"principal":principal,"role":role,"quote":quote}),
            )
            .await?;
        Ok(
            json!({(if op=="grant"{"granted"}else{"revoked"}):key,"principal":principal,"role":role,"move":mv}),
        )
    }
    async fn set_resident(&mut self, key: &str, on: bool) -> Result<()> {
        exec!(
            self,
            "UPDATE app.assistant_topics SET resident=$2,resident_at=$3 WHERE topic_id=$1",
            key,
            i64::from(on),
            on.then(now)
        );
        if !on {
            exec!(
                self,
                "DELETE FROM app.resident_shortened WHERE topic_id=$1",
                key
            );
        }
        Ok(())
    }
    async fn revert_topic(
        &mut self,
        r: &Reader<'_>,
        task: &str,
        args: &Value,
        topics: &[Value],
    ) -> Result<Value> {
        let change = required(args, "moveId", 100)?;
        let (key,op,before,after):(String,String,Value,Value)=sqlx::query_as("SELECT topic_id,action,before_json::jsonb,after_json::jsonb
            FROM app.assistant_topic_moves m WHERE id=$1 AND bot_id=$2 AND reverted_by IS NULL AND action<>'revert'
            AND NOT EXISTS(SELECT FROM app.assistant_topic_moves z WHERE z.topic_id=m.topic_id AND z.legacy_seq>m.legacy_seq
                AND z.action<>'revert' AND z.reverted_by IS NULL) FOR UPDATE").bind(change).bind(r.bot)
            .fetch_optional(self.connection()).await.map_err(db_error)?.ok_or_else(||error("该变动已撤销或不可撤销"))?;
        let row = topics
            .iter()
            .find(|t| t["id"] == key)
            .ok_or_else(|| error("主题不存在或不可见"))?;
        if row["bot"] != r.bot && !matches!(op.as_str(), "grant" | "revoke" | "resident") {
            return Err(CoreError::Forbidden);
        }
        match op.as_str() {
            "contain" | "release" => {
                let parent = string(&before, "parent");
                if !parent.is_empty() {
                    same_rights(row, own(topics, r.bot, parent, "container")?)?
                }
                if !string(row, "parent").is_empty() {
                    same_rights(row, own(topics, r.bot, string(row, "parent"), "container")?)?
                }
                exec!(
                    self,
                    "UPDATE app.assistant_topics SET parent_id=nullif($2,''),placed_by='owner' WHERE topic_id=$1",
                    &key,
                    parent
                );
                self.refresh_parent(string(row, "parent")).await?;
                self.refresh_parent(parent).await?;
            }
            "rename" => {
                let (name, anchor, aliases) = metadata(
                    &json!({"name":before["title"],"anchor":before["anchor"],"aliases":before["aliases"]}),
                    row,
                    topics,
                )?;
                self.version_memory(&key).await?;
                exec!(
                    self,
                    "UPDATE app.assistant_memories SET title=$2,version=version+1,updated_at=$3 WHERE id=$1",
                    &key,
                    name,
                    now()
                );
                exec!(
                    self,
                    "UPDATE app.assistant_topics SET anchor=$2,aliases_json=$3,placed_by=$4 WHERE topic_id=$1",
                    &key,
                    anchor,
                    aliases.to_string(),
                    string(&before, "placedBy")
                );
            }
            "create" => {
                for leaf in topics.iter().filter(|v| v["parent"] == key) {
                    same_rights(leaf, row)?
                }
                exec!(
                    self,
                    "UPDATE app.assistant_topics SET parent_id=NULL WHERE parent_id=$1",
                    &key
                );
                self.retire_memories(std::slice::from_ref(&key)).await?;
            }
            "merge" if before["drop"]["children"].is_array() => {
                let drop = required(&before, "dropId", 100)?;
                let children = before["drop"]["children"]
                    .as_array()
                    .ok_or(CoreError::Invalid)?
                    .iter()
                    .filter_map(Value::as_str)
                    .collect::<Vec<_>>();
                if exec!(self,"UPDATE app.assistant_memories m SET status='active',updated_at=$3 WHERE m.id=$1 AND m.bot_id=$2 AND m.status='retired'
                    AND m.id NOT IN (SELECT id FROM app.memory_blocked WHERE kind='memories')
                    AND EXISTS(SELECT FROM app.assistant_topics t WHERE t.topic_id=m.id AND role='container' AND t.owner='bot')",drop,r.bot,now())!=1{return Err(error("被并入的容器已不存在或访问范围已变化"))}
                exec!(
                    self,
                    "UPDATE app.assistant_topics SET parent_id=$2 WHERE parent_id=$1 AND topic_id=ANY($3)",
                    &key,
                    drop,
                    children
                );
                self.refresh_parent(&key).await?;
                self.refresh_parent(drop).await?;
            }
            "resident" | "grant" | "revoke" => {
                self.memory_user_quote(r.bot, task, string(args, "quote"))
                    .await?;
                if op == "resident" {
                    self.set_resident(&key, before["on"].as_bool().ok_or(CoreError::Invalid)?)
                        .await?;
                } else {
                    let principal = required(&before, "principal", 100)?;
                    if row["rights"][principal] != after["role"] {
                        return Err(CoreError::Conflict);
                    }
                    if before["role"].is_null() {
                        exec!(
                            self,
                            "DELETE FROM app.user_topic_access WHERE topic_id=$1 AND principal=$2",
                            &key,
                            principal
                        );
                    } else {
                        exec!(
                            self,
                            "UPDATE app.user_topic_access SET role=$3,task_id=$4,quote=$5,updated_at=$6 WHERE topic_id=$1 AND principal=$2",
                            &key,
                            principal,
                            string(&before, "role"),
                            task,
                            string(args, "quote"),
                            now()
                        );
                    }
                    if let Some(children) = before["children"].as_object() {
                        for (child, role) in children {
                            exec!(self,"UPDATE app.user_topic_access SET role=$3,updated_at=$4 WHERE topic_id=$1 AND principal=$2
                                AND EXISTS(SELECT FROM app.assistant_topics WHERE topic_id=$1 AND parent_id=$5)",child,principal,role.as_str(),now(),&key);
                        }
                    }
                }
            }
            _ => return Err(error("该变动不可撤销")),
        }
        let mv = self
            .topic_change(r.bot, &key, "revert", json!({"target":change}), json!({}))
            .await?;
        exec!(
            self,
            "UPDATE app.assistant_topic_moves SET reverted_by=$2 WHERE id=$1",
            change,
            mv
        );
        Ok(json!({"reverted":change,"action":op}))
    }
}
fn same_rights(a: &Value, b: &Value) -> Result<()> {
    if a["owner"] != b["owner"]
        || a["rights"] != b["rights"]
        || a["sensitivity"] != b["sensitivity"]
    {
        return Err(error("主题的访问范围不同，请先让用户明确两边的访问"));
    }
    Ok(())
}

impl PgWrite {
    /// Resolve against the recipient's live evidence. Never return the
    /// contents of the blocked topic to the delegating bot.
    pub(in crate::domains) async fn note_topic_delegation(
        &mut self,
        task: &str,
        call: &str,
        target: &str,
        topic: &str,
    ) -> Result<()> {
        self.check_manager("local-owner")?;
        let reader = Reader {
            owner: "local-owner",
            bot: target,
            public: false,
            search_allowed: true,
        };
        let topics = self.topic_catalog(&reader).await?;
        let denied = || error("主题不存在或无法委派给该助手");
        let mut row = resolve(&topics, topic).map_err(|_| denied())?;
        let leaf = string(row, "id");
        let mut seen = std::collections::HashSet::new();
        while let Some(parent) = row["parent"].as_str() {
            if !seen.insert(parent) {
                return Err(denied());
            }
            row = topics
                .iter()
                .find(|r| r["id"] == parent)
                .ok_or_else(denied)?;
        }
        if row["owner"] != "user" {
            return Err(denied());
        }
        let root = string(row, "id");
        let steward:Option<String>=opt!(self,"SELECT b.id FROM app.bots b
          JOIN LATERAL (SELECT u.role,u.updated_at FROM app.user_topic_access u WHERE u.wid=b.wid AND u.topic_id=$1
                AND u.principal IN ('*',b.id) ORDER BY (u.principal=b.id) DESC LIMIT 1) a ON a.role='steward'
          WHERE b.wid=app.current_wid() AND b.owner_user_id='local-owner' AND b.status='active'
            AND NOT EXISTS(SELECT FROM app.external_bots e WHERE (e.wid,e.bot_id)=(b.wid,b.id))
          ORDER BY (b.id=(SELECT maintainer FROM app.assistant_topics WHERE topic_id IN ($1,$2) AND maintainer IS NOT NULL
             ORDER BY (topic_id=$2) DESC LIMIT 1)) DESC NULLS LAST,a.updated_at DESC,b.id LIMIT 1",root,leaf);
        if steward.as_deref() != Some(target) {
            return Err(denied());
        }
        if exec!(self,"INSERT INTO app.topic_delegations(wid,task_id,topic_id,target_bot_id,call_id,created_at)
            VALUES(app.current_wid(),$1,$2,$3,$4,$5) ON CONFLICT DO NOTHING",task,root,target,call,now())!=1{
            return Err(error("本任务已委派过此主题"));
        }
        Ok(())
    }
}
