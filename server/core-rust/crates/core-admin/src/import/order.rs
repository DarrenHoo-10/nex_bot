use super::{Error, Result};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Debug, PartialEq, Eq)]
pub(super) struct Group {
    pub tables: Vec<String>,
    pub cyclic: bool,
}

type Graph = BTreeMap<String, BTreeSet<String>>;

fn visit(node: &str, graph: &Graph, seen: &mut BTreeSet<String>, order: &mut Vec<String>) {
    if !seen.insert(node.to_owned()) {
        return;
    }
    for next in &graph[node] {
        visit(next, graph, seen, order);
    }
    order.push(node.to_owned());
}

/// Kosaraju's two traversals, with parent -> child first so that the
/// second pass emits components in load order, including isolated tables.
pub(super) fn groups(tables: &[String], edges: &[(String, String, bool)]) -> Result<Vec<Group>> {
    let mut children: Graph = tables
        .iter()
        .map(|t| (t.clone(), BTreeSet::new()))
        .collect();
    let mut parents = children.clone();
    let mut immediate = children.clone();
    for (child, parent, deferred) in edges {
        children
            .get_mut(parent)
            .ok_or(Error::Mapping)?
            .insert(child.clone());
        parents
            .get_mut(child)
            .ok_or(Error::Mapping)?
            .insert(parent.clone());
        if !deferred {
            immediate
                .get_mut(child)
                .ok_or(Error::Mapping)?
                .insert(parent.clone());
        }
    }
    let mut seen = BTreeSet::new();
    let mut order = Vec::new();
    for name in tables.iter().rev() {
        visit(name, &children, &mut seen, &mut order);
    }
    seen.clear();
    let mut result = Vec::new();
    for name in order.into_iter().rev() {
        if seen.contains(&name) {
            continue;
        }
        let mut tables = Vec::new();
        visit(&name, &parents, &mut seen, &mut tables);
        let cyclic = tables.len() > 1 || parents[&name].contains(&name);
        if cyclic {
            // A cycle may have only one deferrable edge. Satisfy the rest
            // in parent-first order or reject before writing any rows.
            let mut pending: BTreeSet<_> = tables.drain(..).collect();
            while !pending.is_empty() {
                let next = pending
                    .iter()
                    .find(|t| immediate[*t].is_disjoint(&pending))
                    .ok_or(Error::Mapping)?
                    .clone();
                pending.remove(&next);
                tables.push(next);
            }
        }
        result.push(Group { tables, cyclic });
    }
    Ok(result)
}
