//! D10 template from todo-schema.ts. Keep the exact JSON text, including
//! whitespace and duplicate keys, while checking that it parses.
use super::*;
pub const TABLES: &[Mapping] = &[Mapping {
    source: "user_preferences",
    target: "user_preferences",
    keys: &["key"],
    sequence: None,
    columns: &[
        Column::new("key", Kind::Text),
        Column::new("value_json", Kind::Text),
        Column::new("version", Kind::Integer),
        Column::new("updated_at", Kind::Integer),
    ],
    validate: |values| match values {
        [
            Value::Text(key),
            Value::Text(json),
            Value::Integer(version),
            Value::Integer(_),
        ] if !key.is_empty()
            && *version > 0
            && serde_json::from_str::<serde_json::Value>(json).is_ok() =>
        {
            Ok(())
        }
        _ => Err(Error::Invalid),
    },
}];
