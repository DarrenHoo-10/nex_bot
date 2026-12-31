use super::{content::*, edit::*, shelf::Inventory, wiki::*, *};
use crate::legacy_crypto::WorkspaceCipher;
use serde_json::json;
struct Rules;
impl Policy for Rules {
    fn sensitive_words(&self, s: &str) -> Vec<String> {
        if s.contains("隐私") {
            vec!["隐私".into()]
        } else {
            vec![]
        }
    }
    fn looks_secret(&self, s: &str) -> bool {
        s.contains("FAKE_KEY")
    }
    fn permission_memory(&self, s: &str) -> bool {
        s.contains("永久放行")
    }
}
#[test]
fn block_ids_are_legacy_utf16_and_stable() {
    let chapter = anchor(json!(["wiki-page", "书", "doc"]));
    assert_eq!(chapter, "dff5ec2898d5440bf6db91af00445dd7");
    let b = blocks("**你好**。", &[]);
    assert_eq!(
        revision(&chapter, "workspace", &b),
        "392196c1807c5a59173ea3e73900120c"
    );
    assert_eq!(
        identify(&chapter, b)[0]["id"],
        "12e745ce7b13f3bd6a66efce8b91d9df"
    );
    assert_eq!(units("😀汉"), 3);
    assert_eq!(clip("😀汉", 1), "");
    let md = "# 一级\r\n\r\n- [ ] 甲\n- [ ] 乙\n\n> [!NOTE] 示例\n\n| 名 | 值 |\n| --- | --- |\n| A | 3 |\n\n~~~模板\n字\n~~~";
    let b = blocks(md, &["s".into()]);
    assert_eq!(
        b.iter().map(|v| string(&v["kind"])).collect::<Vec<_>>(),
        ["heading", "checklist", "callout", "table", "template"]
    );
    assert_eq!(block_text(&b[3]), "名 值 A 3");
    assert_eq!(b[0]["sourceIds"], json!([]));
    assert_eq!(b[4]["sourceIds"], json!(["s"]));
}
#[test]
fn graph_and_chunk_locations_exclude_code_from_links() {
    let md = "# 首章\n正文\n\n## 细节\n- 甲\n  乙\n- 丙\n\n```\n[[code]]\n```\n[[doc|标签]] [[doc]] `[[inline]]` [[/file]] [[miss]]";
    let blocks = chunks::chunks(md);
    assert_eq!(blocks[1].heading, "首章 > 细节");
    assert_eq!((blocks[1].start, blocks[1].end), (5, 6));
    assert!(
        chunks::chunks(&"😀".repeat(900))
            .iter()
            .all(|c| units(&c.content) <= 800)
    );
    assert_eq!(chunks::embed_lines("> 甲\n甲\n- 乙\n---"), ["甲", "乙"]);
    let mut b = create_book(
        &[],
        &json!({"title":"资料","indexContent":md}),
        "owner",
        1,
        &Rules,
    )
    .unwrap();
    let i = edit_page(
        &mut b,
        &[],
        "create-page",
        &json!({"title":"文档","slug":"doc","content":"[[index]]"}),
        "owner",
        2,
        &Rules,
    )
    .unwrap();
    assert_eq!(
        b.toc()["brokenLinks"],
        json!([{"fromSlug":"index","target":"miss"}])
    );
    assert_eq!(b.detail(i)["backLinks"][0]["linkText"], "标签");
    b.pages.remove(i);
    assert_eq!(b.detail(0)["outLinks"], json!([]));
}
#[test]
fn reviewed_draft_cannot_cite_missing_evidence_or_invent_numbers() {
    let mut inv = Inventory::default();
    let evidence=(1..=2).map(|i|json!({"item":{"id":format!("memory:{i}"),"content":format!("保留 {i} 天"),"origin":"user","scope":"workspace","updatedAt":i},"refs":[{"id":format!("m{i}"),"conversationId":"c"}]})).collect::<Vec<_>>();
    inv.source.materials.push(json!({"item":{"id":"memory:topic","scope":"workspace","kind":"topic","title":"合并","content":"原文","updatedAt":1},"evidence":evidence,"composeBot":"b"}));
    let s = inv.render(&Rules);
    let c = &s.chapters[0];
    let draft =
        |text: &str, refs: &[i64]| json!({"sections":[{"paragraphs":[{"text":text,"refs":refs}]}]});
    assert!(work::eligible(c, &Rules));
    assert!(work::dependencies(c, "b").contains(&"message:m2".into()));
    assert!(work::edition(c, &draft("保留 3 天", &[1, 2]), &Rules).is_none());
    assert!(work::edition(c, &draft("保留 2 天", &[2]), &Rules).is_none());
    assert!(work::edition(c, &draft("保留 2 天", &[1, 2]), &Rules).is_some());
    inv.compose = true;
    inv.drafts.insert(
        c.id.clone(),
        (c.fingerprint.clone(), draft("整理稿", &[1, 2])),
    );
    assert_eq!(
        inv.render(&Rules).views[0]["book"]["chapters"][0]["blocks"][0]["text"],
        "整理稿"
    );
    inv.source.materials.clear();
    let current = inv.render(&Rules);
    assert!(current.search("整理稿", &[]).is_empty());
    assert!(current.views.is_empty());
}
#[test]
fn matter_cursor_and_user_quote_checks() {
    let turn = json!({"turnId":"b","at":10,"ref":"cli:x","speaker":"assistant","prompt":"已确定"});
    let batch = work::Batch {
        project: "p".into(),
        turns: vec![turn],
    };
    let mut cursor = work::Cursor {
        limit: 1,
        covered: (10, "a".into()),
        ..Default::default()
    };
    assert_eq!(batch.end(&cursor).unwrap(), (10, "b".into()));
    cursor.covered.1 = "b".into();
    assert!(batch.end(&cursor).is_err());
    let mut change = json!({"action":"create","slug":"item","title":"来源","conclusion":"已确定","ongoing":false,"open":"","aliases":[],"facts":[{"turns":["T1"],"text":"记录","label":"用户定","quote":"已确定"}]});
    let data = matters::validate(&change, None, &batch.turns, &Rules).unwrap();
    assert!(!string(&data["content"]).contains("用户定"));
    change["facts"][0]["turns"] = json!(["T2"]);
    assert!(matters::validate(&change, None, &batch.turns, &Rules).is_err());
    assert_eq!(
        projects::folder("/home/alice/repo/.claude/worktrees/a"),
        (Some("repo".into()), false)
    );
    assert_eq!(
        projects::folder(r"C:\Users\Owner\.codex\worktrees\4\myrepo")
            .0
            .as_deref(),
        Some("myrepo")
    );
    assert!(projects::folder("/tmp/chat").1);
    assert!(projects::copies("shop", "shop-git"));
    assert!(!projects::copies("shop", "shopping"));
}
#[test]
fn reminder_three_calendar_days_and_encrypted_interests() {
    use reminders::Reminders;
    let cipher = WorkspaceCipher::from_root(&[7; 32], None).unwrap();
    let mut r = Reminders::load(1, json!({}), &cipher).unwrap();
    let at = 1_772_895_600_000; // New York, 2026-03-07 10:00
    let bots = [json!({"id":"b"})];
    r.update(&json!({"enabled":true,"botId":"b","hour":10,"timeZone":"America/New_York","days":7,"version":1,"focus":"读书"}),&r.view(&bots,&[],at).unwrap(),&Rules,at).unwrap();
    let items = [json!({"key":"a","kind":"chapter","title":"读书","high":true,"muted":false})];
    r.update(
        &json!({"key":"a","action":"later","version":1}),
        &r.view(&bots, &items, at).unwrap(),
        &Rules,
        at,
    )
    .unwrap();
    assert_eq!(r.state["marks"]["a"]["later"], "2026-03-10");
    let raw = r.encode(&cipher).unwrap();
    assert!(!raw.contains("读书"));
    let mut r = Reminders::load(2, serde_json::from_str(&raw).unwrap(), &cipher).unwrap();
    assert!(r.digest(&items, false, at).unwrap().is_none());
    let later = at + 71 * 3600000;
    let (source, _) = r.digest(&items, false, later).unwrap().unwrap();
    assert!(r.can_notify("b", &source, &items, later).unwrap());
    assert!(!r.can_notify("b", &source, &[], later).unwrap());
    assert!(!r.can_notify("c", &source, &items, later).unwrap());
    assert!(r.digest(&items, false, later).unwrap().is_none());
}
#[test]
fn review_uses_originals_and_excludes_retracted_fields() {
    let mut b = create_book(&[], &json!({"title":"手册"}), "owner", 1, &Rules).unwrap();
    for (title, content) in [
        ("A", "版本号：v1.0"),
        ("B", "版本号：v2.0"),
        ("C", "```\n版本号：3\n```"),
    ] {
        edit_page(
            &mut b,
            &[],
            "create-page",
            &json!({"title":title,"content":content}),
            "owner",
            2,
            &Rules,
        )
        .unwrap();
    }
    let id = anchor(json!(["wiki-page", b.id, b.pages[1].id]));
    let mut inv = Inventory {
        books: vec![b],
        initialized: true,
        ..Default::default()
    };
    inv.source.enabled = true;
    inv.readings
        .insert(id.clone(), json!({"saved":true,"seen_revision":"old"}));
    let opts = json!({"enabled":true,"audit":true,"discover":true});
    let scan = |inv: &Inventory| {
        let s = inv.render(&Rules);
        let mut inputs = reminders::Inputs {
            can_read: true,
            ..Default::default()
        };
        insights::evaluate(inv, &s, &mut inputs, &opts, &Rules, 100);
        inputs
    };
    let first = scan(&inv);
    assert_eq!(first.findings[0]["insight"]["kind"], "conflict");
    assert!(first.disputed.contains(&id));
    inv.books[0].pages.remove(2);
    assert!(scan(&inv).findings.is_empty());
}

// Generated by running origin/dev a71917ef's matter-builder, matter-regroup,
// matter-projects and wiki-kb against synthetic inputs and an in-memory SQLite.
fn legacy() -> Value {
    serde_json::from_str(include_str!("../../../../../fixtures/D26/legacy.json")).unwrap()
}

#[test]
fn legacy_instructions_input_and_owner_lines() {
    let expected = legacy();
    let actual = [
        prompts::MATTERS.to_string(),
        format!("{}{}", prompts::MATTERS, prompts::PLACE),
        prompts::REGROUP.into(),
        prompts::WRITE.into(),
        prompts::REVIEW.into(),
    ];
    assert_eq!(
        json!(actual.map(|s| crate::legacy_digest::hash(&s))),
        expected["prompts"]
    );
    let mut p = Page {
        slug: "guide".into(),
        version: 4,
        title: "测试".into(),
        summary: "旧".into(),
        content: "## 已定的\n- 用户修改\n- 未改".into(),
        matter: Some(
            json!({"auto_version":2,"aliases":[],"ongoing":false,"open":"","edits":{},"turns":[]}),
        ),
        ..Default::default()
    };
    let turns = [json!({"at":1000,"speaker":"user","ref":"r","prompt":"用户采用","reply":"好"})];
    assert_eq!(
        prompts::model_input(&turns, &[&p], &[&p], &Rules, None, 128000).unwrap(),
        expected["input"]
    );
    assert!(matters::protect(&mut p, None).is_err());
    matters::protect(&mut p, Some("## 已定的\n- 已删除\n- 未改")).unwrap();
    let item = json!({"action":"update","slug":"guide","edits":[{"op":"remove","at":"L2","reason":"移除"},{"op":"replace","at":"L3","reason":"更新","text":"修订","turns":["T1"]},{"op":"add","text":"已删除","turns":["T1"]},{"op":"add","text":"保留","turns":["T1"]}]});
    let checked = matters::validate(&item, Some(&p), &turns, &Rules).unwrap();
    assert_eq!(checked["content"], expected["edited"]);
    assert_eq!(checked["meta"]["edits"], expected["protected"]);
    // Simulate a completed automatic write, then a second organization pass.
    let mut next = p.clone();
    next.content = string(&checked["content"]).into();
    next.version += 1;
    let mut meta = checked["meta"].clone();
    meta["auto_version"] = json!(next.version);
    meta["edits"]["fixedAt"] = json!(1000);
    next.matter = Some(meta);
    matters::protect(&mut next, None).unwrap();
    let second = json!({"action":"update","slug":"guide","title":"过时标题","conclusion":"过时结论",
        "edits":[{"op":"remove","at":"L2","reason":"删除"},{"op":"add","text":"新发现","turns":["T1"]}]});
    let updated = matters::validate(&second, Some(&next), &turns, &Rules).unwrap();
    assert_eq!(updated["title"], p.title);
    assert_eq!(updated["summary"], p.summary);
    assert!(string(&updated["content"]).contains("用户修改"));
    assert!(string(&updated["content"]).contains("新发现"));
    let m = matters::manual("未改\n新内容", Some(&p), true, 2000).unwrap();
    assert!(string(&m["content"]).contains("- 未改\n- 新内容（用户定 01-01）"));
    assert!(!array(&m["meta"]["edits"]["kept"]).contains(&json!(matters::identity("- 未改"))));
    assert!(
        array(&m["meta"]["edits"]["deleted"]).contains(&json!(matters::identity("- 用户修改")))
    );
}

#[test]
fn legacy_copy_guard_and_history_cutoff() {
    let samples = legacy();
    for v in array(&samples["copies"]) {
        assert_eq!(projects::copies(string(&v[0]), string(&v[1])), v[2])
    }
    let mut inv = Inventory::default();
    for key in ["demo", "demo-git", "demo-doc", "demo-old", "demo-copy"] {
        inv.books.push(Book {
            id: key.into(),
            scope: "workspace".into(),
            project_key: Some(key.into()),
            title: format!("事项 · {key}"),
            created_at: if key == "demo-old" { 9 } else { 1 },
            ..Default::default()
        });
    }
    inv.books.last_mut().unwrap().title = "事项 · 自定项目".into();
    let keys = json!([
        "demo-git",
        "demo-doc",
        "demo",
        "demo-old",
        "demo-copy",
        "demo-git"
    ]);
    let group = projects::copies_to_merge(
        &inv,
        array(&keys),
        5,
        &[("demo".to_string(), 3)].into_iter().collect(),
    )
    .unwrap();
    assert_eq!(group, ("demo", vec!["demo-git"]));
    for (i, status, at) in [
        (1, "active", 4),
        (2, "active", 6),
        (3, "deleted", 4),
        (4, "active", 5),
    ] {
        inv.source.notes.push(json!({"id":format!("id{i}"),"status":status,"scope":"project","project_key":"chat","created_at":at}));
    }
    assert_eq!(
        json!(projects::notes(&inv, "chat", Some(5))),
        samples["notes"]
    );
    assert_eq!(projects::notes(&inv, "chat", None), ["id1", "id4", "id2"]);
    assert_eq!(
        projects::repository("worktree", &["repo".into(), "b".into()]),
        Some("repo")
    );
    assert_eq!(
        projects::repository("repo", &["repo".into(), "b".into(), "b".into()]),
        None
    )
}

#[test]
fn privacy_exemption_is_for_one_automatic_update() {
    let mut p = Page {
        version: 2,
        source: json!({"actor":"nexagent-matters"}),
        matter: Some(json!({})),
        ..Default::default()
    };
    let b = Book {
        scope: "workspace".into(),
        ..Default::default()
    };
    let c = Change::Put {
        book: &b,
        page: &p,
        previous: Some(1),
    };
    assert!(c.automatic_matter("nexagent-matters"));
    assert!(!c.automatic_matter("owner"));
    assert!(
        !Change::Delete {
            page: &p,
            source_book: None
        }
        .automatic_matter("nexagent-matters")
    );
    p.matter = None;
    assert!(
        !Change::Put {
            book: &b,
            page: &p,
            previous: Some(1)
        }
        .automatic_matter("nexagent-matters")
    );
}

#[test]
fn legacy_folder_parallelism() {
    let mut s = Snapshot::default();
    let queue = [
        ("z", vec!["main"]),
        ("a", vec!["main"]),
        ("b", vec!["side"]),
        ("c", vec![""]),
        ("d", vec!["other", "side"]),
    ]
    .into_iter()
    .map(|(k, v)| {
        s.folder_targets
            .insert(k.into(), v.into_iter().map(String::from).collect());
        work::Cursor {
            key: k.into(),
            ..Default::default()
        }
    })
    .collect();
    let (lanes, serial) = work::lanes(queue, &s, true);
    let mut events = vec![];
    for round in 0..lanes.iter().map(Vec::len).max().unwrap() {
        for event in ["begin", "end"] {
            for lane in &lanes {
                if let Some(c) = lane.get(round) {
                    events.push(format!("{event}:{}", c.key))
                }
            }
        }
    }
    for c in serial {
        events.push(format!("begin:{}", c.key));
        events.push(format!("end:{}", c.key))
    }
    assert_eq!(json!(events), legacy()["lanes"]);
}

#[test]
fn private_notes_and_completed_reviews_do_not_leak_or_repeat() {
    let mut inv = Inventory::default();
    inv.source.notes = vec![
        json!({"id":"private","scope":"bot","content":"隐藏的笔记"}),
        json!({"id":"shared","scope":"project","content":"合成笔记"}),
    ];
    let shelf = inv.render(&Rules);
    assert_eq!(shelf.entries.len(), 1);
    assert!(shelf.search("隐藏的笔记", &[]).is_empty());
    let cipher = WorkspaceCipher::from_root(&[5; 32], None).unwrap();
    let mut r = reminders::Reminders::load(
        1,
        json!({"encryptedInterests":"","options":{"enabled":true,"audit":true,"hour":10}}),
        &cipher,
    )
    .unwrap();
    let at = 100 * 86400000 + 2 * 3600000;
    let day = r.review_day(at).unwrap().unwrap();
    r.state["reviewedDay"] = json!(day);
    r.state["lastDay"] = json!(day);
    let saved = reminders::Reminders::load(
        2,
        serde_json::from_str(&r.encode(&cipher).unwrap()).unwrap(),
        &cipher,
    )
    .unwrap();
    assert!(saved.review_day(at + 60000).unwrap().is_none());
    assert!(!saved.due(at + 60000).unwrap());
}

#[test]
fn matter_dates_use_historical_shanghai_calendar() {
    assert_eq!(matters::date(646_845_000_000).unwrap(), "07-02");
    assert_eq!(matters::format_date(646_845_000_000), "1990-07-02 00:10");
    assert_eq!(matters::format_date(1_798_732_799_999), "2026-12-31 23:59");
    assert_eq!(matters::format_date(1_798_732_800_000), "2027-01-01 00:00");
    assert!(matters::format_date(0).is_empty());
    assert!(matters::format_date(i64::MAX).is_empty());
}

#[test]
fn reminder_zone_changes_are_atomic_and_snooze_crosses_fall_back() {
    let cipher = WorkspaceCipher::from_root(&[3; 32], None).unwrap();
    let mut r = reminders::Reminders::load(1, json!({}), &cipher).unwrap();
    let bots = [json!({"id":"b"})];
    let items = [json!({"key":"k","kind":"chapter","high":true})];
    let at = 1_793_455_200_000; // New York, 2026-10-31 10:00
    let mut opts = json!({"enabled":true,"botId":"b","hour":10,"timeZone":"America/New_York","days":7,"version":1});
    r.update(&opts, &r.view(&bots, &items, at).unwrap(), &Rules, at)
        .unwrap();
    assert!(r.due(at).unwrap());
    opts["timeZone"] = json!("Invalid/Zone");
    let e = r
        .update(&opts, &r.view(&bots, &items, at).unwrap(), &Rules, at)
        .unwrap_err();
    assert_eq!(e.public().message, "提醒时区无效");
    assert!(r.due(at).unwrap());
    opts["timeZone"] = json!("+05:45");
    opts["focus"] = json!("x");
    assert!(
        r.update(&opts, &r.view(&bots, &items, at).unwrap(), &Rules, at)
            .is_err()
    );
    assert!(r.due(at).unwrap());
    r.update(
        &json!({"version":1,"key":"k","action":"later"}),
        &r.view(&bots, &items, at).unwrap(),
        &Rules,
        at,
    )
    .unwrap();
    assert_eq!(r.state["marks"]["k"]["later"], "2026-11-03");
    assert!(
        r.digest(&items, false, at + 72 * 3_600_000)
            .unwrap()
            .is_none()
    );
    assert_eq!(
        r.digest(&items, false, at + 73 * 3_600_000)
            .unwrap()
            .unwrap()
            .0,
        "knowledge-reminder:2026-11-03"
    );
    opts["focus"] = json!("");
    r.update(&opts, &r.view(&bots, &items, at).unwrap(), &Rules, at)
        .unwrap();
    assert!(!r.due(at + 97 * 3_600_000).unwrap());
    let morning = crate::zone::Zone::parse("+05:45")
        .unwrap()
        .at("2026-11-05".parse().unwrap(), "10:00")
        .unwrap();
    assert!(r.due(morning).unwrap());
}

#[test]
fn reminder_deadline_respects_local_hour_and_mid_hour_cooldown() {
    let cipher = WorkspaceCipher::from_root(&[7; 32], None).unwrap();
    let at = 1_772_895_600_000i64;
    let mut r = reminders::Reminders::load(1, json!({}), &cipher).unwrap();
    assert_eq!(r.next_check_ms(at).unwrap(), 900_000);
    r.update(&json!({"enabled":true,"botId":"b","hour":10,"timeZone":"America/New_York","days":7,"version":1}),
        &r.view(&[json!({"id":"b"})],&[],at).unwrap(),&Rules,at).unwrap();
    assert_eq!(r.next_check_ms(at - 10_000).unwrap(), 10_000);
    r.state["lastAt"] = json!(at - 72_000_000 + 30_000);
    assert!(!r.due(at).unwrap());
    assert_eq!(r.next_check_ms(at).unwrap(), 30_000);
    let after_spring_forward = at + 23 * 3_600_000;
    assert_eq!(
        r.next_check_ms(after_spring_forward - 10_000).unwrap(),
        10_000
    );
}
