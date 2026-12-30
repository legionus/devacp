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
    let mut by_id: HashMap<String, SessionSummary> =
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

    enum EmitTask<'a> {
        Enter {
            id: &'a str,
            depth: usize,
            branch: &'static str,
            next_ancestor: &'static str,
        },
        RestorePrefix(usize),
    }

    let mut emitted: HashSet<&str> = HashSet::with_capacity(by_id.len());
    let mut rows: Vec<ThreadedSessionRow> = Vec::with_capacity(by_id.len());
    let mut prefix_buf = String::new();
    let mut stack: Vec<EmitTask<'_>> = Vec::new();

    for root_id in &roots {
        stack.push(EmitTask::Enter {
            id: root_id.as_str(),
            depth: 0,
            branch: "",
            next_ancestor: "",
        });
        while let Some(task) = stack.pop() {
            match task {
                EmitTask::RestorePrefix(prev_len) => {
                    prefix_buf.truncate(prev_len);
                }
                EmitTask::Enter {
                    id,
                    depth,
                    branch,
                    next_ancestor,
                } => {
                    if !emitted.insert(id) {
                        continue;
                    }
                    if let Some(summary) = by_id.remove(id) {
                        let tree_prefix = if branch.is_empty() {
                            String::new()
                        } else {
                            let mut p = String::with_capacity(prefix_buf.len() + branch.len());
                            p.push_str(&prefix_buf);
                            p.push_str(branch);
                            p
                        };
                        rows.push(ThreadedSessionRow {
                            summary,
                            depth,
                            tree_prefix,
                        });
                    }
                    if let Some(children) = children_map.get(id)
                        && !children.is_empty()
                    {
                        let prev_len = prefix_buf.len();
                        if !next_ancestor.is_empty() {
                            prefix_buf.push_str(next_ancestor);
                        }
                        stack.push(EmitTask::RestorePrefix(prev_len));
                        let len = children.len();
                        for (i, child_id) in children.iter().enumerate().rev() {
                            let is_last = i + 1 == len;
                            stack.push(EmitTask::Enter {
                                id: child_id.as_str(),
                                depth: depth + 1,
                                branch: if is_last { "└─> " } else { "├─> " },
                                next_ancestor: if is_last { "    " } else { "│   " },
                            });
                        }
                    }
                }
            }
        }
    }
    rows
}

fn mark_reachable<'a>(
    start: &'a str,
    children_map: &'a HashMap<String, Vec<String>>,
    visited: &mut HashSet<String>,
) {
    let mut stack = vec![start];
    while let Some(id) = stack.pop() {
        if !visited.insert(id.to_string()) {
            continue;
        }
        if let Some(children) = children_map.get(id) {
            for c in children {
                if !visited.contains(c) {
                    stack.push(c.as_str());
                }
            }
        }
    }
}

fn compute_thread_max_ts<'a>(
    start: &'a str,
    by_id: &HashMap<String, SessionSummary>,
    children_map: &'a HashMap<String, Vec<String>>,
    memo: &mut HashMap<String, u64>,
    visiting: &mut HashSet<String>,
) {
    let mut stack: Vec<(&'a str, bool)> = vec![(start, false)];
    while let Some((id, expanded)) = stack.pop() {
        if expanded {
            let mut best = by_id.get(id).map(|s| s.updated_ts).unwrap_or(0);
            if let Some(children) = children_map.get(id) {
                for c in children {
                    best = best.max(memo.get(c).copied().unwrap_or(0));
                }
            }
            visiting.remove(id);
            memo.insert(id.to_string(), best);
        } else {
            if memo.contains_key(id) || !visiting.insert(id.to_string()) {
                continue;
            }
            stack.push((id, true));
            if let Some(children) = children_map.get(id) {
                for c in children {
                    if !memo.contains_key(c) && !visiting.contains(c) {
                        stack.push((c.as_str(), false));
                    }
                }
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
