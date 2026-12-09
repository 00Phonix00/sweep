//! Dependency validation and deterministic topological ordering for plugins.

use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};

use anyhow::{Result, bail};

/// Minimal node metadata needed to resolve plugin dependency order.
pub(super) struct DepNode<'a> {
    pub(super) name: &'a str,
    pub(super) file_name: &'a str,
    pub(super) depends: &'a [String],
    pub(super) soft_depends: &'a [String],
}

/// Outcome of resolving a batch of candidate plugins (e.g. during `load_dir`).
pub(super) struct ResolveResult {
    /// Indices into the candidate slice in valid topological load order.
    pub(super) order: Vec<usize>,
    /// Refused candidate indices with human-readable error messages.
    pub(super) refused: Vec<(usize, String)>,
    /// Non-fatal warnings (for example when a `soft_depends` cycle was broken).
    pub(super) warnings: Vec<String>,
}

/// Resolves hard dependencies (`depends`), refuses missing hard dependencies and hard
/// dependency cycles, and returns a deterministic topological load order honoring both
/// `depends` and present `soft_depends` with alphabetical `file_name` tie-breaking.
pub(super) fn resolve_load_order(nodes: &[DepNode<'_>]) -> ResolveResult {
    let n = nodes.len();
    let mut active: BTreeSet<usize> = (0..n).collect();
    let mut refused: BTreeMap<usize, String> = BTreeMap::new();
    let mut warnings = Vec::new();

    let name_to_idx: HashMap<&str, usize> = nodes
        .iter()
        .enumerate()
        .map(|(i, node)| (node.name, i))
        .collect();

    // Phase 0: refuse direct self-dependencies in `depends` and warn on self `soft_depends`.
    for (idx, node) in nodes.iter().enumerate() {
        if node.depends.iter().any(|d| d == node.name) {
            active.remove(&idx);
            refused.insert(
                idx,
                format!(
                    "plugin `{}` depends on itself (dependency cycle)",
                    node.name
                ),
            );
        }
        if node.soft_depends.iter().any(|d| d == node.name) {
            warnings.push(format!(
                "plugin `{}` lists itself in soft_depends; ignoring",
                node.name
            ));
        }
    }

    // Phase 1: transitively refuse plugins with missing or refused hard dependencies.
    loop {
        let mut newly_refused = Vec::new();
        for &idx in &active {
            let node = &nodes[idx];
            for dep in node.depends {
                match name_to_idx.get(dep.as_str()).copied() {
                    None => {
                        newly_refused.push((
                            idx,
                            format!("plugin `{}` requires missing dependency `{dep}`", node.name),
                        ));
                        break;
                    }
                    Some(dep_idx) if !active.contains(&dep_idx) => {
                        newly_refused.push((
                            idx,
                            format!(
                                "plugin `{}` requires unavailable dependency `{dep}`",
                                node.name
                            ),
                        ));
                        break;
                    }
                    Some(_) => {}
                }
            }
        }
        if newly_refused.is_empty() {
            break;
        }
        for (idx, msg) in newly_refused {
            active.remove(&idx);
            refused.insert(idx, msg);
        }
    }

    // Phase 2: detect hard-dependency cycles using Kahn's algorithm on `depends` only.
    // Unrelated acyclic plugins remain active while plugins in (or depending on) a cycle
    // are refused with a clear error message.
    if !active.is_empty() {
        let mut hard_in_deg: HashMap<usize, usize> = active.iter().map(|&i| (i, 0)).collect();
        let mut hard_adj: HashMap<usize, Vec<usize>> =
            active.iter().map(|&i| (i, Vec::new())).collect();

        for &idx in &active {
            let mut seen_deps = BTreeSet::new();
            for dep in nodes[idx].depends {
                if let Some(&dep_idx) = name_to_idx.get(dep.as_str())
                    && active.contains(&dep_idx)
                    && seen_deps.insert(dep_idx)
                {
                    hard_adj.get_mut(&dep_idx).unwrap().push(idx);
                    *hard_in_deg.get_mut(&idx).unwrap() += 1;
                }
            }
        }

        let mut queue: VecDeque<usize> = hard_in_deg
            .iter()
            .filter_map(|(&idx, &deg)| (deg == 0).then_some(idx))
            .collect();
        let mut visited = BTreeSet::new();

        while let Some(u) = queue.pop_front() {
            visited.insert(u);
            if let Some(neighbors) = hard_adj.get(&u) {
                for &v in neighbors {
                    let deg = hard_in_deg.get_mut(&v).unwrap();
                    *deg -= 1;
                    if *deg == 0 {
                        queue.push_back(v);
                    }
                }
            }
        }

        let cyclic: Vec<usize> = active
            .iter()
            .copied()
            .filter(|i| !visited.contains(i))
            .collect();
        if !cyclic.is_empty() {
            let mut names: Vec<&str> = cyclic.iter().map(|&i| nodes[i].name).collect();
            names.sort_unstable();
            let list = names.join(", ");
            for idx in cyclic {
                active.remove(&idx);
                refused.insert(
                    idx,
                    format!(
                        "plugin `{}` cannot be loaded due to dependency cycle involving: {list}",
                        nodes[idx].name
                    ),
                );
            }
        }
    }

    // Phase 3: deterministic topological sort on `depends` + present `soft_depends`
    // with alphabetical `file_name` tie-breaking.
    let order = topological_sort_active(nodes, &active, &name_to_idx, &mut warnings);

    ResolveResult {
        order,
        refused: refused.into_iter().collect(),
        warnings,
    }
}

/// Checks that `candidate` has all of its hard `depends` present in `nodes` and introduces
/// no hard-dependency cycle, then returns a deterministic topological ordering of all indices.
///
/// Pre-existing plugins whose hard dependency was previously unloaded are tolerated so
/// loading or reloading an unrelated plugin is not blocked.
pub(super) fn validate_and_sort_with_candidate(
    nodes: &[DepNode<'_>],
    candidate_idx: usize,
) -> Result<(Vec<usize>, Vec<String>)> {
    let candidate = &nodes[candidate_idx];
    let name_to_idx: HashMap<&str, usize> = nodes
        .iter()
        .enumerate()
        .map(|(i, node)| (node.name, i))
        .collect();

    for dep in candidate.depends {
        if dep == candidate.name {
            bail!(
                "plugin `{}` depends on itself (dependency cycle)",
                candidate.name
            );
        }
        if !name_to_idx.contains_key(dep.as_str()) {
            bail!(
                "plugin `{}` requires missing dependency `{dep}`",
                candidate.name
            );
        }
    }

    // Check whether `candidate_idx` participates in a hard-dependency cycle via DFS from
    // `candidate_idx` following `depends` edges.
    let mut stack = vec![candidate_idx];
    let mut visited = BTreeSet::new();
    while let Some(cur) = stack.pop() {
        for dep in nodes[cur].depends {
            if let Some(&dep_idx) = name_to_idx.get(dep.as_str()) {
                if dep_idx == candidate_idx {
                    bail!(
                        "loading plugin `{}` would introduce a dependency cycle",
                        candidate.name
                    );
                }
                if visited.insert(dep_idx) {
                    stack.push(dep_idx);
                }
            }
        }
    }

    let active: BTreeSet<usize> = (0..nodes.len()).collect();
    let mut warnings = Vec::new();
    let order = topological_sort_active(nodes, &active, &name_to_idx, &mut warnings);
    Ok((order, warnings))
}

fn topological_sort_active(
    nodes: &[DepNode<'_>],
    active: &BTreeSet<usize>,
    name_to_idx: &HashMap<&str, usize>,
    warnings: &mut Vec<String>,
) -> Vec<usize> {
    if active.is_empty() {
        return Vec::new();
    }

    let mut hard_in_deg: HashMap<usize, usize> = active.iter().map(|&i| (i, 0)).collect();
    let mut hard_adj: HashMap<usize, Vec<usize>> =
        active.iter().map(|&i| (i, Vec::new())).collect();
    let mut total_in_deg: HashMap<usize, usize> = active.iter().map(|&i| (i, 0)).collect();
    let mut total_adj: HashMap<usize, Vec<usize>> =
        active.iter().map(|&i| (i, Vec::new())).collect();

    for &idx in active {
        let mut seen_hard = BTreeSet::new();
        let mut seen_all = BTreeSet::new();
        for dep in nodes[idx].depends {
            if let Some(&dep_idx) = name_to_idx.get(dep.as_str())
                && dep_idx != idx
                && active.contains(&dep_idx)
                && seen_hard.insert(dep_idx)
            {
                hard_adj.get_mut(&dep_idx).unwrap().push(idx);
                *hard_in_deg.get_mut(&idx).unwrap() += 1;
                if seen_all.insert(dep_idx) {
                    total_adj.get_mut(&dep_idx).unwrap().push(idx);
                    *total_in_deg.get_mut(&idx).unwrap() += 1;
                }
            }
        }
        for sdep in nodes[idx].soft_depends {
            if let Some(&dep_idx) = name_to_idx.get(sdep.as_str())
                && dep_idx != idx
                && active.contains(&dep_idx)
                && seen_all.insert(dep_idx)
            {
                total_adj.get_mut(&dep_idx).unwrap().push(idx);
                *total_in_deg.get_mut(&idx).unwrap() += 1;
            }
        }
    }

    // Ready set ordered by `(file_name, idx)` for deterministic alphabetical tie-breaking.
    let mut ready: BTreeSet<(String, usize)> = total_in_deg
        .iter()
        .filter(|&(_, &deg)| deg == 0)
        .map(|(&idx, _)| (nodes[idx].file_name.to_string(), idx))
        .collect();
    let mut remaining = active.clone();
    let mut order = Vec::with_capacity(active.len());

    while !remaining.is_empty() {
        let next = if let Some(entry) = ready.pop_first() {
            entry.1
        } else {
            // Only possible when a soft_depends edge participates in a cycle; pick the
            // alphabetically-first remaining node with zero remaining hard dependencies.
            let fallback = remaining
                .iter()
                .copied()
                .filter(|i| hard_in_deg.get(i).copied().unwrap_or(0) == 0)
                .min_by(|&a, &b| {
                    nodes[a]
                        .file_name
                        .cmp(nodes[b].file_name)
                        .then_with(|| a.cmp(&b))
                })
                .unwrap_or_else(|| *remaining.iter().next().unwrap());
            warnings.push(format!(
                "breaking soft_depends cycle at plugin `{}`",
                nodes[fallback].name
            ));
            fallback
        };

        if !remaining.remove(&next) {
            continue;
        }
        order.push(next);

        if let Some(neighbors) = hard_adj.get(&next) {
            for &v in neighbors {
                if let Some(deg) = hard_in_deg.get_mut(&v)
                    && *deg > 0
                {
                    *deg -= 1;
                }
            }
        }
        if let Some(neighbors) = total_adj.get(&next) {
            for &v in neighbors {
                if remaining.contains(&v)
                    && let Some(deg) = total_in_deg.get_mut(&v)
                {
                    *deg = deg.saturating_sub(1);
                    if *deg == 0 {
                        ready.insert((nodes[v].file_name.to_string(), v));
                    }
                }
            }
        }
    }

    order
}
