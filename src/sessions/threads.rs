// SPDX-License-Identifier: GPL-2.0-or-later

//! Threaded session tree construction and summary sorting helpers.

use super::schema::{SessionSort, SessionSummary, ThreadedSessionRow};
use std::collections::{HashMap, HashSet};

pub(crate) fn build_threaded_rows(
    mut sessions: Vec<SessionSummary>,
    sort: SessionSort,
) -> Vec<ThreadedSessionRow> {
    if sort != SessionSort::Threads {
        sort_summaries(&mut sessions, sort);
        return sessions
            .into_iter()
            .map(|summary| ThreadedSessionRow {
                summary,
                depth: 0,
                tree_prefix: String::new(),
            })
            .collect();
    }

    let id_set: HashSet<String> = sessions.iter().map(|s| s.id.clone()).collect();
    let by_id: HashMap<String, SessionSummary> =
        sessions.into_iter().map(|s| (s.id.clone(), s)).collect();

    let mut children_map: HashMap<String, Vec<String>> = HashMap::new();
    let mut roots: Vec<String> = Vec::new();

    for s in by_id.values() {
        match &s.parent_session_id {
            Some(pid) if pid != &s.id && id_set.contains(pid) => {
                children_map
                    .entry(pid.clone())
                    .or_default()
                    .push(s.id.clone());
            }
            _ => roots.push(s.id.clone()),
        }
    }

    // Break any hypothetical cycles defensively by promoting remaining nodes to roots.
    let mut visited = HashSet::new();
    for root in &roots {
        mark_reachable(root, &children_map, &mut visited);
    }
    if visited.len() < by_id.len() {
        let mut extras: Vec<String> = by_id
            .keys()
            .filter(|id| !visited.contains(*id))
            .cloned()
            .collect();
        extras.sort();
        for id in extras {
            if !visited.contains(&id) {
                roots.push(id.clone());
                mark_reachable(&id, &children_map, &mut visited);
            }
        }
    }

    let mut max_ts_memo: HashMap<String, u64> = HashMap::new();
    let mut visiting = HashSet::new();
    for id in by_id.keys() {
        compute_thread_max_ts(id, &by_id, &children_map, &mut max_ts_memo, &mut visiting);
    }

    roots.sort_by(|a, b| {
        let ts_a = max_ts_memo.get(a).copied().unwrap_or(0);
        let ts_b = max_ts_memo.get(b).copied().unwrap_or(0);
        ts_b.cmp(&ts_a).then_with(|| b.cmp(a))
    });

    for child_ids in children_map.values_mut() {
        child_ids.sort_by(|a, b| {
            let ca = by_id.get(a).map(|s| s.created_ts).unwrap_or(0);
            let cb = by_id.get(b).map(|s| s.created_ts).unwrap_or(0);
            ca.cmp(&cb).then_with(|| a.cmp(b))
        });
    }

    let mut emitter = ThreadEmitter {
        by_id: &by_id,
        children_map: &children_map,
        emitted: HashSet::with_capacity(by_id.len()),
        rows: Vec::with_capacity(by_id.len()),
    };
    for root_id in &roots {
        emitter.emit(root_id, 0, "", "");
    }
    emitter.rows
}

fn mark_reachable(
    id: &str,
    children_map: &HashMap<String, Vec<String>>,
    visited: &mut HashSet<String>,
) {
    if !visited.insert(id.to_string()) {
        return;
    }
    if let Some(children) = children_map.get(id) {
        for c in children {
            mark_reachable(c, children_map, visited);
        }
    }
}

fn compute_thread_max_ts(
    id: &str,
    by_id: &HashMap<String, SessionSummary>,
    children_map: &HashMap<String, Vec<String>>,
    memo: &mut HashMap<String, u64>,
    visiting: &mut HashSet<String>,
) -> u64 {
    if let Some(&v) = memo.get(id) {
        return v;
    }
    if !visiting.insert(id.to_string()) {
        return 0;
    }
    let mut best = by_id.get(id).map(|s| s.updated_ts).unwrap_or(0);
    if let Some(children) = children_map.get(id) {
        for c in children {
            best = best.max(compute_thread_max_ts(
                c,
                by_id,
                children_map,
                memo,
                visiting,
            ));
        }
    }
    visiting.remove(id);
    memo.insert(id.to_string(), best);
    best
}

struct ThreadEmitter<'a> {
    by_id: &'a HashMap<String, SessionSummary>,
    children_map: &'a HashMap<String, Vec<String>>,
    emitted: HashSet<String>,
    rows: Vec<ThreadedSessionRow>,
}

impl ThreadEmitter<'_> {
    fn emit(&mut self, id: &str, depth: usize, own_prefix: &str, child_ancestor_prefix: &str) {
        if !self.emitted.insert(id.to_string()) {
            return;
        }
        let Some(summary) = self.by_id.get(id) else {
            return;
        };
        self.rows.push(ThreadedSessionRow {
            summary: summary.clone(),
            depth,
            tree_prefix: own_prefix.to_string(),
        });

        if let Some(children) = self.children_map.get(id) {
            let len = children.len();
            for (i, child_id) in children.iter().enumerate() {
                let is_last = i + 1 == len;
                let branch = if is_last { "└─> " } else { "├─> " };
                let next_ancestor = if is_last { "    " } else { "│   " };
                let child_own = format!("{child_ancestor_prefix}{branch}");
                let next_child_anc = format!("{child_ancestor_prefix}{next_ancestor}");
                self.emit(child_id, depth + 1, &child_own, &next_child_anc);
            }
        }
    }
}

pub(super) fn sort_summaries(list: &mut [SessionSummary], sort: SessionSort) {
    match sort {
        SessionSort::Threads | SessionSort::DateDesc => {
            list.sort_by(|a, b| {
                b.updated_ts
                    .cmp(&a.updated_ts)
                    .then_with(|| b.id.cmp(&a.id))
            });
        }
        SessionSort::DateAsc => {
            list.sort_by(|a, b| {
                a.updated_ts
                    .cmp(&b.updated_ts)
                    .then_with(|| a.id.cmp(&b.id))
            });
        }
        SessionSort::MessagesDesc => {
            list.sort_by(|a, b| {
                b.message_count
                    .cmp(&a.message_count)
                    .then_with(|| b.updated_ts.cmp(&a.updated_ts))
            });
        }
        SessionSort::Agent => {
            list.sort_by(|a, b| {
                a.agent
                    .to_ascii_lowercase()
                    .cmp(&b.agent.to_ascii_lowercase())
                    .then_with(|| b.updated_ts.cmp(&a.updated_ts))
            });
        }
        SessionSort::Subject => {
            list.sort_by(|a, b| {
                a.display_subject()
                    .to_ascii_lowercase()
                    .cmp(&b.display_subject().to_ascii_lowercase())
                    .then_with(|| b.updated_ts.cmp(&a.updated_ts))
            });
        }
    }
}
