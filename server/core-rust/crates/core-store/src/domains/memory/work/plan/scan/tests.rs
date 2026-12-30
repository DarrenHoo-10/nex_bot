use super::*;

fn scan(stage: Selection) -> Scan {
    Scan {
        scope: String::new(),
        stage,
        targets: false,
        after: 0,
        through: i64::MAX,
        picks: vec![],
    }
}

#[test]
fn candidate_page_size_grows_and_caps_cleanly() {
    assert_eq!(next_page_size(0), INITIAL_CANDIDATE_PAGE);
    assert_eq!(next_page_size(64), 128);
    assert_eq!(next_page_size(128), 256);
    assert_eq!(next_page_size(256), 512);
    assert_eq!(next_page_size(512), MAX_CANDIDATE_PAGE);
    assert_eq!(next_page_size(usize::MAX), MAX_CANDIDATE_PAGE);
}

// Model an ordered source using the production lookahead, classification,
// completion and serialization paths. A new round starts with a small page.
fn run_triage(total: i64, orphan: Option<i64>) -> (usize, Scan) {
    let mut scan = scan(Selection::Migrate);
    for round in 1..=4 {
        let mut size = INITIAL_CANDIDATE_PAGE;
        for _ in 0..MAX_SCAN_PAGES {
            let first = scan.after + 1;
            let page = (first..=total)
                .take(size + 1)
                .map(|n| (n.to_string(), n))
                .collect();
            let (ids, more) = scan.page(page, size);
            assert_eq!(ids.first().unwrap(), &first.to_string());
            let classified = ids
                .iter()
                .map(|id| {
                    let seq = id.parse::<i64>().unwrap();
                    (seq, 1, Some(seq) != orphan, false)
                })
                .collect();
            scan.classify(classified);
            if scan.finished(more) {
                return (round, scan);
            }
            size = next_page_size(size);
        }
        assert_eq!(scan.after, round as i64 * 15_296);
        assert_eq!(scan.picks.len(), 40);
        scan = serde_json::from_value(json!(scan)).unwrap();
    }
    panic!("scan did not advance")
}

#[test]
fn exact_page_boundary_needs_no_extra_round_and_does_not_lose_lookahead() {
    for (total, expected) in [(15_295, 1), (15_296, 1), (15_297, 2), (30_593, 3)] {
        let (rounds, batch) = run_triage(total, None);
        assert_eq!(rounds, expected);
        assert_eq!(batch.stage, Selection::Migrate);
        assert_eq!(batch.after, total);
        assert_eq!(
            batch.picks,
            (1..=40).map(|seq| (seq, 1)).collect::<Vec<_>>()
        );
        let (rounds, prioritized) = run_triage(total, Some(total));
        assert_eq!(rounds, expected);
        assert_eq!(prioritized.stage, Selection::Orphans);
        assert_eq!(prioritized.picks, [(total, 1)]);
    }
}

#[test]
fn pending_review_never_displaces_a_valid_candidate() {
    let mut scan = scan(Selection::Migrate);
    scan.classify(vec![(1, 2, true, false), (2, 1, false, true)]);
    assert!(!scan.finished(true));
    assert_eq!(scan.picks, [(1, 2)]);
    scan.classify(vec![
        (3, 1, false, false),
        (4, 1, true, false),
        (5, 8, false, false),
    ]);
    assert!(scan.finished(false));
    assert_eq!(scan.stage, Selection::Orphans);
    assert_eq!(scan.picks, [(3, 1), (5, 8)]);
}
