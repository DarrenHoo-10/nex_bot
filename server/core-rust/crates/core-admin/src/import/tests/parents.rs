use super::*;
use core_store::postgres::fixture::Database;
use source::Source;

const SOURCE: &str = "
    CREATE TABLE document_chunks(document_id TEXT,chunk_index INTEGER,keep INTEGER,
        PRIMARY KEY(document_id,chunk_index));
    CREATE TABLE vector_models(id TEXT PRIMARY KEY);
    CREATE TABLE document_chunk_vectors(document_id TEXT,chunk_index INTEGER,line_index INTEGER,model TEXT,
        PRIMARY KEY(document_id,chunk_index,line_index,model));
    INSERT INTO document_chunks VALUES('a',1,1),('a',2,0),('a',4,1);
    INSERT INTO vector_models VALUES('m');
    INSERT INTO document_chunk_vectors VALUES('a',1,1,'m'),('a',4,1,'m');";
const ORPHANS: &str = "
    INSERT INTO document_chunk_vectors VALUES
        ('a',1,2,'missing'),('a',2,1,'m'),('a',3,1,'m'),('b',1,1,'m'),('a',4,0,'m');";

const CHUNKS: Mapping = Mapping {
    domain: Some("D26"),
    ignored: &["keep"],
    filter: |r| Ok(r.get("keep")? == &Value::Integer(1)),
    filter_reason: Some("disabled"),
    ..Mapping::copy(
        "document_chunks",
        "app.import_chunks",
        &["document_id", "chunk_index"],
        &[
            Column::new("document_id", Kind::Text),
            Column::new("chunk_index", Kind::Integer),
        ],
    )
};
const MODELS: Mapping = Mapping {
    domain: Some("D26"),
    ..Mapping::copy(
        "vector_models",
        "app.import_models",
        &["id"],
        &[Column::new("id", Kind::Text)],
    )
};
const VECTORS: Mapping = Mapping {
    domain: Some("D26"),
    rebuildable: Some(Rebuildable::Vector(&[
        RequiredParent {
            table: "document_chunks",
            columns: &[
                ("document_id", "document_id"),
                ("chunk_index", "chunk_index"),
            ],
        },
        RequiredParent {
            table: "vector_models",
            columns: &[("model", "id")],
        },
    ])),
    filter_reason: Some("excluded_line"),
    filter: |r| Ok(r.get("line_index")? != &Value::Integer(0)),
    ..Mapping::copy(
        "document_chunk_vectors",
        "app.import_vectors",
        &["document_id", "chunk_index", "line_index", "model"],
        &[
            Column::new("document_id", Kind::Text),
            Column::new("chunk_index", Kind::Integer),
            Column::new("line_index", Kind::Integer),
            Column::new("model", Kind::Text),
        ],
    )
};
const MAPS: &[Mapping] = &[VECTORS, CHUNKS, MODELS];

async fn target(db: &Database) {
    db.phase("IMPORTING").await;
    db.admin.execute(format!("
        CREATE TABLE app.import_chunks(wid uuid,document_id text,chunk_index bigint,
            PRIMARY KEY(wid,document_id,chunk_index));
        CREATE TABLE app.import_models(wid uuid,id text,PRIMARY KEY(wid,id));
        CREATE TABLE app.import_vectors(wid uuid,document_id text,chunk_index bigint,line_index bigint,model text,
            PRIMARY KEY(wid,document_id,chunk_index,line_index,model),
            FOREIGN KEY(wid,document_id,chunk_index) REFERENCES app.import_chunks,
            FOREIGN KEY(wid,model) REFERENCES app.import_models);
        SELECT control.protect('app.import_chunks'), control.guard('app.import_chunks');
        SELECT control.protect('app.import_models'), control.guard('app.import_models');
        SELECT control.protect('app.import_vectors'), control.guard('app.import_vectors');
        {PROVISION}").as_str()).await.unwrap();
}

#[tokio::test]
async fn missing_parents_and_filtered_parents_survive_empty_pages_and_resume() {
    async fn scenario(db: Database) {
        target(&db).await;
        let copy = CopyDb::new(&format!("{SOURCE}{ORPHANS}"));
        let before = source::fingerprint(&copy.0).unwrap();
        let mut plan = plan(db.wid);
        plan.chunk_size = 2;
        let snapshot = Snapshot {
            path: &copy.0,
            tables: MAPS,
        };
        // Page 2 contains only the filtered and the missing chunk. Its key
        // must still advance, and the good row in page 1 is already durable.
        assert!(matches!(
            plan.run(&db.import, &[snapshot], |r| r.mappings[0].scanned < 4)
                .await,
            Err(Error::Interrupted)
        ));
        for seal in [false, true] {
            plan.seal = seal;
            let report = run(&db, &copy, MAPS, &plan).await.unwrap();
            assert_eq!(report.inserted, if seal { 0 } else { 1 });
            assert_eq!((report.checked, report.filtered), (5, 6));
            let vectors = &report.mappings[0];
            assert_eq!(
                (vectors.scanned, vectors.filtered, vectors.missing_parent),
                (7, 5, 4)
            );
            let source = report
                .sources
                .iter()
                .find(|s| s.source == VECTORS.source)
                .unwrap();
            assert_eq!(
                (
                    source.matched_unique_rows,
                    source.dropped_rows,
                    source.missing_parent
                ),
                (2, 5, 4)
            );
            let domain = &report.domains["D26"];
            assert_eq!(
                (
                    domain.source_rows,
                    domain.written_rows,
                    domain.filtered_rows
                ),
                (11, 5, 6)
            );
            assert_eq!(
                domain.filter_reasons,
                BTreeMap::from([("missing_parent", 4), ("disabled", 1), ("excluded_line", 1)])
            );
        }
        let kept: Vec<i64> =
            sqlx::query_scalar("SELECT chunk_index FROM app.import_vectors ORDER BY chunk_index")
                .fetch_all(&db.admin)
                .await
                .unwrap();
        assert_eq!(kept, [1, 4]);
        assert_eq!(source::fingerprint(&copy.0).unwrap(), before);
    }
    isolated(scenario).await;
}

#[tokio::test]
async fn complete_parents_do_not_filter_any_vectors() {
    isolated(|db| async move {
        target(&db).await;
        let copy = CopyDb::new(SOURCE);
        let report = run(&db, &copy, MAPS, &plan(db.wid)).await.unwrap();
        assert_eq!(report.mappings[0].filtered, 0);
        assert_eq!(report.mappings[0].missing_parent, 0);
        assert_eq!(
            report.domains["D26"].filter_reasons,
            BTreeMap::from([("disabled", 1)])
        );
        assert_eq!(report.checked, 5);
    })
    .await;
}

#[tokio::test]
async fn missing_parent_without_a_rebuildable_declaration_still_fails() {
    isolated(|db| async move {
        target(&db).await;
        let copy = CopyDb::new(&format!("{SOURCE}{ORPHANS}"));
        let maps = [
            Mapping {
                rebuildable: None,
                ..VECTORS
            },
            CHUNKS,
            MODELS,
        ];
        assert!(matches!(
            run(&db, &copy, &maps, &plan(db.wid)).await,
            Err(Error::Integrity)
        ));
    })
    .await;
}

#[test]
fn parent_rules_are_validated_and_filter_errors_are_not_absence() {
    let copy = CopyDb::new(SOURCE);
    const INVALID: &[&[RequiredParent]] = &[
        &[],
        &[RequiredParent {
            table: "missing",
            columns: &[("model", "id")],
        }],
        &[RequiredParent {
            table: "vector_models",
            columns: &[],
        }],
        &[RequiredParent {
            table: "vector_models",
            columns: &[("typo", "id")],
        }],
        &[RequiredParent {
            table: "vector_models",
            columns: &[("model", "typo")],
        }],
        &[RequiredParent {
            table: "document_chunk_vectors",
            columns: &[("model", "model")],
        }],
    ];
    for &rules in INVALID {
        let invalid = Mapping {
            rebuildable: Some(Rebuildable::Index(rules)),
            ..VECTORS
        };
        assert!(matches!(
            Source::open(&copy.0, &[invalid, CHUNKS, MODELS]),
            Err(Error::Mapping)
        ));
    }
    let broken = Mapping {
        filter: |_| Err(Error::Invalid),
        ..CHUNKS
    };
    let src = Source::open(&copy.0, &[VECTORS, broken, MODELS]).unwrap();
    assert!(src.page(&VECTORS, &[], 10, None).is_err());
}

#[test]
fn ancestor_filter_and_parent_membership_are_bound_to_the_page_hash() {
    let copy = CopyDb::new(SOURCE);
    let src = Source::open(&copy.0, MAPS).unwrap();
    let full = src.page(&VECTORS, &[], 10, None).unwrap();
    let models = Mapping {
        rebuildable: Some(Rebuildable::Index(&[RequiredParent {
            table: "document_chunks",
            columns: &[("id", "document_id")],
        }])),
        ..MODELS
    };
    let changed = Source::open(&copy.0, &[VECTORS, CHUNKS, models]).unwrap();
    let none = changed.page(&VECTORS, &[], 10, None).unwrap();
    assert!(none.rows.is_empty() && none.routes.iter().all(|r| r.missing_parent));
    assert_eq!(full.last, none.last);
    assert_ne!(full.hash, none.hash);
}

#[tokio::test]
async fn a_parent_miss_that_another_projection_accepts_is_only_routed_away() {
    const SECOND: Mapping = Mapping {
        disposition: Disposition::Split,
        target: "app.other_vectors",
        rebuildable: None,
        ..VECTORS
    };
    isolated(|db| async move {
        target(&db).await;
        db.admin.execute(format!("CREATE TABLE app.other_vectors(LIKE app.import_vectors INCLUDING ALL);
            SELECT control.protect('app.other_vectors'),control.guard('app.other_vectors');{PROVISION}").as_str()).await.unwrap();
        let copy = CopyDb::new(&format!("{SOURCE}{ORPHANS}"));
        let maps = [Mapping{disposition:Disposition::Split,..VECTORS},SECOND,CHUNKS,MODELS];
        let report = run(&db,&copy,&maps,&plan(db.wid)).await.unwrap();
        assert_eq!(report.filtered,2); // disabled chunk and excluded line
        let domain = &report.domains["D26"];
        assert_eq!(domain.routing_reasons["missing_parent"],4);
        assert!(!domain.filter_reasons.contains_key("missing_parent"));
        assert_eq!(domain.filter_reasons["no_projection_matched"],1);
    }).await;
}

#[test]
fn large_chunk_lookup_uses_indexed_probes_in_one_read_only_page() {
    let copy = CopyDb::new(&format!("{SOURCE}
        WITH RECURSIVE nums(i) AS (VALUES(1) UNION ALL SELECT i+1 FROM nums WHERE i<10000)
        INSERT INTO document_chunks SELECT 'b',i,1 FROM nums;
        INSERT INTO document_chunk_vectors SELECT 'b',chunk_index,1,'m' FROM document_chunks WHERE document_id='b';"));
    let db = Source::open(&copy.0, MAPS).unwrap();
    let sql =
        &crate::import::parents::prepare(&db.0, MAPS).unwrap()[&(VECTORS.source, VECTORS.target)];
    let details =
        db.0.prepare(&format!(
            "EXPLAIN QUERY PLAN SELECT ({sql}) FROM document_chunk_vectors AS src0"
        ))
        .unwrap()
        .query_map([], |r| r.get::<_, String>(3))
        .unwrap()
        .collect::<rusqlite::Result<Vec<_>>>()
        .unwrap();
    assert_eq!(
        details.iter().filter(|s| s.contains("SEARCH src1")).count(),
        2,
        "{details:?}"
    );
    assert!(db.0.is_readonly(rusqlite::DatabaseName::Main).unwrap());
    let page = db.page(&VECTORS, &[], 10000, None).unwrap();
    assert_eq!(page.rows.len(), 10000);
    assert!(page.routes.iter().all(|r| r.accepted));
}
