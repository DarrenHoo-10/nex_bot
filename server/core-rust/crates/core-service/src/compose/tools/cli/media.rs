//! Prepare an assistant prompt using the D14 attachment and D25 media paths.
use super::{args::*, *};
use core_store::domains::cli_sessions::Image;
use core_store::{Store, domains::teams::BotCallInfo};
use regex::Regex;
use std::{
    collections::{HashMap, HashSet},
    sync::LazyLock,
};

static LINK: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
    r"!?\[([^\]\n]*)\]\(\s*(?:https?://[^\s/()]+)?/api/attachments/([A-Za-z0-9_-]{1,100})(?:\?[^)\s]*)?\s*\)").unwrap()
});
static IMAGE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"!\[[^\]\n]*\]\(/api/cli-agents/images/([0-9a-f]{8}(?:-[0-9a-f]{4}){3}-[0-9a-f]{12})\)",
    )
    .unwrap()
});

fn reference(name: &str, path: &str) -> String {
    let clean = name.replace(['[', ']', '\\', '\r', '\n'], "_");
    format!("![{clean}]({path})")
}

pub(super) fn instructions(workers: &[TeamRole]) -> String {
    let mut intro = String::from("\n\n你负责带队和把关。");
    if workers.is_empty() {
        intro.push_str("请用协作模式（nex）自行安排 Agent 分工实现和审查。\n");
    } else {
        intro.push_str("请用协作模式（nex）派给下列 Agent：\n");
        for w in workers {
            intro.push_str(&format!(
                "- 角色 {}，引擎 {}，模型 {}，强度 {}\n",
                w.role,
                w.engine,
                if w.model.is_empty() {
                    "默认"
                } else {
                    &w.model
                },
                if w.effort.is_empty() {
                    "默认"
                } else {
                    &w.effort
                }
            ));
        }
    }
    let reviewer = workers.iter().find(|w| w.role == "审查").or_else(|| {
        workers.iter().find(|w| {
            ["审查", "评审", "复核", "review"]
                .iter()
                .any(|s| w.role.to_ascii_lowercase().contains(s))
        })
    });
    if !workers.is_empty() && reviewer.is_none() {
        return intro + "完成后自己核对再汇报。";
    }
    let mut flags = format!(
        "--review {}",
        reviewer.map_or("<审查引擎>", |w| w.engine.as_str())
    );
    if let Some(r) = reviewer {
        if !r.model.is_empty() {
            flags.push_str(&format!(" --review-model {}", r.model));
        }
        if !r.effort.is_empty() {
            flags.push_str(&format!(" --review-effort {}", r.effort));
        }
    }
    format!(
        "{intro}每个实现类任务必须用 nex start 并带 {flags}。调度器把问题退回原来的工人改，改完由同一个审查工人复审，无需另派审查者。满轮或审查无法进行时按通知用 nex decide 裁决。全部验收后自己核对再用 nex done 汇报。"
    )
}

pub(super) struct Prompt {
    pub text: String,
    pub ids: Vec<String>,
    pub copies: Vec<(String, Image)>,
    pub existing: HashSet<String>,
    automatic: bool,
}
impl Prompt {
    pub(super) async fn check<M: Send>(
        &self,
        tx: &mut core_store::postgres::PgTx<M>,
        info: &BotCallInfo,
        key: &str,
    ) -> Result<()> {
        for id in &self.existing {
            if !tx
                .bot_cli_image(id, key, &info.bot_id, &info.task_id)
                .await?
            {
                return Err(invalid("会话图片不存在或不可访问"));
            }
        }
        if self.automatic && !self.ids.is_empty() {
            let live = tx.bot_cli_context_ids(&info.task_id, &info.bot_id).await?;
            if self.ids.iter().any(|id| !live.contains(id)) {
                return Err(invalid("附件不存在或不可访问"));
            }
        }
        for id in &self.ids {
            if tx
                .bot_cli_requested_file(id, &info.bot_id, &info.task_id, !self.automatic)
                .await?
                .is_none()
            {
                return Err(invalid("附件不存在或不可访问"));
            }
        }
        Ok(())
    }
}
async fn bridge(
    s: &Services,
    info: &BotCallInfo,
    key: &str,
    id: &str,
    explicit: bool,
    call: &Call,
) -> Result<(String, String, Image)> {
    call.check()?;
    let (row, blob) = {
        let mut tx = s.store.read(&s.job).await?;
        let row = tx
            .bot_cli_requested_file(id, &info.bot_id, &info.task_id, explicit)
            .await?
            .ok_or_else(|| invalid("附件不存在或不可访问"))?;
        if row.file.size > 25 * 1024 * 1024 {
            return Err(CoreError::TooLarge);
        }
        (row, tx.attachment_blob(id).await?)
    };
    let bytes = s.files.bytes(blob, &row).await?;
    // Download can outlive a withdrawal. Do not even stage the D25
    // image after the D14 binding or its source disappeared.
    let current = s
        .store
        .read(&s.job)
        .await?
        .bot_cli_requested_file(id, &info.bot_id, &info.task_id, explicit)
        .await?
        .ok_or_else(|| invalid("附件不存在或不可访问"))?;
    if current.file != row.file || current.message != row.message || current.session != row.session
    {
        return Err(invalid("附件不存在或不可访问"));
    }
    call.check()?;
    let image=s.hub.encode_image(key,&bytes).await.map_err(|e|match e{
        CoreError::Invalid=>invalid("附件不是 NexAgent 支持的图片或视频格式（仅支持 PNG、JPEG、WebP 图片或 MP4、WebM、MOV 视频）"),
        _=>e
    })?;
    Ok((
        row.file.name,
        format!("/api/cli-agents/images/{}", image.id),
        image,
    ))
}

pub(super) async fn prepare(
    s: &Services,
    info: &BotCallInfo,
    args: &Value,
    call: &Call,
) -> Result<Prompt> {
    let key = args["key"].as_str().ok_or(CoreError::Invalid)?;
    let text = args["text"].as_str().ok_or(CoreError::Invalid)?;
    let ids = args
        .get("attachmentIds")
        .map(normalize_cli_attachment_ids)
        .transpose()?;
    if text.matches("/api/cli-agents/images/").count() != IMAGE.find_iter(text).count() {
        return Err(invalid("请提供可访问的会话图片或原始附件"));
    }
    let existing = IMAGE
        .captures_iter(text)
        .map(|m| m[1].to_owned())
        .collect::<HashSet<_>>();
    if info.group_id.is_some() {
        if text.contains("/api/cli-agents/images/")
            || text.contains("/api/attachments/")
            || ids.as_ref().is_some_and(|v| !v.is_empty())
        {
            return Err(invalid("群派活不能引用私聊或待办附件"));
        }
        return Ok(Prompt {
            text: text.into(),
            ids: vec![],
            copies: vec![],
            existing,
            automatic: false,
        });
    }
    let mut files = HashMap::new();
    let mut pending = Vec::new();
    let mut seen = HashSet::new();
    for m in LINK.captures_iter(text) {
        if seen.insert(m[2].to_owned()) {
            pending.push(m[2].to_owned());
        }
    }
    for id in ids.iter().flatten() {
        if seen.insert(id.clone()) {
            pending.push(id.clone());
        }
    }
    for id in pending {
        let strict = ids.as_ref().is_some_and(|v| v.contains(&id));
        if existing.len() + files.len() >= MAX_CLI_ATTACHMENTS {
            if strict {
                return Err(invalid("最多向 NexAgent 传递 5 个图片或视频"));
            }
            continue;
        }
        match bridge(s, info, key, &id, true, call).await {
            Ok(file) => {
                files.insert(id, file);
            }
            Err(e) if strict => return Err(e),
            Err(
                CoreError::Cli {
                    code: core_wire::public::CliErrorCode::Invalid,
                    ..
                }
                | CoreError::TooLarge
                | CoreError::NotFound,
            ) => {}
            Err(e) => return Err(e),
        }
    }
    let mut replaced = HashSet::new();
    let mut body = LINK
        .replace_all(text, |m: &regex::Captures<'_>| {
            let Some((name, path, _)) = files.get(&m[2]) else {
                return m[0].to_owned();
            };
            replaced.insert(m[2].to_owned());
            reference(
                if m[1].trim().is_empty() {
                    name
                } else {
                    m[1].trim()
                },
                path,
            )
        })
        .into_owned();
    let mut append = vec![];
    let mut automatic = false;
    if let Some(ids) = ids {
        for id in ids {
            if !replaced.contains(&id) {
                let (name, path, _) = files.get(&id).ok_or(CoreError::Invalid)?;
                append.push(reference(name, path));
            }
        }
    } else if args["title"].as_str().is_some_and(|v| !v.trim().is_empty()) && files.is_empty() {
        automatic = true;
        let context = s
            .store
            .read(&s.job)
            .await?
            .bot_cli_context_ids(&info.task_id, &info.bot_id)
            .await?;
        for id in context {
            if existing.len() + files.len() >= MAX_CLI_ATTACHMENTS {
                break;
            }
            if !seen.insert(id.clone()) {
                continue;
            }
            match bridge(s, info, key, &id, false, call).await {
                Ok(file) => {
                    append.push(reference(&file.0, &file.1));
                    files.insert(id, file);
                }
                Err(
                    CoreError::Invalid
                    | CoreError::TooLarge
                    | CoreError::NotFound
                    | CoreError::Cli {
                        code: core_wire::public::CliErrorCode::Invalid,
                        ..
                    },
                ) => {}
                Err(e) => return Err(e),
            }
        }
    }
    if !append.is_empty() {
        body = format!("{}\n\n{}", body.trim_end(), append.join("\n"));
    }
    Ok(Prompt {
        text: body,
        ids: files.keys().cloned().collect(),
        copies: files
            .into_iter()
            .map(|(id, (_, _, image))| (id, image))
            .collect(),
        existing,
        automatic,
    })
}
