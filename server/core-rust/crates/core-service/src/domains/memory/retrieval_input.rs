//! The same model-input policy for automatic and tool-driven lookup.
//! Never send a partial query. Keep one slot per candidate so ranking
//! scores still map to the original rows after redaction.
use super::*;
use core_domain::domains::vault::{Masks, VaultKey};

pub(super) async fn snapshot(
    store: &PgStore,
    ctx: &WorkspaceContext,
    vault: Option<&VaultKey>,
) -> Result<Arc<Masks>> {
    match vault {
        Some(key) => Ok(store.read(ctx).await?.vault_mask_snapshot(key).await?.1),
        None => Ok(Arc::default()),
    }
}

pub(crate) fn query_allowed(masks: &Masks, q: &str) -> bool {
    !q.trim().is_empty() && validate_content("", q).is_ok() && !masks.contains(q)
}

pub(crate) fn document(masks: &Masks, row: &Row) -> String {
    let raw = row.text();
    if validate_content(&row.title, &raw).is_err() {
        return String::new();
    }
    let clean = masks.redact(&raw);
    if query_allowed(masks, &clean) {
        limit_tokens(&clean, 512)
    } else {
        String::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn dynamic_values_never_leave_in_the_query_or_document() {
        let mut masks = Masks::default();
        masks.include_injected("fixture-value-218730");
        let raw = "review fixture-value-218730";
        assert!(!query_allowed(&masks, raw));
        let row = Row {
            pool: Pool::Note,
            id: "n".into(),
            title: "title".into(),
            content: raw.into(),
            version: 1,
            updated: 1,
            extra: json!({"tags":["fixture-value-218730"]}),
            vector: None,
            vector_hash: None,
        };
        let text = document(&masks, &row);
        assert!(text.contains("review"));
        assert!(!text.contains("fixture-value-218730"));
    }
}
