use super::*;

// The source still contains encrypted fields for domains whose projections
// have not landed yet. An inspection rule never counts as a mapping.
pub(super) fn ciphers(name: &str, maps: &[&Mapping]) -> BTreeMap<&'static str, Column> {
    let mut result: BTreeMap<_, _> = maps
        .iter()
        .flat_map(|m| m.columns)
        .filter(|c| c.kind.encrypted())
        .map(|c| (c.source, *c))
        .collect();
    let (required, optional): (&[&'static str], &[&'static str]) = match name {
        "bot_custom_avatars" | "image_models" => (&["ciphertext"], &[]),
        "cli_agent_conversation" | "cli_agent_items" | "cli_agent_outbox" | "cli_team_mail" => {
            (&["body"], &[])
        }
        "cli_agent_notes" => (&["content"], &[]),
        "cli_agent_pastes" => (&["layout"], &[]),
        "cli_agent_requests" => (&["summary_json"], &["options_json", "decision_json"]),
        "cli_agent_summaries" => (&[], &["summary_json"]),
        "cli_agent_turns" => (&["digest_json"], &[]),
        "cli_agent_workbench" => (&[], &["pending_handoff_json"]),
        "cli_team_tasks" => (&["spec"], &["result"]),
        "cli_team_reviews" => (&[], &["decision_reason"]),
        "cli_team_workers" => (&[], &["progress_note"]),
        "cli_team_dispatches" => (&[], &["followup_spec", "review_result"]),
        "cli_team_runs" => (&[], &["summary"]),
        "matter_lookups" => (&["query"], &[]),
        "personal_connector_monitors" => (&[], &["secret_enc"]),
        "personal_feishu_apps" => (&["app_secret"], &["user_token"]),
        "personal_wecom_apps" => (&["bot_secret"], &["bind_code"]),
        "stock_finance_bindings" => (&["lease"], &["renewal"]),
        "stock_finance_sessions" => (&["lease"], &[]),
        "external_bots" => (&[], &["wake_secret_enc", "pending_secret_enc"]),
        "library_drafts" | "cli_agent_translations" => (&[], &["ciphertext"]),
        "personal_connectors" => (&[], &["credential"]),
        _ => (&[], &[]),
    };
    for k in required.iter().chain(optional) {
        result.entry(*k).or_insert(Column {
            nullable: optional.contains(k),
            ..Column::new(k, Kind::Ciphertext)
        });
    }
    if matches!(name, "chat_attachments" | "cli_agent_images") {
        let chat = name == "chat_attachments";
        result.insert(
            "ciphertext",
            Column {
                envelope_prefix: (!chat).then_some("oss-gcm-v1:"),
                ..Column::new(
                    "ciphertext",
                    Kind::OffloadableCiphertext {
                        object_key: "object_key",
                        ciphertext_hash: "ciphertext_hash",
                        lookup: chat.then_some(ObjectLookup {
                            table: "attachment_objects",
                            local_key: "id",
                            foreign_key: "attachment_id",
                        }),
                    },
                )
            },
        );
    }
    result
}

pub(super) fn verify(
    src: &Source,
    row: &rusqlite::Row<'_>,
    columns: &[String],
    c: &Column,
    keys: Option<&Secrets>,
) -> Result<()> {
    let mut names = vec![c.source];
    if let Kind::OffloadableCiphertext {
        object_key,
        ciphertext_hash,
        lookup,
    } = c.kind
    {
        match lookup {
            Some(link) => names.push(link.local_key),
            None => names.extend([object_key, ciphertext_hash]),
        }
    }
    let values = names
        .iter()
        .map(|name| {
            let i = columns
                .iter()
                .position(|k| k == name)
                .ok_or(Error::Mapping)?;
            match row.get_ref(i)? {
                rusqlite::types::ValueRef::Null => Ok(Value::Null),
                rusqlite::types::ValueRef::Text(t) => Ok(Value::Text(
                    std::str::from_utf8(t)
                        .map_err(|_| Error::Invalid)?
                        .to_owned(),
                )),
                rusqlite::types::ValueRef::Integer(v) if *name != c.source => Ok(Value::Integer(v)),
                _ => Err(Error::Invalid),
            }
        })
        .collect::<Result<Vec<_>>>()?;
    src.check_cipher(
        RowView {
            names: &names,
            values: &values,
        },
        c,
        keys,
    )?;
    Ok(())
}

// Use the owners' own predicates. A future kind must be accepted by at least
// one registered projection. A catch-all copy cannot establish ownership.
pub(super) fn owned(id: Option<&str>) -> bool {
    let Some(id) = id else { return false };
    let values = [Value::Text(id.to_owned())];
    let row = RowView {
        names: &["id"],
        values: &values,
    };
    catalog::DOMAINS
        .iter()
        .flat_map(|(_, tables)| tables.iter())
        .filter(|m| m.source == "secrets" && m.disposition == Disposition::Split)
        .any(|m| (m.filter)(row) == Ok(true))
}
