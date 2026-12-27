//! Parallel wave planner matching `specs.py waves`.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

use super::PlanningError;
use super::specs::{DELIVERY, FRESH_START, Phase};

pub const DEFAULT_PARALLEL: usize = 3;
pub const MAX_PARALLEL: usize = 8;
pub const HOT_FILES: &[&str] = &[
    "package.json",
    "package-lock.json",
    "pnpm-lock.yaml",
    "yarn.lock",
    "bun.lock",
    "bun.lockb",
    "Cargo.toml",
    "Cargo.lock",
    "CHANGELOG.md",
    "composer.json",
    "composer.lock",
];

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GateEntry {
    pub task: String,
    pub gate: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WaveTaskState {
    pub title: Option<String>,
    pub status: String,
    pub state: String,
    pub wave: Option<usize>,
    pub reasons: Vec<String>,
    pub conflicts_with: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WavePlan {
    pub waves: Vec<Vec<String>>,
    pub order: Vec<String>,
    pub tasks: BTreeMap<String, WaveTaskState>,
    pub gates: Vec<GateEntry>,
    pub held: Vec<String>,
    pub max_parallel: usize,
    pub warnings: Vec<String>,
}

pub fn footprint(paths: Option<&[String]>) -> Option<Vec<String>> {
    let paths = paths?;
    if paths.is_empty() {
        return None;
    }
    let mut cleaned = Vec::with_capacity(paths.len());
    for raw in paths {
        let mut path = raw.trim();
        while let Some(stripped) = path.strip_prefix("./") {
            path = stripped;
        }
        let mut cut = path;
        if let Some(idx) = path.find(['*', '?', '[']) {
            cut = path[..idx].rsplit_once('/').map_or("", |(dir, _)| dir);
        }
        cleaned.push(cut.trim_end_matches('/').to_string());
    }
    Some(cleaned)
}

pub fn hot_match(a: &str, b: &str) -> bool {
    HOT_FILES.iter().any(|hot| {
        let in_a = a == *hot || a.ends_with(&format!("/{hot}"));
        let in_b = b == *hot || b.ends_with(&format!("/{hot}"));
        in_a && in_b
    })
}

pub fn overlapping_path(a: &[String], b: &[String]) -> Option<String> {
    let mut best: Option<String> = None;
    for x in a {
        for y in b {
            let hit = x == y
                || x.is_empty()
                || y.is_empty()
                || x.starts_with(&format!("{y}/"))
                || y.starts_with(&format!("{x}/"))
                || hot_match(x, y);
            if hit {
                let candidate = if x.len() >= y.len() { x } else { y };
                let candidate = if candidate.is_empty() { "." } else { candidate };
                if best.as_ref().is_none_or(|b| candidate.len() > b.len()) {
                    best = Some(candidate.to_string());
                }
            }
        }
    }
    best
}

fn reach(edges: &BTreeMap<String, BTreeSet<String>>, start: &str) -> BTreeSet<String> {
    let mut seen = BTreeSet::new();
    let mut stack: Vec<String> = edges
        .get(start)
        .map(|s| s.iter().cloned().collect())
        .unwrap_or_default();
    while let Some(node) = stack.pop() {
        if seen.insert(node.clone())
            && let Some(next) = edges.get(&node)
        {
            stack.extend(next.iter().cloned());
        }
    }
    seen
}

pub fn find_cycle(edges: &BTreeMap<String, BTreeSet<String>>) -> Option<Vec<String>> {
    let mut state: BTreeMap<&str, u8> = BTreeMap::new();
    let mut trail: Vec<String> = Vec::new();

    fn visit<'a>(
        node: &'a str,
        edges: &'a BTreeMap<String, BTreeSet<String>>,
        state: &mut BTreeMap<&'a str, u8>,
        trail: &mut Vec<String>,
    ) -> Option<Vec<String>> {
        state.insert(node, 1);
        trail.push(node.to_string());
        if let Some(nexts) = edges.get(node) {
            for nxt in nexts {
                match state.get(nxt.as_str()).copied() {
                    Some(1) => {
                        let start = trail.iter().position(|t| t == nxt).unwrap_or(0);
                        let mut cycle = trail[start..].to_vec();
                        cycle.push(nxt.clone());
                        return Some(cycle);
                    }
                    None => {
                        if let Some(found) = visit(nxt, edges, state, trail) {
                            return Some(found);
                        }
                    }
                    _ => {}
                }
            }
        }
        trail.pop();
        state.insert(node, 2);
        None
    }

    for node in edges.keys() {
        if !state.contains_key(node.as_str())
            && let Some(found) = visit(node, edges, &mut state, &mut trail)
        {
            return Some(found);
        }
    }
    None
}

pub fn plan_waves(
    phase: &Phase,
    max_parallel: usize,
    cleared: &[String],
    extra_done: &BTreeSet<String>,
    extra_running: &BTreeSet<String>,
    claimed: &BTreeSet<String>,
) -> Result<WavePlan, PlanningError> {
    let max_parallel = max_parallel.clamp(1, MAX_PARALLEL);
    let by_id: BTreeMap<&str, _> = phase.tasks.iter().map(|t| (t.id.as_str(), t)).collect();
    let ids: Vec<String> = by_id.keys().map(|s| (*s).to_string()).collect();
    let id_set: BTreeSet<String> = ids.iter().cloned().collect();

    let mut done: BTreeSet<String> = ids
        .iter()
        .filter(|i| by_id[i.as_str()].status == "Done")
        .cloned()
        .collect();
    for id in extra_done.intersection(&id_set) {
        done.insert(id.clone());
    }

    let mut running: BTreeSet<String> = BTreeSet::new();
    for id in &ids {
        if !done.contains(id)
            && (by_id[id.as_str()].status == "In Progress"
                || extra_running.contains(id)
                || claimed.contains(id))
        {
            running.insert(id.clone());
        }
    }

    let blocked: BTreeSet<String> = ids
        .iter()
        .filter(|i| {
            by_id[i.as_str()].status == "Blocked" && !done.contains(*i) && !running.contains(*i)
        })
        .cloned()
        .collect();
    let in_review: BTreeSet<String> = ids
        .iter()
        .filter(|i| {
            by_id[i.as_str()].status == "In Review" && !done.contains(*i) && !running.contains(*i)
        })
        .cloned()
        .collect();
    let pending: Vec<String> = ids
        .iter()
        .filter(|i| {
            !done.contains(*i)
                && !running.contains(*i)
                && !blocked.contains(*i)
                && !in_review.contains(*i)
        })
        .cloned()
        .collect();
    let delivery = ids
        .iter()
        .find(|i| by_id[i.as_str()].task_type.as_deref() == Some(DELIVERY))
        .cloned();
    let fresh = ids
        .iter()
        .find(|i| by_id[i.as_str()].task_type.as_deref() == Some(FRESH_START))
        .cloned();
    let needs: BTreeMap<&str, Vec<&String>> = ids
        .iter()
        .map(|id| {
            let own = &by_id[id.as_str()].depends_on;
            let first = fresh.iter().filter(|f| *f != id && !own.contains(f));
            (id.as_str(), first.chain(own).collect())
        })
        .collect();

    let mut held: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let mut changed = true;
    while changed {
        changed = false;
        for task_id in &pending {
            if held.contains_key(task_id) {
                continue;
            }
            let mut why = Vec::new();
            for &dep in &needs[task_id.as_str()] {
                if !by_id.contains_key(dep.as_str()) {
                    why.push(format!("depends:{dep} (unknown task)"));
                } else if blocked.contains(dep) {
                    why.push(format!("depends:{dep} (blocked)"));
                } else if in_review.contains(dep) {
                    why.push(format!("depends:{dep} (in review)"));
                } else if held.contains_key(dep) {
                    why.push(format!("depends:{dep} (held)"));
                }
            }
            if delivery.as_deref() == Some(task_id.as_str()) {
                for other in &ids {
                    if other == task_id {
                        continue;
                    }
                    let tag = if blocked.contains(other) {
                        Some("blocked")
                    } else if in_review.contains(other) {
                        Some("in review")
                    } else if held.contains_key(other) {
                        Some("held")
                    } else {
                        None
                    };
                    if let Some(tag) = tag {
                        why.push(format!("depends:{other} ({tag})"));
                    }
                }
            }
            if !why.is_empty() {
                held.insert(task_id.clone(), why);
                changed = true;
            }
        }
    }

    let nodes: Vec<String> = ids
        .iter()
        .filter(|i| {
            running.contains(*i)
                || (!done.contains(*i)
                    && !blocked.contains(*i)
                    && !in_review.contains(*i)
                    && !held.contains_key(*i))
        })
        .cloned()
        .collect();
    let node_set: BTreeSet<&str> = nodes.iter().map(String::as_str).collect();

    let mut dep_edges: BTreeMap<String, BTreeSet<String>> =
        nodes.iter().map(|n| (n.clone(), BTreeSet::new())).collect();
    for n in &nodes {
        for &dep in &needs[n.as_str()] {
            if node_set.contains(dep.as_str()) {
                dep_edges.entry(dep.clone()).or_default().insert(n.clone());
            }
        }
        if delivery.as_deref() == Some(n.as_str()) {
            for other in &nodes {
                if other != n {
                    dep_edges
                        .entry(other.clone())
                        .or_default()
                        .insert(n.clone());
                }
            }
        }
    }

    if let Some(cycle) = find_cycle(&dep_edges) {
        return Err(PlanningError::Refused(format!(
            "dependency cycle: {}",
            cycle.join(" -> ")
        )));
    }

    let mut indegree: BTreeMap<String, usize> = nodes.iter().map(|n| (n.clone(), 0)).collect();
    for dsts in dep_edges.values() {
        for dst in dsts {
            *indegree.entry(dst.clone()).or_default() += 1;
        }
    }
    let mut available: Vec<String> = nodes
        .iter()
        .filter(|n| indegree[n.as_str()] == 0)
        .cloned()
        .collect();
    available.sort_by_key(|n| (!running.contains(n), n.clone()));

    let mut topo = Vec::with_capacity(nodes.len());
    while !available.is_empty() {
        let node = available.remove(0);
        if let Some(dsts) = dep_edges.get(&node) {
            for dst in dsts {
                let deg = indegree.get_mut(dst).unwrap();
                *deg -= 1;
                if *deg == 0 {
                    available.push(dst.clone());
                }
            }
        }
        available.sort_by_key(|n| (!running.contains(n), n.clone()));
        topo.push(node);
    }

    let position: BTreeMap<&str, usize> = topo
        .iter()
        .enumerate()
        .map(|(i, n)| (n.as_str(), i))
        .collect();
    let reachable: BTreeMap<String, BTreeSet<String>> = nodes
        .iter()
        .map(|n| (n.clone(), reach(&dep_edges, n)))
        .collect();
    let feet: BTreeMap<String, Option<Vec<String>>> = nodes
        .iter()
        .map(|n| {
            (
                n.clone(),
                footprint(by_id[n.as_str()].affected_paths.as_deref()),
            )
        })
        .collect();

    let mut edges = dep_edges.clone();
    let mut conflict_with: BTreeMap<String, BTreeMap<String, String>> =
        nodes.iter().map(|n| (n.clone(), BTreeMap::new())).collect();

    for a in &nodes {
        for b in &nodes {
            if position[a.as_str()] >= position[b.as_str()]
                || reachable[a].contains(b)
                || reachable[b].contains(a)
            {
                continue;
            }
            let reason = match (&feet[a], &feet[b]) {
                (None, _) => format!("unknown-footprint:{a}"),
                (_, None) => format!("unknown-footprint:{b}"),
                (Some(fa), Some(fb)) => match overlapping_path(fa, fb) {
                    Some(path) => format!("paths:{path}"),
                    None => continue,
                },
            };
            edges.entry(a.clone()).or_default().insert(b.clone());
            conflict_with
                .entry(b.clone())
                .or_default()
                .insert(a.clone(), reason);
        }
    }

    let mut preds: BTreeMap<String, BTreeSet<String>> =
        nodes.iter().map(|n| (n.clone(), BTreeSet::new())).collect();
    for (src, dsts) in &edges {
        for dst in dsts {
            preds.entry(dst.clone()).or_default().insert(src.clone());
        }
    }
    let mut level: BTreeMap<String, usize> = BTreeMap::new();
    for n in &topo {
        let max_pred = preds[n]
            .iter()
            .filter_map(|p| level.get(p).copied())
            .max()
            .unwrap_or(0);
        level.insert(n.clone(), max_pred + 1);
    }

    let mut ordered_levels: BTreeMap<usize, Vec<String>> = BTreeMap::new();
    for n in &topo {
        ordered_levels.entry(level[n]).or_default().push(n.clone());
    }
    let mut wave_lists: Vec<Vec<String>> = Vec::new();
    for mut members in ordered_levels.into_values() {
        members.sort_by_key(|n| (!running.contains(n), n.clone()));
        for chunk in members.chunks(max_parallel) {
            wave_lists.push(chunk.to_vec());
        }
    }

    let mut wave_of: BTreeMap<String, usize> = BTreeMap::new();
    for (idx, members) in wave_lists.iter().enumerate() {
        for n in members {
            wave_of.insert(n.clone(), idx + 1);
        }
    }

    let mut gates = Vec::new();
    let mut gated = BTreeSet::new();
    for n in &nodes {
        for gate in &by_id[n.as_str()].external_gates {
            let is_cleared = cleared.iter().any(|c| {
                !c.is_empty() && gate.to_ascii_lowercase().contains(&c.to_ascii_lowercase())
            });
            if pending.contains(n) && !is_cleared {
                gates.push(GateEntry {
                    task: n.clone(),
                    gate: gate.clone(),
                });
                gated.insert(n.clone());
            }
        }
    }

    let mut tasks = BTreeMap::new();
    for id in &ids {
        let task = by_id[id.as_str()];
        let mut reasons = Vec::new();
        let mut conflicts = Vec::new();
        let state = if done.contains(id) {
            "done"
        } else if running.contains(id) {
            "running"
        } else if blocked.contains(id) {
            "blocked"
        } else if in_review.contains(id) {
            "in-review"
        } else if let Some(why) = held.get(id) {
            reasons.extend(why.iter().cloned());
            "waiting"
        } else {
            for dep in &needs[id.as_str()] {
                if node_set.contains(dep.as_str()) {
                    reasons.push(format!("depends:{dep}"));
                }
            }
            if fresh.as_deref() == Some(id.as_str()) {
                reasons.push("fresh-start:first".to_string());
            }
            if delivery.as_deref() == Some(id.as_str()) {
                reasons.push("delivery:last".to_string());
            }
            if let Some(cw) = conflict_with.get(id) {
                for (pred, why) in cw {
                    conflicts.push(pred.clone());
                    reasons.push(why.clone());
                }
            }
            if feet.get(id).is_some_and(Option::is_none)
                && ![&delivery, &fresh].contains(&&Some(id.clone()))
            {
                reasons.push("unknown-footprint".to_string());
            }
            for g in &gates {
                if g.task == *id {
                    reasons.push(format!("gate:{}", g.gate));
                }
            }
            let has_preds = preds.get(id).is_some_and(|p| !p.is_empty());
            if gated.contains(id) {
                "gated"
            } else if has_preds {
                "waiting"
            } else {
                "ready"
            }
        };
        let mut dedup = Vec::new();
        for r in reasons {
            if !dedup.contains(&r) {
                dedup.push(r);
            }
        }
        tasks.insert(
            id.clone(),
            WaveTaskState {
                title: task.title.clone(),
                status: task.status.clone(),
                state: state.to_string(),
                wave: wave_of.get(id).copied(),
                reasons: dedup,
                conflicts_with: conflicts,
            },
        );
    }

    let order = wave_lists.iter().flatten().cloned().collect();
    Ok(WavePlan {
        waves: wave_lists,
        order,
        tasks,
        gates,
        held: held.into_keys().collect(),
        max_parallel,
        warnings: Vec::new(),
    })
}

pub fn waves_section(plan: &WavePlan) -> String {
    let mut lines = vec![
        "## Parallel Waves".to_string(),
        String::new(),
        "Generated by `specs.py waves <phase> --write`; regenerate after changing tasks, dependencies, or paths. Tasks in one wave can run side by side.".to_string(),
        String::new(),
        "| Wave | Tasks | Why the rest wait |".to_string(),
        "|---|---|---|".to_string(),
    ];
    for (idx, wave) in plan.waves.iter().enumerate() {
        let mut why = Vec::new();
        for id in wave {
            if let Some(st) = plan.tasks.get(id)
                && !st.reasons.is_empty()
            {
                why.push(format!("{id}: {}", st.reasons.join(", ")));
            }
        }
        let reason_col = if why.is_empty() {
            "ready now".to_string()
        } else {
            why.join(" · ")
        };
        lines.push(format!(
            "| {} | {} | {reason_col} |",
            idx + 1,
            wave.join(" · ")
        ));
    }
    lines.join("\n")
}
