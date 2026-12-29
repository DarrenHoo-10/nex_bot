use super::*;

impl<M: Send> PgTx<M> {
    async fn skill_owner(&mut self, bot: &str) -> Result<()> {
        let active=sqlx::query_scalar::<_,bool>("SELECT EXISTS(SELECT FROM app.bots WHERE wid=app.current_wid() AND id=$1 AND workspace_id='personal' AND owner_user_id='local-owner' AND status='active')")
            .bind(bot).fetch_one(self.connection()).await.map_err(db_error)?;
        if active { Ok(()) } else { Err(missing()) }
    }
    pub async fn bot_skills(&mut self, bot: &str, args: &Value) -> Result<Value> {
        self.skill_owner(bot).await?;
        let (offset, limit) = skills::pagination(args)?;
        let builtins = &skills::CATALOG.skills;
        let mut items = Vec::new();
        for s in builtins.iter().skip(offset as usize).take(limit as usize) {
            let mut item = s.clone();
            item["version"] = json!(1);
            item["builtin"] = json!(true);
            items.push(item);
        }
        let remaining = limit - items.len() as i64;
        let rows=sqlx::query_as::<_,(String,String,i64)>("SELECT id,title,version FROM app.bot_skills WHERE wid=app.current_wid() AND bot_id=$1 ORDER BY id COLLATE \"C\" LIMIT $2 OFFSET $3")
            .bind(bot).bind(remaining+1).bind((offset-builtins.len() as i64).max(0)).fetch_all(self.connection()).await.map_err(db_error)?;
        let next = (offset + limit < builtins.len() as i64 || rows.len() > remaining as usize)
            .then_some(offset + limit);
        for (id, title, version) in rows.into_iter().take(remaining as usize) {
            items.push(
                json!({"id":id,"title":title,"version":version,"actions":[],"builtin":false}),
            );
        }
        Ok(json!({"skills":items,"nextOffset":next}))
    }
    pub async fn bot_skill(&mut self, bot: &str, skill: &str) -> Result<Value> {
        self.skill_owner(bot).await?;
        let row=sqlx::query_as::<_,(String,i64,String)>("SELECT title,version,content FROM app.bot_skills WHERE wid=app.current_wid() AND bot_id=$1 AND id=$2")
            .bind(bot).bind(skill).fetch_optional(self.connection()).await.map_err(db_error)?;
        match row {
            Some((title, version, content)) => Ok(
                json!({"id":skill,"title":title,"version":version,"content":content,"builtin":false,"actions":[]}),
            ),
            None => Ok(json!({"id":skill,"version":1,"content":skills::content(skill)?})),
        }
    }
}
impl PgWrite {
    /// D08 owns the tool-call receipt. Commit this change and that receipt
    /// together. Only a trusted call ID can name a newly installed skill.
    pub async fn change_bot_skill(
        &mut self,
        bot: &str,
        call_id: &str,
        args: &Value,
    ) -> Result<Value> {
        self.lock_workflow().await?;
        let b = self.lock_bot(bot).await?;
        if b.status != "active" {
            return Err(missing());
        }
        let action = &args["action"];
        if action == "skill.create" {
            if args.get("skillId").is_some() {
                return Err(fail("新技能 ID 由系统生成"));
            }
            if call_id.is_empty() || skills::content(call_id).is_ok() {
                return Err(CoreError::Invalid);
            }
            let title = text(&args["title"], 120)?;
            let content = skills::body(&args["content"])?;
            let added=sqlx::query("INSERT INTO app.bot_skills(wid,bot_id,id,title,content) VALUES(app.current_wid(),$1,$2,$3,$4) ON CONFLICT DO NOTHING")
                .bind(bot).bind(call_id).bind(title).bind(content).execute(self.connection()).await.map_err(db_error)?.rows_affected();
            if added == 0 {
                return Err(CoreError::InputMismatch);
            }
            return Ok(json!({"id":call_id,"title":title,"version":1,"builtin":false}));
        }
        let skill = text(&args["skillId"], 80)?;
        if skills::content(skill).is_ok() {
            return Err(fail("内置技能为只读"));
        }
        let ver=sqlx::query_scalar::<_,i64>("SELECT version FROM app.bot_skills WHERE wid=app.current_wid() AND bot_id=$1 AND id=$2 FOR UPDATE")
            .bind(bot).bind(skill).fetch_optional(self.connection()).await.map_err(db_error)?.ok_or_else(||fail("自定义技能不存在"))?;
        if !version(&args["expectedVersion"], ver) {
            return Err(fail("技能版本不匹配，请重新读取后操作"));
        }
        if action == "skill.delete" {
            sqlx::query("DELETE FROM app.bot_skills WHERE wid=app.current_wid() AND bot_id=$1 AND id=$2 AND version=$3")
                .bind(bot).bind(skill).bind(ver).execute(self.connection()).await.map_err(db_error)?;
            return Ok(json!({"id":skill,"deleted":true}));
        }
        if action != "skill.update" {
            return Err(fail("未知技能操作"));
        }
        let title = args.get("title").map(|v| text(v, 120)).transpose()?;
        let content = args.get("content").map(skills::body).transpose()?;
        if title.is_none() && content.is_none() {
            return Err(fail("请提供要修改的标题或正文"));
        }
        sqlx::query("UPDATE app.bot_skills SET title=coalesce($3,title),content=coalesce($4,content),version=version+1 WHERE wid=app.current_wid() AND bot_id=$1 AND id=$2 AND version=$5")
            .bind(bot).bind(skill).bind(title).bind(content).bind(ver).execute(self.connection()).await.map_err(db_error)?;
        Ok(json!({"id":skill,"version":ver+1,"builtin":false}))
    }
}
