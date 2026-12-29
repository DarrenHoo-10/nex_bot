use core_domain::session::v1::{Event, SessionError, SessionEvent, VERSION};
use serde_json::json;

#[test]
fn checks_version_sequence_and_summary_coverage() -> serde_json::Result<()> {
    let mut event = SessionEvent {
        conversation_id: "c".into(),
        seq: 3,
        event_id: "e".into(),
        parent_id: Some("p".into()),
        schema_version: VERSION,
        source_ref: None,
        created_ms: 12,
        event: Event::Summary {
            history_through: 2,
            from: 1,
            through: 2,
            content: vec![],
        },
    };
    let value = serde_json::to_value(&event)?;
    assert_eq!(value["kind"], json!("summary"));
    assert_eq!(value["payload"]["through"], json!(2));
    assert_eq!(
        serde_json::from_value::<SessionEvent>(value)?.check(3),
        Ok(())
    );
    assert_eq!(event.check(4), Err(SessionError::SequenceGap));
    event.seq = 2;
    assert_eq!(event.check(2), Err(SessionError::InvalidCoverage));
    event.schema_version += 1;
    assert_eq!(event.check(2), Err(SessionError::UnsupportedVersion));
    Ok(())
}
