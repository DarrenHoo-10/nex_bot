use super::*;
use serde_json::{Value, json};

fn indexed(node: &Value) {
    if matches!(
        node["Relation Name"].as_str(),
        Some("tasks" | "message" | "conversation_inputs")
    ) && node["Actual Loops"].as_f64().unwrap_or(0.) > 0.
    {
        eprintln!(
            "D08 evidence relation={} index={} rows={} filtered={} loops={}",
            node["Relation Name"],
            node["Index Name"],
            node["Actual Rows"],
            node["Rows Removed by Filter"],
            node["Actual Loops"]
        );
        assert_ne!(
            node["Node Type"], "Seq Scan",
            "whole relation scanned: {}",
            node["Relation Name"]
        );
        let visited = (node["Actual Rows"].as_f64().unwrap_or(0.)
            + node["Rows Removed by Filter"].as_f64().unwrap_or(0.)
            + node["Rows Removed by Index Recheck"].as_f64().unwrap_or(0.))
            * node["Actual Loops"].as_f64().unwrap_or(0.);
        assert!(
            visited <= 30.,
            "excessive read {visited} on {}",
            node["Relation Name"]
        );
    }
    if let Some(children) = node["Plans"].as_array() {
        for child in children {
            indexed(child);
        }
    }
}

#[tokio::test]
async fn import_one_thousand_sessions_with_thirty_thousand_tasks() {
    isolated(|db|async move {
        let main=Copy::create(include_str!("../../../../../../fixtures/D07/chat.sql"));
        let runtime=Copy::create("CREATE TABLE projections(id TEXT PRIMARY KEY,entries TEXT);
            CREATE TABLE projection_entries(runtime_id TEXT,seq INTEGER,entry_id TEXT,json TEXT,PRIMARY KEY(runtime_id,seq));");
        {
            let core=Connection::open(&main.0).unwrap();
            core.execute_batch(include_str!("../../../../../../fixtures/D08/legacy.sql")).unwrap();
            core.execute_batch("BEGIN;
                WITH RECURSIVE nums(i) AS (VALUES(1) UNION ALL SELECT i+1 FROM nums WHERE i<999)
                INSERT INTO conversations SELECT 'c'||i,'personal','fixture','b','topic','open',NULL,1,100,1 FROM nums;
                INSERT INTO runtime_sessions SELECT 'r'||id,'personal','fixture',id,'b','r'||id,'1','pi-public-v1','active',100,1
                   FROM conversations WHERE id<>'c';
                INSERT INTO agent_topics(conversation_id,bot_id,audience,source_context,read_seq,created_at)
                   SELECT id,'b','private','{}',0,42 FROM conversations WHERE id<>'c';
                WITH RECURSIVE nums(i) AS (VALUES(1) UNION ALL SELECT i+1 FROM nums WHERE i<29999)
                INSERT INTO tasks SELECT 't'||i,'personal','fixture',CASE WHEN i%1000=0 THEN 'c' ELSE 'c'||(i%1000) END,'b','sess','sess',
                  'inspect','succeeded',3,4,500,300,1,'done',100,200,1 FROM nums;
                INSERT INTO agent_messages(id,bot_id,workspace_id,owner_user_id,seq,task_id,role,kind,content,source_key,created_at)
                 SELECT 'msg'||id,'b','personal','fixture',rowid+5,id,'user','message','notice-'||id,'key:'||id,100 FROM tasks;
                UPDATE agent_inboxes SET next_seq=30010;
                COMMIT;").unwrap();
            let rt=Connection::open(&runtime.0).unwrap();
            let entries=json!([
                {"id":"s","type":"session","timestamp":"2025-01-01T00:00:00Z"},
                {"id":"a","type":"message","timestamp":"2025-01-01T00:00:00Z","message":{"role":"user","content":"notice"}}
            ]).to_string();
            rt.execute("WITH RECURSIVE nums(i) AS (VALUES(1) UNION ALL SELECT i+1 FROM nums WHERE i<999)
              INSERT INTO projections SELECT 'rc'||i,?1 FROM nums UNION ALL SELECT 'r',?1",[entries]).unwrap();
        }
        let tables=[ROOTS,crate::mapping::conversations::TABLES,TABLES].concat();
        let files=[Snapshot{path:&main.0,tables:&tables},Snapshot{path:&runtime.0,tables:PROJECTIONS}];
        db.phase("IMPORTING").await;
        let plan=Plan{wid:db.wid,version:"scale",chunk_size:1000,secrets:None,seal:true};
        let start=std::time::Instant::now();
        let report=plan.run(&db.import,&files,|_|true).await.unwrap();
        eprintln!("D08 1000 sessions 30000 tasks 30003 messages sealed {:?}",start.elapsed());
        assert_eq!(report.sessions.unwrap().events,2000);
        let rows:(i64,i64)=sqlx::query_as("SELECT (SELECT count(*) FROM app.tasks),(SELECT count(*) FROM app.runtime_sessions)")
            .fetch_one(&db.admin).await.unwrap();
        assert_eq!(rows,(30000,1000));
        for name in ["tasks","message","conversations","conversation_inputs"] {
            sqlx::query(&format!("ANALYZE app.{name}")).execute(&db.admin).await.unwrap();
        }
        let mut tx=db.import.begin().await.unwrap();
        sqlx::query("SELECT set_config('app.wid',$1,true)").bind(db.wid.to_string()).execute(&mut *tx).await.unwrap();
        // The 30,000 active sources must not trigger a link join per row.
        let stale:Value=sqlx::query_scalar("EXPLAIN (ANALYZE,BUFFERS,FORMAT JSON) SELECT * FROM app.chat_transcript_stale")
            .fetch_one(&mut *tx).await.unwrap();
        let root=&stale[0]["Plan"];
        let blocks=root["Shared Hit Blocks"].as_u64().unwrap()+root["Shared Read Blocks"].as_u64().unwrap();
        eprintln!("D08 transcript tombstones blocks={blocks} ms={}",stale[0]["Execution Time"]);
        assert!(blocks<30000,"active sources caused {blocks} buffer accesses");
    }).await;
}

#[tokio::test]
async fn skewed_evidence_uses_projection_keys_and_respects_other_inputs() {
    isolated(|db| async move {
        core_store::domains::conversations::fixture::skew(&db).await;
        let mut tx = db.import.begin().await.unwrap();
        sqlx::query("SELECT set_config('app.wid',$1,true)")
            .bind(db.wid.to_string())
            .execute(&mut *tx)
            .await
            .unwrap();
        // m315000 has neither task nor conversation but maps to c_t18 by
        // its input. m314999 is an unassigned main-inbox forward.
        for (conv, expected) in [
            ("c_main", vec!["m1", "m2", "m300001", "m310000", "m314999"]),
            ("c_t18", vec!["m315000", "m319251"]),
        ] {
            let history = vec!["m2", "m310000", "m315000", "m319251"];
            let notices = vec!["notice-314999", "notice-315000"];
            let inputs = vec!["i1", "i121701"];
            let plan: Value = sqlx::query_scalar(concat!(
                "EXPLAIN (ANALYZE,BUFFERS,FORMAT JSON) ",
                include_str!("../../conversations/sessions/evidence.sql")
            ))
            .bind(conv)
            .bind(&history)
            .bind(&notices)
            .bind(&inputs)
            .fetch_one(&mut *tx)
            .await
            .unwrap();
            let ms = plan[0]["Execution Time"].as_f64().unwrap();
            eprintln!(
                "D08 skew 500000 evidence {conv} rows={} ms={ms} temp={}",
                plan[0]["Plan"]["Actual Rows"], plan[0]["Plan"]["Temp Written Blocks"]
            );
            let rows: Vec<(String, Option<String>)> = sqlx::query_as(concat!(
                "SELECT id,input_id FROM (",
                include_str!("../../conversations/sessions/evidence.sql"),
                ") AS facts(id,task,deleted,hidden,input_id,body) ORDER BY id"
            ))
            .bind(conv)
            .bind(history)
            .bind(notices)
            .bind(inputs)
            .fetch_all(&mut *tx)
            .await
            .unwrap();
            assert_eq!(
                rows.iter().map(|r| r.0.as_str()).collect::<Vec<_>>(),
                expected
            );
            assert_eq!(
                rows[0].1.as_deref(),
                Some(if conv == "c_main" { "i1" } else { "i121701" })
            );
            assert_eq!(plan[0]["Plan"]["Temp Written Blocks"], 0);
            indexed(&plan[0]["Plan"]);
            assert!(ms < 1000.);
        }
    })
    .await;
}
