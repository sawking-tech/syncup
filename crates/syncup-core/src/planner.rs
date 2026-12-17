use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::time::Instant;

use serde::{Deserialize, Serialize};

use crate::error::{CoreError, ScopeConflict};
use crate::ops::{Phase, TrustedRegistry};
use crate::path_safety::normalize_rel_path;
use crate::policy::{FilePolicy, Impact, StageKind};
use crate::ports::StageSlicer;
use crate::snapshot::{IndexDelta, Snapshots};

/// Folds only explicitly declared policies so `FilePolicy::default()` flags
/// (like `adapt_on_manual: false`) never clobber a declared rule via `&&`.
fn join_declared<'a>(items: impl IntoIterator<Item = Option<&'a FilePolicy>>) -> FilePolicy {
    let mut acc: Option<FilePolicy> = None;
    for item in items.into_iter().flatten() {
        acc = Some(match acc {
            Some(prev) => prev.join(item),
            None => *item,
        });
    }
    acc.unwrap_or_default()
}

/// Partial plan produced by a single read-only planning plugin over its sub-hierarchy.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct PlanFragment {
    pub source: String,
    pub nodes: BTreeMap<String, BTreeSet<String>>,
    /// Hard dependency edges: `(dependent_node, dependency_node)`.
    pub edges: Vec<(String, String)>,
    pub policy: BTreeMap<String, FilePolicy>,
    /// `(node_or_path, phase, op_name)`
    pub ops: Vec<(String, Phase, String)>,
}

/// Fluent Builder for assembling format-plugin `PlanFragment`s safely.
#[derive(Debug, Clone)]
pub struct PlanFragmentBuilder {
    fragment: PlanFragment,
}

impl PlanFragmentBuilder {
    pub fn new(source: impl Into<String>) -> Self {
        Self {
            fragment: PlanFragment {
                source: source.into(),
                ..PlanFragment::default()
            },
        }
    }

    pub fn node<I, S>(mut self, node_id: impl Into<String>, paths: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        let entry = self.fragment.nodes.entry(node_id.into()).or_default();
        for p in paths {
            entry.insert(p.into());
        }
        self
    }

    pub fn edge(mut self, dependent: impl Into<String>, dependency: impl Into<String>) -> Self {
        self.fragment
            .edges
            .push((dependent.into(), dependency.into()));
        self
    }

    pub fn policy(mut self, target: impl Into<String>, policy: FilePolicy) -> Self {
        let key = target.into();
        self.fragment
            .policy
            .entry(key)
            .and_modify(|existing| *existing = existing.join(&policy))
            .or_insert(policy);
        self
    }

    pub fn op(
        mut self,
        target: impl Into<String>,
        phase: Phase,
        op_name: impl Into<String>,
    ) -> Self {
        self.fragment
            .ops
            .push((target.into(), phase, op_name.into()));
        self
    }

    pub fn build(self) -> PlanFragment {
        self.fragment
    }
}

/// Commutatively merged dependency graph over active diff nodes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FullGraph {
    pub node_paths: BTreeMap<String, Vec<String>>,
    pub hard_deps: BTreeMap<String, BTreeSet<String>>,
    pub deps: BTreeMap<String, BTreeSet<String>>,
    pub edge_sources: BTreeMap<(String, String), BTreeSet<String>>,
    pub policy: BTreeMap<String, FilePolicy>,
    pub node_policy: BTreeMap<String, FilePolicy>,
    pub ops_by_target: BTreeMap<String, BTreeMap<Phase, Vec<String>>>,
    pub warnings: Vec<String>,
}

impl FullGraph {
    /// Computes the effective policy for `(node_id, path)` by joining declared node and path policies.
    pub fn effective_policy(&self, node_id: &str, path: &str) -> FilePolicy {
        join_declared([self.policy.get(node_id), self.policy.get(path)])
    }
}

/// One validated execution stage in the stage plan.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StagePlan {
    pub stage_id: usize,
    pub nodes: Vec<String>,
    pub paths: Vec<String>,
    pub gate: bool,
    pub ops_by_phase: BTreeMap<Phase, Vec<String>>,
}

/// Function type for pluggable stage slicers.
pub type SlicerFn = fn(&FullGraph) -> Vec<Vec<String>>;

/// Default slicer: topological depth levels (Mirsky/ASAP) with `stage=self` nodes isolated.
pub fn slice_by_levels(graph: &FullGraph) -> Vec<Vec<String>> {
    let mut depth: BTreeMap<String, usize> = BTreeMap::new();

    fn lvl(u: &str, graph: &FullGraph, depth: &mut BTreeMap<String, usize>) -> usize {
        if let Some(&d) = depth.get(u) {
            return d;
        }
        let d = match graph.deps.get(u) {
            Some(deps) if !deps.is_empty() => {
                1 + deps.iter().map(|v| lvl(v, graph, depth)).max().unwrap_or(0)
            }
            _ => 0,
        };
        depth.insert(u.to_string(), d);
        d
    }

    for n in graph.node_paths.keys() {
        lvl(n, graph, &mut depth);
    }

    let max_depth = depth.values().copied().max();
    let mut result = Vec::new();
    let Some(max_d) = max_depth else {
        return result;
    };

    for d in 0..=max_d {
        let at_d: Vec<String> = depth
            .iter()
            .filter_map(|(n, &l)| if l == d { Some(n.clone()) } else { None })
            .collect();
        let mut self_nodes = Vec::new();
        let mut batch_nodes = Vec::new();
        for n in at_d {
            let is_self = graph
                .node_policy
                .get(&n)
                .map(|p| p.stage == StageKind::SelfStage)
                .unwrap_or(false);
            if is_self {
                self_nodes.push(n);
            } else {
                batch_nodes.push(n);
            }
        }
        for sn in self_nodes {
            result.push(vec![sn]);
        }
        if !batch_nodes.is_empty() {
            result.push(batch_nodes);
        }
    }
    result
}

/// Alternative slicer: one node per stage in deterministic topological order.
pub fn slice_per_node(graph: &FullGraph) -> Vec<Vec<String>> {
    slice_by_levels(graph)
        .into_iter()
        .flat_map(|lvl| lvl.into_iter().map(|n| vec![n]))
        .collect()
}

fn folder_of(path: &str) -> String {
    match path.rsplit_once('/') {
        Some((dir, _)) => format!("{dir}/"),
        None => String::new(),
    }
}

fn reaches(adj: &BTreeMap<String, BTreeSet<String>>, start: &str, target: &str) -> bool {
    let mut stack = vec![start.to_string()];
    let mut seen = BTreeSet::new();
    while let Some(cur) = stack.pop() {
        if cur == target {
            return true;
        }
        if !seen.insert(cur.clone()) {
            continue;
        }
        if let Some(neighbors) = adj.get(&cur) {
            for nxt in neighbors {
                stack.push(nxt.clone());
            }
        }
    }
    false
}

fn find_cycle(nodes: &[String], adj: &BTreeMap<String, BTreeSet<String>>) -> Option<Vec<String>> {
    let mut visited = BTreeSet::new();
    let mut stack_list: Vec<String> = Vec::new();
    let mut stack_set = BTreeSet::new();

    fn dfs(
        u: &str,
        adj: &BTreeMap<String, BTreeSet<String>>,
        visited: &mut BTreeSet<String>,
        stack_list: &mut Vec<String>,
        stack_set: &mut BTreeSet<String>,
    ) -> Option<Vec<String>> {
        visited.insert(u.to_string());
        stack_list.push(u.to_string());
        stack_set.insert(u.to_string());

        if let Some(neighbors) = adj.get(u) {
            for v in neighbors {
                if !visited.contains(v) {
                    if let Some(cyc) = dfs(v, adj, visited, stack_list, stack_set) {
                        return Some(cyc);
                    }
                } else if stack_set.contains(v) {
                    let idx = stack_list.iter().position(|x| x == v).unwrap_or(0);
                    let mut cyc = stack_list[idx..].to_vec();
                    cyc.push(v.clone());
                    return Some(cyc);
                }
            }
        }

        stack_list.pop();
        stack_set.remove(u);
        None
    }

    for n in nodes {
        if !visited.contains(n) {
            if let Some(cyc) = dfs(n, adj, &mut visited, &mut stack_list, &mut stack_set) {
                return Some(cyc);
            }
        }
    }
    None
}

/// Format-agnostic L1-L5 planner turning snapshots and `PlanFragment`s into validated `StagePlan`s.
pub struct Planner;

impl Planner {
    /// Commutatively merges `PlanFragment`s into `FullGraph` (L1-L4).
    pub fn merge_fragments(
        snapshots: &Snapshots,
        fragments: &[PlanFragment],
        index_delta: &IndexDelta,
    ) -> Result<FullGraph, CoreError> {
        let span = tracing::debug_span!("planner.merge_fragments", fragments = fragments.len());
        let _entered = span.enter();
        let started = Instant::now();
        let diff = snapshots.diff_paths();
        let mut merged_nodes: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
        let mut merged_policy: BTreeMap<String, FilePolicy> = BTreeMap::new();
        let mut merged_ops: BTreeMap<String, BTreeMap<Phase, BTreeSet<String>>> = BTreeMap::new();
        let mut raw_edges: Vec<(String, String, String)> = Vec::new();
        let mut node_sources: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
        let mut warnings: Vec<String> = Vec::new();

        for frag in fragments {
            for (nid, paths) in &frag.nodes {
                let entry = merged_nodes.entry(nid.clone()).or_default();
                for p in paths {
                    entry.insert(normalize_rel_path(p)?);
                }
                node_sources
                    .entry(nid.clone())
                    .or_default()
                    .insert(frag.source.clone());
            }
            for (key, pol) in &frag.policy {
                merged_policy
                    .entry(key.clone())
                    .and_modify(|existing| *existing = existing.join(pol))
                    .or_insert(*pol);
            }
            for (target, phase, op_name) in &frag.ops {
                merged_ops
                    .entry(target.clone())
                    .or_default()
                    .entry(*phase)
                    .or_default()
                    .insert(op_name.clone());
            }
            for (u, v) in &frag.edges {
                raw_edges.push((u.clone(), v.clone(), frag.source.clone()));
            }
        }

        // Strict laminar family check: disjoint, strictly nested, or identical node_id.
        let node_ids: Vec<String> = merged_nodes.keys().cloned().collect();
        for i in 0..node_ids.len() {
            for j in (i + 1)..node_ids.len() {
                let ni = &node_ids[i];
                let nj = &node_ids[j];
                let pi = &merged_nodes[ni];
                let pj = &merged_nodes[nj];
                if !pi.is_empty() && pi == pj {
                    return Err(CoreError::DuplicateScope(Box::new(ScopeConflict {
                        node_a: ni.clone(),
                        sources_a: node_sources[ni].iter().cloned().collect(),
                        node_b: nj.clone(),
                        sources_b: node_sources[nj].iter().cloned().collect(),
                        paths: pi.iter().cloned().collect(),
                    })));
                }
                let inter: BTreeSet<String> = pi.intersection(pj).cloned().collect();
                if !(inter.is_empty() || pi.is_subset(pj) || pj.is_subset(pi)) {
                    return Err(CoreError::NonNestedOverlap(Box::new(ScopeConflict {
                        node_a: ni.clone(),
                        sources_a: node_sources[ni].iter().cloned().collect(),
                        node_b: nj.clone(),
                        sources_b: node_sources[nj].iter().cloned().collect(),
                        paths: inter.into_iter().collect(),
                    })));
                }
            }
        }

        // Assign every known path to its unique minimal enclosing node.
        let mut path_owner: BTreeMap<String, String> = BTreeMap::new();
        for nid in &node_ids {
            let size = merged_nodes[nid].len();
            for p in &merged_nodes[nid] {
                let replace = match path_owner.get(p) {
                    None => true,
                    Some(prev) => size < merged_nodes[prev].len(),
                };
                if replace {
                    path_owner.insert(p.clone(), nid.clone());
                }
            }
        }

        let unclassified: Vec<String> = diff
            .iter()
            .filter(|p| !path_owner.contains_key(*p))
            .cloned()
            .collect();
        if !unclassified.is_empty() {
            return Err(CoreError::UnclassifiedPaths {
                paths: unclassified,
            });
        }

        let mut assigned_diff: BTreeMap<String, String> = BTreeMap::new();
        let mut active_set: BTreeSet<String> = BTreeSet::new();
        for p in &diff {
            let owner = path_owner[p].clone();
            active_set.insert(owner.clone());
            assigned_diff.insert(p.clone(), owner);
        }
        let active_nodes: Vec<String> = active_set.iter().cloned().collect();
        let mut node_paths: BTreeMap<String, Vec<String>> = active_nodes
            .iter()
            .map(|n| (n.clone(), Vec::new()))
            .collect();
        for (p, n) in &assigned_diff {
            if let Some(list) = node_paths.get_mut(n) {
                list.push(p.clone());
            }
        }

        // Effective policy per active node = join of declared node and diff path policies.
        let mut node_policy: BTreeMap<String, FilePolicy> = BTreeMap::new();
        for n in &active_nodes {
            let pol = join_declared(
                std::iter::once(merged_policy.get(n))
                    .chain(node_paths[n].iter().map(|p| merged_policy.get(p))),
            );
            node_policy.insert(n.clone(), pol);
        }

        // Full hard dependency graph across all declared nodes (including unchanged intermediates).
        let all_nodes: Vec<String> = node_ids
            .iter()
            .cloned()
            .collect::<BTreeSet<_>>()
            .union(&active_set)
            .cloned()
            .collect();
        let mut full_hard: BTreeMap<String, BTreeSet<String>> = all_nodes
            .iter()
            .map(|n| (n.clone(), BTreeSet::new()))
            .collect();
        let mut full_sources: BTreeMap<(String, String), BTreeSet<String>> = BTreeMap::new();

        raw_edges.sort();
        for (u, v, src) in raw_edges {
            let u_n = path_owner.get(&u).cloned().unwrap_or(u);
            let v_n = path_owner.get(&v).cloned().unwrap_or(v);
            if full_hard.contains_key(&u_n) && full_hard.contains_key(&v_n) && u_n != v_n {
                full_hard.get_mut(&u_n).unwrap().insert(v_n.clone());
                full_sources.entry((u_n, v_n)).or_default().insert(src);
            }
        }

        if let Some(cyc) = find_cycle(&all_nodes, &full_hard) {
            let mut involved = BTreeSet::new();
            for win in cyc.windows(2) {
                if let Some(srcs) = full_sources.get(&(win[0].clone(), win[1].clone())) {
                    involved.extend(srcs.iter().cloned());
                }
            }
            return Err(CoreError::CycleDetected {
                cycle: cyc,
                sources: involved.into_iter().collect(),
            });
        }

        // Project transitive hard dependencies onto active_nodes.
        let mut hard_deps: BTreeMap<String, BTreeSet<String>> = active_nodes
            .iter()
            .map(|n| (n.clone(), BTreeSet::new()))
            .collect();
        let mut deps: BTreeMap<String, BTreeSet<String>> = active_nodes
            .iter()
            .map(|n| (n.clone(), BTreeSet::new()))
            .collect();
        let mut edge_sources: BTreeMap<(String, String), BTreeSet<String>> = BTreeMap::new();

        for u in &active_nodes {
            let mut queue: VecDeque<(String, BTreeSet<String>)> = full_hard[u]
                .iter()
                .map(|v| {
                    let srcs = full_sources
                        .get(&(u.clone(), v.clone()))
                        .cloned()
                        .unwrap_or_default();
                    (v.clone(), srcs)
                })
                .collect();
            let mut seen_u = BTreeSet::from([u.clone()]);
            while let Some((cur, srcs)) = queue.pop_front() {
                if !seen_u.insert(cur.clone()) {
                    continue;
                }
                if active_set.contains(&cur) && u != &cur {
                    hard_deps.get_mut(u).unwrap().insert(cur.clone());
                    deps.get_mut(u).unwrap().insert(cur.clone());
                    edge_sources
                        .entry((u.clone(), cur.clone()))
                        .or_default()
                        .extend(srcs.iter().cloned());
                }
                if let Some(nexts) = full_hard.get(&cur) {
                    for nxt in nexts {
                        if !seen_u.contains(nxt) {
                            let mut next_srcs = srcs.clone();
                            if let Some(extra) = full_sources.get(&(cur.clone(), nxt.clone())) {
                                next_srcs.extend(extra.iter().cloned());
                            }
                            queue.push_back((nxt.clone(), next_srcs));
                        }
                    }
                }
            }
        }

        let mut add_soft = |u: &str, v: &str, src: String| {
            if u == v || !active_set.contains(u) || !active_set.contains(v) {
                return;
            }
            if deps[u].contains(v) {
                edge_sources
                    .entry((u.to_string(), v.to_string()))
                    .or_default()
                    .insert(src);
                return;
            }
            if reaches(&deps, v, u) {
                warnings.push(format!(
                    "Dropped soft edge {u} -> {v} ({src}): contradicts higher-priority edge"
                ));
                return;
            }
            deps.get_mut(u).unwrap().insert(v.to_string());
            edge_sources
                .entry((u.to_string(), v.to_string()))
                .or_default()
                .insert(src);
        };

        // L4 Layer 1 (soft): Move edges from IndexDelta (destination before old home).
        for (_sym, old_p, new_p) in &index_delta.moved {
            if let (Some(old_n), Some(new_n)) = (assigned_diff.get(old_p), assigned_diff.get(new_p))
            {
                if old_n != new_n {
                    add_soft(old_n, new_n, "index_delta:move".to_string());
                }
            }
        }

        // L4 Layer 2 (soft): Implicit impact edges (REPO and SUBTREE).
        let mut subtree_folders_by_node: BTreeMap<String, BTreeSet<String>> = active_nodes
            .iter()
            .map(|n| (n.clone(), BTreeSet::new()))
            .collect();
        for n in &active_nodes {
            for p in &node_paths[n] {
                let pol = join_declared([merged_policy.get(n), merged_policy.get(p)]);
                if pol.impact == Impact::Subtree {
                    subtree_folders_by_node
                        .get_mut(n)
                        .unwrap()
                        .insert(folder_of(p));
                }
            }
        }

        for n in &active_nodes {
            if node_policy[n].impact == Impact::Repo {
                for other in &active_nodes {
                    if other != n && node_policy[other].impact != Impact::Repo {
                        add_soft(other, n, format!("impact:repo({n})"));
                    }
                }
            }
            let folders = subtree_folders_by_node[n].clone();
            for folder in folders {
                for other in &active_nodes {
                    if other == n || node_policy[other].impact == Impact::Repo {
                        continue;
                    }
                    if subtree_folders_by_node[other].contains(&folder) {
                        // Peer subtree configs in the same folder do not order against each other.
                        continue;
                    }
                    if node_paths[other].iter().any(|p| p.starts_with(&folder)) {
                        add_soft(other, n, format!("impact:subtree({n})"));
                    }
                }
            }
        }

        // L4 Layer 3 (soft): Rule-registry priority (higher runs earlier; unset defaults to 0).
        for i in 0..active_nodes.len() {
            for j in (i + 1)..active_nodes.len() {
                let ni = &active_nodes[i];
                let nj = &active_nodes[j];
                let pi = node_policy[ni].effective_priority();
                let pj = node_policy[nj].effective_priority();
                if pi > pj {
                    add_soft(nj, ni, format!("priority({ni}:{pi}>{nj}:{pj})"));
                } else if pj > pi {
                    add_soft(ni, nj, format!("priority({nj}:{pj}>{ni}:{pi})"));
                }
            }
        }

        let ops_by_target = merged_ops
            .into_iter()
            .map(|(t, ph_map)| {
                let phases = ph_map
                    .into_iter()
                    .map(|(ph, ops)| (ph, ops.into_iter().collect()))
                    .collect();
                (t, phases)
            })
            .collect();

        tracing::info!(
            nodes = active_nodes.len(),
            edges = deps.values().map(BTreeSet::len).sum::<usize>(),
            warnings = warnings.len(),
            elapsed_ms = started.elapsed().as_millis() as u64,
            "planner merged fragments"
        );

        Ok(FullGraph {
            node_paths,
            hard_deps,
            deps,
            edge_sources,
            policy: merged_policy,
            node_policy,
            ops_by_target,
            warnings,
        })
    }

    /// Validates a slicer's stage partition and verifies all mutating operations against `registry` (L5).
    pub fn validate_and_build(
        graph: &FullGraph,
        raw_stages: Vec<Vec<String>>,
        registry: &TrustedRegistry,
    ) -> Result<Vec<StagePlan>, CoreError> {
        let span =
            tracing::debug_span!("planner.validate_and_build", raw_stages = raw_stages.len());
        let _entered = span.enter();
        let started = Instant::now();
        let mut seen_nodes: BTreeMap<String, usize> = BTreeMap::new();
        for (idx, grp) in raw_stages.iter().enumerate() {
            if grp.is_empty() {
                return Err(CoreError::InvalidSlicer(format!(
                    "Empty stage at index {idx}"
                )));
            }
            for n in grp {
                if !graph.node_paths.contains_key(n) {
                    return Err(CoreError::InvalidSlicer(format!(
                        "Unknown node '{n}' in slicer output"
                    )));
                }
                if seen_nodes.insert(n.clone(), idx).is_some() {
                    return Err(CoreError::InvalidSlicer(format!(
                        "Duplicate node '{n}' in slicer output"
                    )));
                }
            }
            if grp.len() > 1 {
                for n in grp {
                    if graph
                        .node_policy
                        .get(n)
                        .map(|p| p.stage == StageKind::SelfStage)
                        .unwrap_or(false)
                    {
                        return Err(CoreError::InvalidSlicer(format!(
                            "Isolated stage=SELF node '{n}' shares stage {idx} with {grp:?}"
                        )));
                    }
                }
            }
        }

        let missing: Vec<String> = graph
            .node_paths
            .keys()
            .filter(|n| !seen_nodes.contains_key(*n))
            .cloned()
            .collect();
        if !missing.is_empty() {
            return Err(CoreError::InvalidSlicer(format!(
                "Slicer dropped nodes: {missing:?}"
            )));
        }

        for (u, dep_set) in &graph.deps {
            for v in dep_set {
                if seen_nodes[v] >= seen_nodes[u] {
                    return Err(CoreError::InvalidSlicer(format!(
                        "Slicer violated edge {u} -> {v}: stage({v})={} >= stage({u})={}",
                        seen_nodes[v], seen_nodes[u]
                    )));
                }
            }
        }

        let mut stages = Vec::with_capacity(raw_stages.len());
        for (idx, grp) in raw_stages.into_iter().enumerate() {
            let mut paths: Vec<String> = grp
                .iter()
                .flat_map(|n| graph.node_paths[n].iter().cloned())
                .collect();
            paths.sort();

            let gate = grp
                .iter()
                .any(|n| graph.node_policy.get(n).map(|p| p.gate).unwrap_or(false));

            let mut ops_by_phase: BTreeMap<Phase, Vec<String>> = BTreeMap::new();
            for target in grp.iter().chain(paths.iter()) {
                if let Some(phase_map) = graph.ops_by_target.get(target) {
                    for (&phase, op_list) in phase_map {
                        for op_name in op_list {
                            if !registry.contains(op_name) {
                                return Err(CoreError::UntrustedOperation {
                                    op: op_name.clone(),
                                    phase: phase.to_string(),
                                });
                            }
                            let entry = ops_by_phase.entry(phase).or_default();
                            if !entry.contains(op_name) {
                                entry.push(op_name.clone());
                            }
                        }
                    }
                }
            }

            stages.push(StagePlan {
                stage_id: idx,
                nodes: grp,
                paths,
                gate,
                ops_by_phase,
            });
        }

        if let Some(last) = stages.last_mut() {
            last.gate = true;
        }
        tracing::info!(
            stages = stages.len(),
            elapsed_ms = started.elapsed().as_millis() as u64,
            "planner validated stage plan"
        );
        Ok(stages)
    }

    /// Runs the full L1-L5 in-memory planning pipeline.
    pub fn plan(
        snapshots: &Snapshots,
        fragments: &[PlanFragment],
        index_delta: &IndexDelta,
        registry: &TrustedRegistry,
        slicer: &dyn StageSlicer,
    ) -> Result<(FullGraph, Vec<StagePlan>), CoreError> {
        let graph = Self::merge_fragments(snapshots, fragments, index_delta)?;
        let raw_stages = slicer.slice(&graph);
        let stages = Self::validate_and_build(&graph, raw_stages, registry)?;
        Ok((graph, stages))
    }
}
