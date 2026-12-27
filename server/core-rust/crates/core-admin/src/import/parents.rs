//! Parent-aware filtering is opt-in for disposable derived data only. Keep
//! the existence flag in the page so even a rejected row advances its cursor.
use super::*;
use rusqlite::{Connection, functions::FunctionFlags};

/// Column pairs are (child source column, parent source column). The parent
/// must have one unambiguous, non-omitted projection in the same snapshot.
#[derive(Clone, Copy)]
pub struct RequiredParent {
    pub table: &'static str,
    pub columns: &'static [(&'static str, &'static str)],
}

/// A declaration that *all* rows of this projection can be regenerated.
/// Never use for authoritative bodies, messages or tasks. Their missing
/// parents must remain integrity errors in SQLite or the destination.
#[derive(Clone, Copy)]
pub enum Rebuildable {
    Vector(&'static [RequiredParent]),
    Index(&'static [RequiredParent]),
}

pub(super) type Predicates = BTreeMap<(&'static str, &'static str), String>;

pub(super) fn prepare(db: &Connection, tables: &[Mapping]) -> Result<Predicates> {
    let mut compiled = Predicates::new();
    let mut filters = BTreeSet::new();
    for m in tables.iter().filter(|m| m.rebuildable.is_some()) {
        let sql = predicate(m, tables, &mut Vec::new(), &mut filters)?;
        compiled.insert((m.source, m.target), sql);
    }

    // Reuse the exact Rust filter for each matching parent inside EXISTS.
    // The function has no SQL access and cannot be called by snapshot views
    // or triggers. No extra queries, temp tables or unbounded sets of keys.
    for index in filters {
        let parent = tables[index];
        let names = parent.inputs();
        db.create_scalar_function(
            &format!("import_accept_{index}"),
            names.len().try_into().map_err(|_| Error::Mapping)?,
            FunctionFlags::SQLITE_UTF8
                | FunctionFlags::SQLITE_DIRECTONLY
                | FunctionFlags::SQLITE_DETERMINISTIC,
            move |ctx| {
                let accepts = || -> Result<bool> {
                    let values = (0..names.len())
                        .map(|i| source::cell(ctx.get_raw(i)))
                        .collect::<Result<Vec<_>>>()?;
                    (parent.filter)(RowView {
                        names: &names,
                        values: &values,
                    })
                };
                accepts().map_err(|_| {
                    rusqlite::Error::UserFunctionError(
                        std::io::Error::other("invalid parent filter").into(),
                    )
                })
            },
        )?;
    }
    Ok(compiled)
}

/// Explicit fail-closed allowlist of derived vector and search-chunk tables
/// whose rows can be 100% recomputed from authoritative source tables. Every
/// `control.*` target and every unlisted table is rejected by default.
fn is_rebuildable_projection(m: &Mapping) -> bool {
    if m.target.starts_with("control.") {
        return false;
    }
    let allowed = matches!(
        (m.source, m.target),
        ("document_chunks", "app.document_chunks" | "document_chunks")
            | (
                "document_chunk_vectors",
                "app.document_chunk_vectors" | "document_chunk_vectors"
            )
            | ("matter_vectors", "app.matter_vectors" | "matter_vectors")
            | ("memory_vectors", "app.memory_vectors" | "memory_vectors")
    );
    #[cfg(test)]
    let allowed = allowed
        || matches!(
            (m.source, m.target),
            ("document_chunk_vectors", "app.import_vectors")
                | ("vector_models", "app.import_models")
        );
    allowed
}

fn check_rebuildable(m: &Mapping) -> Result<()> {
    if m.omitted()
        || m.disposition == Disposition::Archive
        || m.columns.iter().any(|c| c.kind.encrypted())
        || m.sequence_source().is_some()
        || !is_rebuildable_projection(m)
    {
        return Err(Error::Mapping);
    }
    Ok(())
}

fn predicate(
    m: &Mapping,
    tables: &[Mapping],
    stack: &mut Vec<&'static str>,
    filters: &mut BTreeSet<usize>,
) -> Result<String> {
    let Some(Rebuildable::Vector(rules) | Rebuildable::Index(rules)) = m.rebuildable else {
        return Err(Error::Mapping);
    };
    check_rebuildable(m)?;
    if rules.is_empty() || stack.contains(&m.source) {
        return Err(Error::Mapping);
    }
    let child = format!("src{}", stack.len());
    stack.push(m.source);
    let alias = format!("src{}", stack.len());
    let inputs = m.inputs();
    let mut predicates = Vec::new();
    for rule in rules {
        let mut matches = tables
            .iter()
            .enumerate()
            .filter(|(_, p)| p.source == rule.table);
        let Some((index, parent)) = matches.next() else {
            return Err(Error::Mapping);
        };
        if matches.next().is_some() || parent.omitted() || rule.columns.is_empty() {
            return Err(Error::Mapping);
        }
        let names = parent.inputs();
        let mut terms = Vec::new();
        for &(from, to) in rule.columns {
            // All input names were checked against table_xinfo at open.
            // Never rely on SQLite treating an unknown quoted name as an error.
            if !inputs.contains(&from) || !names.contains(&to) {
                return Err(Error::Mapping);
            }
            terms.push(format!("{alias}.{}={child}.{}", quote(to), quote(from)));
        }
        if parent.custom_filter() {
            let args = names
                .iter()
                .map(|s| format!("{alias}.{}", quote(s)))
                .collect::<Vec<_>>()
                .join(",");
            filters.insert(index);
            terms.push(format!("import_accept_{index}({args})"));
        }
        if parent.rebuildable.is_some() {
            terms.push(predicate(parent, tables, stack, filters)?);
        }
        predicates.push(format!(
            "EXISTS (SELECT 1 FROM {} AS {alias} WHERE {})",
            quote(rule.table),
            terms.join(" AND ")
        ));
    }
    stack.pop();
    Ok(predicates.join(" AND "))
}
