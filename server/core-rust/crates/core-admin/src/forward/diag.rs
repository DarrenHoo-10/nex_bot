//! Leak-free structured diagnostics for forward-shadow synchronization.
//!
//! Emits only closed enums (`Failure`, `AnomalyCode`, `BatchKind`), static stage
//! and operation tags, validated ASCII schema/projection identifiers, and
//! 5-character PostgreSQL SQLSTATE codes. Never logs filesystem paths, SQL text,
//! primary keys, credentials, or user payload data.
use super::{
    progress::{AnomalyCode, BatchKind},
    wire::Failure,
};
use std::fmt::Write as _;

#[derive(Clone, Copy, Debug)]
pub(crate) struct Diagnostic<'a> {
    pub stage: &'static str,
    pub failure: Failure,
    pub anomaly: Option<AnomalyCode>,
    pub kind: Option<BatchKind>,
    pub op: Option<&'static str>,
    pub table: Option<&'a str>,
    pub sqlstate: Option<&'a str>,
    pub detail: Option<&'static str>,
}

pub(crate) fn failure_name(failure: Failure) -> &'static str {
    match failure {
        Failure::Invalid => "invalid",
        Failure::Binding => "binding",
        Failure::Privacy => "privacy",
        Failure::Schema => "schema",
        Failure::Source => "source",
        Failure::Busy => "busy",
        Failure::Storage => "storage",
        Failure::Rebuild => "rebuild",
        Failure::Conflict => "conflict",
        Failure::Capacity => "capacity",
        Failure::Integrity => "integrity",
        Failure::UnknownCommit => "unknown_commit",
        Failure::Permission => "permission",
        Failure::Paused => "paused",
    }
}

fn sanitize_table(raw: &str) -> &str {
    if (1..=128).contains(&raw.len())
        && raw
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'_' | b'.'))
    {
        raw
    } else {
        "_"
    }
}

fn sanitize_sqlstate(raw: &str) -> &str {
    if raw.len() == 5 && raw.bytes().all(|b| b.is_ascii_alphanumeric()) {
        raw
    } else {
        "_"
    }
}

/// Formats one leak-free diagnostic line for stderr logging and unit testing.
pub(crate) fn format_line(diag: Diagnostic<'_>) -> String {
    let mut line = format!(
        "forward_diag stage={} failure={}",
        diag.stage,
        failure_name(diag.failure)
    );
    if let Some(anomaly) = diag.anomaly {
        let _ = write!(line, " anomaly={}", anomaly.as_str());
    }
    if let Some(kind) = diag.kind {
        let _ = write!(line, " kind={}", kind.as_str());
    }
    if let Some(op) = diag.op {
        let _ = write!(line, " op={op}");
    }
    if let Some(table) = diag.table {
        let _ = write!(line, " table={}", sanitize_table(table));
    }
    if let Some(sqlstate) = diag.sqlstate {
        let _ = write!(line, " sqlstate={}", sanitize_sqlstate(sqlstate));
    }
    if let Some(detail) = diag.detail {
        let _ = write!(line, " detail={detail}");
    }
    line
}

pub(crate) fn emit(diag: Diagnostic<'_>) {
    eprintln!("{}", format_line(diag));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_safe_metadata_and_scrubs_unsafe_table_and_sqlstate_values() {
        let line = format_line(Diagnostic {
            stage: "target.apply",
            failure: Failure::Conflict,
            anomaly: Some(AnomalyCode::TargetRejectedBatch),
            kind: Some(BatchKind::Incremental),
            op: Some("DELETE"),
            table: Some("app.sync_event"),
            sqlstate: Some("23505"),
            detail: Some("stream_cas_mismatch"),
        });
        assert_eq!(
            line,
            "forward_diag stage=target.apply failure=conflict anomaly=target_rejected_batch kind=incremental op=DELETE table=app.sync_event sqlstate=23505 detail=stream_cas_mismatch"
        );

        let scrubbed = format_line(Diagnostic {
            stage: "target.apply",
            failure: Failure::Integrity,
            anomaly: None,
            kind: None,
            op: Some("INSERT"),
            table: Some("/Users/secret/core.db; SELECT token"),
            sqlstate: Some("DETAIL: user payload"),
            detail: Some("db_error"),
        });
        assert_eq!(
            scrubbed,
            "forward_diag stage=target.apply failure=integrity op=INSERT table=_ sqlstate=_ detail=db_error"
        );
        assert!(!scrubbed.contains("secret"));
        assert!(!scrubbed.contains("payload"));
    }
}
