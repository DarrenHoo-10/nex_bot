//! D10 template from todo-schema.ts. Keep the exact JSON text, including
//! whitespace and duplicate keys, while checking that it parses.
use super::*;
pub const TABLES: &[Mapping] = &[Mapping {
    // D10 filters out the nickname prompt owned by D02. Both mappings
    // read the same source and preserve the original JSON text.
    disposition: Disposition::Split,
    validate: |row| match (row.get("key")?, row.get("value_json")?, row.get("version")?) {
        (Value::Text(key), Value::Text(json), Value::Integer(version))
            if !key.is_empty()
                && *version > 0
                && serde_json::from_str::<serde_json::Value>(json).is_ok() =>
        {
            Ok(())
        }
        _ => Err(Error::Invalid),
    },
    ..Mapping::copy(
        "user_preferences",
        "user_preferences",
        &["key"],
        &[
            Column::new("key", Kind::Text),
            Column::new("value_json", Kind::Text),
            Column::new("version", Kind::Integer),
            Column::new("updated_at", Kind::Integer),
        ],
    )
}];
