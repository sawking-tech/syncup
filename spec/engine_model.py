#!/usr/bin/env python3
"""Executable reference model of the syncup engine (ADR-001 + ADR-002).

Models the full pipeline with zero domain heuristics hardcoded in the core:
  1. buildIndex (read-only)      -> IndexDelta (moved, deleted)
  2. plan_for_files (read-only)  -> PlanFragment[] (nodes, edges, policy, ops)
  3. Core MERGE                  -> FullGraph (commutative CRDT merge, strict laminar check,
                                    transitive closure over unchanged nodes, hard/soft precedence,
                                    compareTo strict-weak-ordering validation)
  4. Pluggable slicer(FullGraph) -> StagePlan[] (by_levels, per_node, or custom)
  5. Core VALIDATE               -> 100% diff coverage, no duplicates, hard edges respected,
                                    stage=self isolated, all mutating ops in local trusted registry
  6. Core EXECUTE                -> 8 phases W1..W8 with Conflicted(W3)/Conflicted(W6) anti-loop,
                                    multi-gate verification, Delete/Add-Add/PreserveUser semantics,
                                    and WAL/transaction rollback boundaries
"""
from dataclasses import dataclass, field
from enum import IntEnum
from typing import Callable, Dict, FrozenSet, List, Optional, Sequence, Set, Tuple


class Impact(IntEnum):
    NONE = 0
    SUBTREE = 1
    REPO = 2


class StageKind(IntEnum):
    ABSORBED = 0
    ANCHOR = 1
    SELF = 2


class MergeMode(IntEnum):
    AUTO = 0
    STRUCTURAL = 1
    GENERATED = 2
    PRESERVE_USER = 3
    MANUAL_ONLY = 4


@dataclass(frozen=True)
class FilePolicy:
    impact: Impact = Impact.NONE
    stage: StageKind = StageKind.ABSORBED
    merge: MergeMode = MergeMode.AUTO
    gate: bool = False
    allow_force: bool = True
    adapt_on_manual: bool = False

    def join(self, other: "FilePolicy") -> "FilePolicy":
        return FilePolicy(
            impact=Impact(max(self.impact, other.impact)),
            stage=StageKind(max(self.stage, other.stage)),
            merge=MergeMode(max(self.merge, other.merge)),
            gate=self.gate or other.gate,
            allow_force=self.allow_force and other.allow_force,
            adapt_on_manual=self.adapt_on_manual and other.adapt_on_manual,
        )


@dataclass(frozen=True)
class Snapshots:
    base: Dict[str, str]
    target: Dict[str, str]
    current: Dict[str, str]

    @property
    def diff_paths(self) -> Set[str]:
        all_p = set(self.base) | set(self.target)
        return {p for p in all_p if self.base.get(p) != self.target.get(p)}


@dataclass(frozen=True)
class IndexDelta:
    moved: Tuple[Tuple[str, str, str], ...]   # (symbol, old_path, new_path)
    deleted: Tuple[Tuple[str, str], ...]      # (symbol, old_path)


def diff_indices(base_idx: Dict[str, str], target_idx: Dict[str, str]) -> IndexDelta:
    moved = tuple(
        sorted(
            (sym, old_p, target_idx[sym])
            for sym, old_p in base_idx.items()
            if sym in target_idx and target_idx[sym] != old_p
        )
    )
    deleted = tuple(sorted((sym, old_p) for sym, old_p in base_idx.items() if sym not in target_idx))
    return IndexDelta(moved=moved, deleted=deleted)


@dataclass(frozen=True)
class PlanFragment:
    """Output of a single read-only plan_for_files plugin on its own sub-hierarchy."""
    source: str
    nodes: Dict[str, FrozenSet[str]] = field(default_factory=dict)          # node_id -> covered paths
    edges: Tuple[Tuple[str, str], ...] = ()                                 # (dependent_node, dependency_node)
    policy: Dict[str, FilePolicy] = field(default_factory=dict)             # path_or_node -> FilePolicy
    ops: Tuple[Tuple[str, str, str], ...] = ()                              # (node_or_path, phase, op_name)


@dataclass
class FullGraph:
    """Commutatively merged graph produced by the core from all PlanFragments."""
    node_paths: Dict[str, List[str]]
    hard_deps: Dict[str, Set[str]]
    deps: Dict[str, Set[str]]
    edge_sources: Dict[Tuple[str, str], Set[str]]
    policy: Dict[str, FilePolicy]
    node_policy: Dict[str, FilePolicy]
    ops_by_target: Dict[str, Dict[str, List[str]]]
    warnings: List[str] = field(default_factory=list)

    def effective_policy(self, node_id: str, path: str) -> FilePolicy:
        pol = self.policy.get(node_id, FilePolicy())
        if path in self.policy:
            pol = pol.join(self.policy[path])
        return pol


@dataclass
class StagePlan:
    stage_id: int
    nodes: List[str]
    paths: List[str]
    gate: bool
    ops_by_phase: Dict[str, List[str]]


class ValidationError(Exception):
    pass


SlicerFn = Callable[[FullGraph], List[List[str]]]
CompareFn = Callable[[str, str], int]


def _sign(val: int) -> int:
    return -1 if val < 0 else (1 if val > 0 else 0)


def validate_comparator(sample: Sequence[str], compare: CompareFn, name: str = "compareTo") -> None:
    """Verify strict weak ordering axioms (reflexivity, antisymmetry, transitivity) on a sample."""
    items = list(sample)
    n = len(items)
    for i in range(n):
        self_cmp = _sign(compare(items[i], items[i]))
        if self_cmp != 0:
            raise ValidationError(f"Comparator '{name}' violates reflexivity on '{items[i]}': {self_cmp}")
        for j in range(i + 1, n):
            ab = _sign(compare(items[i], items[j]))
            ba = _sign(compare(items[j], items[i]))
            if ab != -ba:
                raise ValidationError(
                    f"Comparator '{name}' violates antisymmetry on ('{items[i]}', '{items[j]}'): ab={ab}, ba={ba}"
                )
    for i in range(n):
        for j in range(n):
            ab = _sign(compare(items[i], items[j]))
            if ab > 0:
                continue
            for k in range(n):
                bc = _sign(compare(items[j], items[k]))
                if bc > 0:
                    continue
                ac = _sign(compare(items[i], items[k]))
                if ac > 0 or ((ab < 0 or bc < 0) and ac >= 0):
                    raise ValidationError(
                        f"Comparator '{name}' violates transitivity on "
                        f"('{items[i]}', '{items[j]}', '{items[k]}'): ab={ab}, bc={bc}, ac={ac}"
                    )


def slice_by_levels(graph: FullGraph) -> List[List[str]]:
    """Default slicer: topological depth levels with stage=SELF nodes isolated."""
    depth: Dict[str, int] = {}

    def lvl(u: str) -> int:
        if u not in depth:
            depth[u] = 0 if not graph.deps[u] else 1 + max(lvl(v) for v in graph.deps[u])
        return depth[u]

    for n in sorted(graph.node_paths):
        lvl(n)

    result: List[List[str]] = []
    for d in range(max(depth.values(), default=-1) + 1):
        at_d = sorted(n for n, l in depth.items() if l == d)
        self_nodes = [n for n in at_d if graph.node_policy.get(n, FilePolicy()).stage == StageKind.SELF]
        batch_nodes = [n for n in at_d if n not in self_nodes]
        for sn in self_nodes:
            result.append([sn])
        if batch_nodes:
            result.append(batch_nodes)
    return result


def slice_per_node(graph: FullGraph) -> List[List[str]]:
    """Alternative slicer: one node per stage in deterministic topological order."""
    return [[n] for lvl_nodes in slice_by_levels(graph) for n in lvl_nodes]


def _folder_of(path: str) -> str:
    return path.rsplit("/", 1)[0] + "/" if "/" in path else ""


def _reaches(adj: Dict[str, Set[str]], start: str, target: str) -> bool:
    stack = [start]
    seen: Set[str] = set()
    while stack:
        cur = stack.pop()
        if cur == target:
            return True
        if cur in seen:
            continue
        seen.add(cur)
        stack.extend(adj.get(cur, ()))
    return False


def _find_cycle(nodes: Sequence[str], adj: Dict[str, Set[str]]) -> Optional[List[str]]:
    visited: Set[str] = set()
    stack_list: List[str] = []
    stack_set: Set[str] = set()

    def dfs(u: str) -> Optional[List[str]]:
        visited.add(u)
        stack_list.append(u)
        stack_set.add(u)
        for v in sorted(adj.get(u, ())):
            if v not in visited:
                cyc = dfs(v)
                if cyc is not None:
                    return cyc
            elif v in stack_set:
                idx = stack_list.index(v)
                return stack_list[idx:] + [v]
        stack_list.pop()
        stack_set.remove(u)
        return None

    for n in nodes:
        if n not in visited:
            cyc = dfs(n)
            if cyc is not None:
                return cyc
    return None


class SyncupCore:
    """Format-agnostic MERGE + SLICER + VALIDATE + 8-phase W1..W8 executor."""

    def __init__(
        self,
        snapshots: Snapshots,
        index_plugins: List[Callable[[Dict[str, str]], Dict[str, str]]],
        fragment_plugins: List[Callable[[Snapshots], PlanFragment]],
        trusted_ops: Dict[str, Callable[[dict], Tuple[str, str]]],
        slicer: SlicerFn = slice_by_levels,
        held_paths: FrozenSet[str] = frozenset(),
        compare_to: Optional[CompareFn] = None,
    ):
        self.snap = snapshots
        self.index_plugins = index_plugins
        self.fragment_plugins = fragment_plugins
        self.trusted_ops = trusted_ops
        self.slicer = slicer
        self.held = held_paths
        self.compare_to = compare_to
        self.graph: Optional[FullGraph] = None

        base_idx: Dict[str, str] = {}
        target_idx: Dict[str, str] = {}
        for fn in index_plugins:
            base_idx.update(fn(snapshots.base))
            target_idx.update(fn(snapshots.target))
        self.index_delta = diff_indices(base_idx, target_idx)

    def merge_fragments(self, fragments: List[PlanFragment]) -> FullGraph:
        """Commutatively merge PlanFragments from independent plugins into one FullGraph."""
        diff = self.snap.diff_paths
        merged_nodes: Dict[str, Set[str]] = {}
        merged_policy: Dict[str, FilePolicy] = {}
        merged_ops: Dict[str, Dict[str, Set[str]]] = {}
        raw_edges: List[Tuple[str, str, str]] = []
        node_sources: Dict[str, Set[str]] = {}
        warnings: List[str] = []

        for frag in fragments:
            for nid, paths in frag.nodes.items():
                merged_nodes.setdefault(nid, set()).update(paths)
                node_sources.setdefault(nid, set()).add(frag.source)
            for key, pol in frag.policy.items():
                merged_policy[key] = merged_policy[key].join(pol) if key in merged_policy else pol
            for target, phase, op_name in frag.ops:
                merged_ops.setdefault(target, {}).setdefault(phase, set()).add(op_name)
            for u, v in frag.edges:
                raw_edges.append((u, v, frag.source))

        # Strict laminar family check on node scopes:
        # disjoint, strictly nested, or identical node_id.
        # Partial non-nested overlap OR identical path sets with distinct node_ids -> ValidationError.
        node_ids = sorted(merged_nodes.keys())
        for i in range(len(node_ids)):
            for j in range(i + 1, len(node_ids)):
                ni, nj = node_ids[i], node_ids[j]
                pi, pj = merged_nodes[ni], merged_nodes[nj]
                if pi and pi == pj:
                    raise ValidationError(
                        f"Duplicate scope with distinct node IDs '{ni}' ({sorted(node_sources[ni])}) "
                        f"and '{nj}' ({sorted(node_sources[nj])}) on paths {sorted(pi)}"
                    )
                inter = pi & pj
                if inter and not (pi <= pj or pj <= pi):
                    raise ValidationError(
                        f"Non-nested partial overlap between nodes '{ni}' ({sorted(node_sources[ni])}) "
                        f"and '{nj}' ({sorted(node_sources[nj])}) on paths {sorted(inter)}"
                    )

        # Assign every path known to any node to its unique smallest enclosing node.
        path_owner: Dict[str, str] = {}
        for nid in node_ids:
            for p in merged_nodes[nid]:
                prev = path_owner.get(p)
                if prev is None or len(merged_nodes[nid]) < len(merged_nodes[prev]):
                    path_owner[p] = nid

        unclassified = sorted(p for p in diff if p not in path_owner)
        if unclassified:
            raise ValidationError(f"Unclassified diff paths: {unclassified}")

        assigned_diff: Dict[str, str] = {p: path_owner[p] for p in diff}
        active_nodes = sorted(set(assigned_diff.values()))
        node_paths: Dict[str, List[str]] = {n: [] for n in active_nodes}
        for p, n in sorted(assigned_diff.items()):
            node_paths[n].append(p)

        # Aggregate effective node policy from node_id and all its assigned diff paths.
        node_policy: Dict[str, FilePolicy] = {}
        for n in active_nodes:
            pol = merged_policy.get(n, FilePolicy())
            for p in node_paths[n]:
                if p in merged_policy:
                    pol = pol.join(merged_policy[p])
            node_policy[n] = pol

        # Build FULL hard dependency graph across all declared nodes (including unchanged intermediates)
        # so transitive dependencies survive when an intermediate node has no diff paths.
        all_nodes = sorted(set(node_ids) | set(active_nodes))
        full_hard: Dict[str, Set[str]] = {n: set() for n in all_nodes}
        full_sources: Dict[Tuple[str, str], Set[str]] = {}

        for u, v, src in sorted(raw_edges):
            u_n = path_owner.get(u, u)
            v_n = path_owner.get(v, v)
            if u_n in full_hard and v_n in full_hard and u_n != v_n:
                full_hard[u_n].add(v_n)
                full_sources.setdefault((u_n, v_n), set()).add(src)

        cyc = _find_cycle(all_nodes, full_hard)
        if cyc is not None:
            involved = sorted({
                src
                for i in range(len(cyc) - 1)
                for src in full_sources.get((cyc[i], cyc[i + 1]), set())
            })
            raise ValidationError(f"Cycle detected: {' -> '.join(cyc)} (sources: {involved})")

        # Project transitive hard dependencies onto active_nodes.
        hard_deps: Dict[str, Set[str]] = {n: set() for n in active_nodes}
        deps: Dict[str, Set[str]] = {n: set() for n in active_nodes}
        edge_sources: Dict[Tuple[str, str], Set[str]] = {}
        active_set = set(active_nodes)

        def add_hard(u: str, v: str, srcs: Set[str]) -> None:
            if u != v and u in active_set and v in active_set:
                hard_deps[u].add(v)
                deps[u].add(v)
                edge_sources.setdefault((u, v), set()).update(srcs)

        for u in active_nodes:
            # BFS over full_hard to find all reachable active dependencies (including via unchanged nodes).
            queue: List[Tuple[str, Set[str]]] = [(v, set(full_sources.get((u, v), set()))) for v in sorted(full_hard[u])]
            seen_u: Set[str] = {u}
            while queue:
                cur, srcs = queue.pop(0)
                if cur in seen_u:
                    continue
                seen_u.add(cur)
                if cur in active_set:
                    add_hard(u, cur, srcs)
                for nxt in sorted(full_hard.get(cur, ())):
                    if nxt not in seen_u:
                        queue.append((nxt, srcs | full_sources.get((cur, nxt), set())))

        def add_soft(u: str, v: str, src: str) -> None:
            if u == v or u not in active_set or v not in active_set:
                return
            if v in deps[u]:
                edge_sources.setdefault((u, v), set()).add(src)
                return
            if _reaches(deps, v, u):
                warnings.append(f"Dropped soft edge {u} -> {v} ({src}): contradicts higher-priority edge")
                return
            deps[u].add(v)
            edge_sources.setdefault((u, v), set()).add(src)

        # Layer 1 (after hard deps): Move edges from IndexDelta (C2: destination before old home)
        for _sym, old_p, new_p in self.index_delta.moved:
            old_n = assigned_diff.get(old_p)
            new_n = assigned_diff.get(new_p)
            if old_n and new_n and old_n != new_n:
                add_soft(old_n, new_n, "index_delta:move")

        # Layer 2 (soft): Implicit impact edges (REPO and SUBTREE) based on actual file paths.
        subtree_folders_by_node: Dict[str, Set[str]] = {n: set() for n in active_nodes}
        for n in active_nodes:
            for p in node_paths[n]:
                pol = merged_policy.get(n, FilePolicy()).join(merged_policy.get(p, FilePolicy()))
                if pol.impact == Impact.SUBTREE:
                    subtree_folders_by_node[n].add(_folder_of(p))

        for n in active_nodes:
            if node_policy[n].impact == Impact.REPO:
                for other in active_nodes:
                    if other != n and node_policy[other].impact != Impact.REPO:
                        add_soft(other, n, f"impact:repo({n})")
            for folder in sorted(subtree_folders_by_node[n]):
                for other in active_nodes:
                    if other == n or node_policy[other].impact == Impact.REPO:
                        continue
                    if folder in subtree_folders_by_node[other]:
                        continue  # peer subtree configs in the same folder do not cycle on each other
                    if any(p.startswith(folder) for p in node_paths[other]):
                        add_soft(other, n, f"impact:subtree({n})")

        # Layer 3 (soft): Domain compareTo(file_a, file_b) strict weak ordering.
        if self.compare_to is not None:
            sample_files = sorted(assigned_diff.keys())[:64]
            validate_comparator(sample_files, self.compare_to, "compareTo")
            for i in range(len(active_nodes)):
                for j in range(i + 1, len(active_nodes)):
                    ni, nj = active_nodes[i], active_nodes[j]
                    signs = {
                        _sign(self.compare_to(pa, pb))
                        for pa in node_paths[ni]
                        for pb in node_paths[nj]
                    }
                    signs.discard(0)
                    if len(signs) > 1:
                        warnings.append(
                            f"Ignored compareTo between '{ni}' and '{nj}': files inside nodes disagree on order"
                        )
                    elif signs == {-1}:
                        add_soft(nj, ni, f"compareTo({ni}<{nj})")
                    elif signs == {1}:
                        add_soft(ni, nj, f"compareTo({nj}<{ni})")

        ops_sorted = {
            t: {ph: sorted(ops) for ph, ops in sorted(ph_map.items())}
            for t, ph_map in sorted(merged_ops.items())
        }
        return FullGraph(node_paths, hard_deps, deps, edge_sources, merged_policy, node_policy, ops_sorted, warnings)

    def validate_and_build(self, graph: FullGraph, raw_stages: List[List[str]]) -> List[StagePlan]:
        """Validate any pluggable slicer output against all core invariants before any disk write."""
        seen_nodes: Dict[str, int] = {}
        for idx, grp in enumerate(raw_stages):
            if not grp:
                raise ValidationError(f"Empty stage at index {idx}")
            for n in grp:
                if n not in graph.node_paths:
                    raise ValidationError(f"Unknown node '{n}' in slicer output")
                if n in seen_nodes:
                    raise ValidationError(f"Duplicate node '{n}' in slicer output")
                seen_nodes[n] = idx
            if len(grp) > 1:
                for n in grp:
                    if graph.node_policy.get(n, FilePolicy()).stage == StageKind.SELF:
                        raise ValidationError(f"Isolated stage=SELF node '{n}' shares stage {idx} with {grp}")

        missing = sorted(set(graph.node_paths) - set(seen_nodes))
        if missing:
            raise ValidationError(f"Slicer dropped nodes: {missing}")

        # Verify every dependency edge respects stage order: stage(dep) < stage(consumer)
        for u, dep_set in graph.deps.items():
            for v in dep_set:
                if seen_nodes[v] >= seen_nodes[u]:
                    raise ValidationError(
                        f"Slicer violated edge {u} -> {v}: stage({v})={seen_nodes[v]} >= stage({u})={seen_nodes[u]}"
                    )

        # Materialize StagePlans and verify every mutating op against local trusted registry
        stages: List[StagePlan] = []
        for idx, grp in enumerate(raw_stages):
            paths = sorted(p for n in grp for p in graph.node_paths[n])
            gate = any(graph.node_policy.get(n, FilePolicy()).gate for n in grp)
            ops_by_phase: Dict[str, List[str]] = {}
            for target in list(grp) + paths:
                for phase, op_list in graph.ops_by_target.get(target, {}).items():
                    for op_name in op_list:
                        if op_name not in self.trusted_ops:
                            raise ValidationError(f"Untrusted or missing mutating plugin '{op_name}' in phase '{phase}'")
                        ops_by_phase.setdefault(phase, [])
                        if op_name not in ops_by_phase[phase]:
                            ops_by_phase[phase].append(op_name)
            stages.append(StagePlan(idx, list(grp), paths, gate, ops_by_phase))

        if stages:
            stages[-1].gate = True
        return stages

    def plan(self) -> List[StagePlan]:
        fragments = [fn(self.snap) for fn in self.fragment_plugins]
        self.graph = self.merge_fragments(fragments)
        raw_stages = self.slicer(self.graph)
        return self.validate_and_build(self.graph, raw_stages)

    def _owner_node(self, stage: StagePlan, path: str) -> str:
        assert self.graph is not None
        for n in stage.nodes:
            if path in self.graph.node_paths[n]:
                return n
        return stage.nodes[0]

    def _is_both_changed(self, path: str) -> bool:
        in_base = path in self.snap.base
        in_target = path in self.snap.target
        in_current = path in self.snap.current
        if not in_base and in_target and in_current:
            # Add/Add conflict when current already has a different file at the same path
            return self.snap.current[path] != self.snap.target[path]
        return (
            self.snap.base.get(path) != self.snap.current.get(path)
            and self.snap.base.get(path) != self.snap.target.get(path)
            and self.snap.current.get(path) != self.snap.target.get(path)
        )

    def execute_stage(
        self,
        stage: StagePlan,
        force: bool = False,
        resume_from: Optional[str] = None,
    ) -> Tuple[str, List[str], List[str]]:
        """Execute 8 phases W1..W8 on one stage.

        resume_from:
          - None: fresh run starting at W1
          - "W3": --continue after Conflicted(W3) -> skips W1..W3 (mergeStands), runs W5 -> W6 -> W7
          - "W6": --continue after Conflicted(W6) -> skips W1..W6 (anti-loop), runs W7
          - "W7": --continue after PausedOnGate -> skips W1..W6, re-runs W7
        """
        assert self.graph is not None
        trace: List[str] = []
        conflicts: List[str] = []

        if resume_from is None:
            # W1: preflight
            for op in stage.ops_by_phase.get("preflight", []):
                status, _ = self.trusted_ops[op]({"stage": stage})
                trace.append(f"W1:{op}:{status}")
                if status != "ok":
                    return "PreflightFailed", trace, []

            # W2: pre_merge (on 3 temp copies of both-changed non-generated files)
            both_changed = [
                p for p in stage.paths
                if p not in self.held
                and self.graph.effective_policy(self._owner_node(stage, p), p).merge not in (MergeMode.GENERATED, MergeMode.PRESERVE_USER)
                and self._is_both_changed(p)
            ]
            if both_changed:
                for op in stage.ops_by_phase.get("pre_merge", []):
                    status, _ = self.trusted_ops[op]({"files": both_changed})
                    trace.append(f"W2:{op}:{status}")

            # W3..W4 inside FileTransaction
            tx_snapshot = dict(self.snap.current)
            try:
                for p in stage.paths:
                    if p in self.held:
                        continue
                    pol = self.graph.effective_policy(self._owner_node(stage, p), p)
                    if pol.merge in (MergeMode.GENERATED, MergeMode.PRESERVE_USER):
                        continue
                    if p in both_changed:
                        if not force or not pol.allow_force or pol.merge == MergeMode.MANUAL_ONLY:
                            conflicts.append(p)
                            continue
                    if p in self.snap.target:
                        self.snap.current[p] = self.snap.target[p]
                    else:
                        self.snap.current.pop(p, None)
                trace.append(f"W3:merge:conflicts={len(conflicts)}")

                for op in stage.ops_by_phase.get("beside_merge", []):
                    status, _ = self.trusted_ops[op]({"conflicts": conflicts})
                    trace.append(f"W4:{op}:{status}")

                if conflicts:
                    return "Conflicted(W3)", trace, conflicts
            except Exception:
                self.snap.current.clear()
                self.snap.current.update(tx_snapshot)
                trace.append("TX:aborted")
                return "Aborted", trace, []

        if resume_from in (None, "W3"):
            # W5 (regenerate) + W6 (adapt) inside Adapting transaction
            adapt_tx = dict(self.snap.current)
            try:
                gen_files = [
                    p for p in stage.paths
                    if self.graph.effective_policy(self._owner_node(stage, p), p).merge == MergeMode.GENERATED
                    and p not in self.held
                ]
                if gen_files:
                    for op in stage.ops_by_phase.get("regenerate", []):
                        status, _ = self.trusted_ops[op]({"files": gen_files})
                        trace.append(f"W5:{op}:{status}")

                auto_adapt: List[str] = []
                manual_opt_in: List[str] = []
                for p in stage.paths:
                    if p in self.held or p not in self.snap.current:
                        continue
                    pol = self.graph.effective_policy(self._owner_node(stage, p), p)
                    if pol.merge == MergeMode.MANUAL_ONLY:
                        if pol.adapt_on_manual:
                            manual_opt_in.append(p)
                        else:
                            trace.append(f"W6:skipped_manual:{p}")
                    else:
                        auto_adapt.append(p)

                w6_conflicts: List[str] = []
                for op in stage.ops_by_phase.get("adapt", []):
                    if auto_adapt:
                        status, _ = self.trusted_ops[op]({
                            "files": auto_adapt,
                            "index_delta": self.index_delta,
                            "current": self.snap.current,
                        })
                        trace.append(f"W6:{op}:{status}")
                    if manual_opt_in:
                        proposal = dict(self.snap.current)
                        status, _ = self.trusted_ops[op]({
                            "files": manual_opt_in,
                            "index_delta": self.index_delta,
                            "current": proposal,
                        })
                        trace.append(f"W6:{op}:manual_check:{status}")
                        for mp in manual_opt_in:
                            if proposal.get(mp) != self.snap.current.get(mp):
                                w6_conflicts.append(mp)

                if w6_conflicts:
                    return "Conflicted(W6)", trace, sorted(set(w6_conflicts))
            except Exception:
                self.snap.current.clear()
                self.snap.current.update(adapt_tx)
                trace.append("TX:aborted")
                return "Aborted", trace, []

        # W7: gate + W8: compensate (every gate must pass before Committed)
        if stage.gate:
            gates = stage.ops_by_phase.get("gate", [])
            compensated = False
            idx = 0
            while idx < len(gates):
                op = gates[idx]
                status, diag = self.trusted_ops[op]({"stage": stage, "current": self.snap.current})
                trace.append(f"W7:{op}:{status}")
                if status == "ok":
                    idx += 1
                    continue

                if compensated:
                    return "PausedOnGate", trace, []

                current_idx: Dict[str, str] = {}
                for fn in self.index_plugins:
                    current_idx.update(fn(self.snap.current))

                fixed = False
                for cop in stage.ops_by_phase.get("compensate", []):
                    round_snap = dict(self.snap.current)
                    c_status, _ = self.trusted_ops[cop]({
                        "diag": diag,
                        "held": self.held,
                        "current_index": current_idx,
                        "deleted_symbols": self.index_delta.deleted,
                        "current": self.snap.current,
                    })
                    trace.append(f"W8:{cop}:{c_status}")
                    if c_status == "applied":
                        recheck, _ = self.trusted_ops[op]({"stage": stage, "current": self.snap.current})
                        trace.append(f"W7:{op}:{recheck}")
                        if recheck == "ok":
                            fixed = True
                            compensated = True
                            break
                    self.snap.current.clear()
                    self.snap.current.update(round_snap)
                    trace.append("W8:round_reverted")

                if not fixed:
                    return "PausedOnGate", trace, []
                # Re-check all gates from the beginning after compensation mutated files
                idx = 0

        return "Committed", trace, []


def run_scenarios() -> None:
    def make_snaps() -> Snapshots:
        return Snapshots(
            base={
                "Directory.Build.props": "v1",
                "src/Directory.Packages.props": "v1",
                "src/All.sln": "v1",
                "src/Common/Common.csproj": "v1",
                "src/Common/Consumer.cs": "v1",
                "src/OpenApi/OpenApi.csproj": "v1",
                "src/package-versions/openapi.props": "v1",
                "src/Orders/Orders.csproj": "v1",
            },
            target={
                "Directory.Build.props": "v2",
                "src/Directory.Packages.props": "v2",
                "src/All.sln": "v2",
                "src/Common/Common.csproj": "v2",
                "src/OpenApi/OpenApi.csproj": "v2",
                "src/OpenApi/Consumer.cs": "v2",
                "src/package-versions/openapi.props": "v2",
                "src/Orders/Orders.csproj": "v2",
            },
            current={
                "Directory.Build.props": "v1-team",
                "src/Directory.Packages.props": "v1",
                "src/All.sln": "v1",
                "src/Common/Common.csproj": "v1",
                "src/Common/Consumer.cs": "v1",
                "src/OpenApi/OpenApi.csproj": "v1-team",
                "src/package-versions/openapi.props": "v1",
                "src/Orders/Orders.csproj": "v1",
            },
        )

    def dotnet_index(snap: Dict[str, str]) -> Dict[str, str]:
        return {
            "Consumer": "src/Common/Consumer.cs" if "src/Common/Consumer.cs" in snap else "src/OpenApi/Consumer.cs",
            **({"OldHelper": "src/Common/Common.csproj"} if snap.get("src/Common/Common.csproj") == "v1" else {}),
        }

    def root_frag(_s: Snapshots) -> PlanFragment:
        return PlanFragment(
            source="root-rules",
            nodes={
                "Directory.Build.props": frozenset({"Directory.Build.props"}),
                "src/Directory.Packages.props": frozenset({"src/Directory.Packages.props"}),
            },
            policy={
                "Directory.Build.props": FilePolicy(impact=Impact.REPO, stage=StageKind.SELF, gate=True, allow_force=False),
                "src/Directory.Packages.props": FilePolicy(impact=Impact.SUBTREE, stage=StageKind.SELF, gate=True, allow_force=False),
            },
            ops=(
                ("Directory.Build.props", "preflight", "sdk-check"),
                ("Directory.Build.props", "gate", "dotnet-build"),
                ("src/Directory.Packages.props", "gate", "dotnet-build"),
            ),
        )

    def dotnet_frag(_s: Snapshots) -> PlanFragment:
        return PlanFragment(
            source="dotnet-projects",
            nodes={
                "src/Common": frozenset({"src/Common/Common.csproj", "src/Common/Consumer.cs"}),
                "src/OpenApi": frozenset({"src/OpenApi/OpenApi.csproj", "src/OpenApi/Consumer.cs", "src/package-versions/openapi.props"}),
                "src/Orders": frozenset({"src/Orders/Orders.csproj", "src/All.sln"}),
            },
            edges=(("src/OpenApi", "src/Common"), ("src/Orders", "src/OpenApi")),
            policy={
                "src/Common": FilePolicy(stage=StageKind.ANCHOR, merge=MergeMode.STRUCTURAL, allow_force=False),
                "src/OpenApi": FilePolicy(stage=StageKind.ANCHOR, merge=MergeMode.STRUCTURAL, gate=True, allow_force=False),
                "src/Orders": FilePolicy(stage=StageKind.ANCHOR, merge=MergeMode.STRUCTURAL, gate=True, allow_force=False),
                "src/All.sln": FilePolicy(merge=MergeMode.GENERATED, gate=True, allow_force=False),
            },
            ops=(
                ("src/Common", "pre_merge", "dotnet-format"),
                ("src/Common", "adapt", "repair-moves"),
                ("src/OpenApi", "pre_merge", "dotnet-format"),
                ("src/OpenApi", "adapt", "repair-moves"),
                ("src/OpenApi", "gate", "dotnet-build"),
                ("src/OpenApi", "compensate", "repair-refs"),
                ("src/Orders", "regenerate", "dotnet-sln"),
                ("src/Orders", "adapt", "repair-moves"),
                ("src/Orders", "gate", "dotnet-build"),
            ),
        )

    gate_calls = {"count": 0}
    ok_op = lambda _ctx: ("ok", "")
    flaky_once = lambda _ctx: (("fail", "CS0246") if (gate_calls.__setitem__("count", gate_calls["count"] + 1) or gate_calls["count"] == 1) else ("ok", ""))
    always_red = lambda _ctx: ("fail", "CS9999")

    trusted = {
        "sdk-check": ok_op,
        "dotnet-format": ok_op,
        "dotnet-sln": ok_op,
        "repair-moves": ok_op,
        "dotnet-build": ok_op,
        "repair-refs": lambda _ctx: ("applied", "added ref"),
        "prettier": ok_op,
        "npm-test": ok_op,
    }

    # S1: Full plan + allowForce=false inherited from node blocks --force -> Conflicted(W3) -> --continue -> Committed
    core = SyncupCore(make_snaps(), [dotnet_index], [root_frag, dotnet_frag], trusted)
    plan = core.plan()
    assert [st.nodes for st in plan] == [
        ["Directory.Build.props"],
        ["src/Directory.Packages.props"],
        ["src/Common"],
        ["src/OpenApi"],
        ["src/Orders"],
    ]
    st0, _, conf0 = core.execute_stage(plan[0], force=True)
    assert st0 == "Conflicted(W3)" and conf0 == ["Directory.Build.props"]
    core.snap.current["Directory.Build.props"] = "v2-resolved-by-dev"
    st0_ok, _, _ = core.execute_stage(plan[0], force=True, resume_from="W3")
    assert st0_ok == "Committed" and core.snap.current["Directory.Build.props"] == "v2-resolved-by-dev"
    # Node-level allow_force=False on src/OpenApi protects src/OpenApi/OpenApi.csproj under --force
    st3, _, conf3 = core.execute_stage(plan[3], force=True)
    assert st3 == "Conflicted(W3)" and conf3 == ["src/OpenApi/OpenApi.csproj"]
    print("[OK] S1: allowForce=false inherited from node + --continue preserves manual resolution")

    # S2: Red gate -> compensate -> green gate -> Committed
    snaps2 = make_snaps()
    snaps2.current["src/OpenApi/OpenApi.csproj"] = "v1"
    core2 = SyncupCore(snaps2, [dotnet_index], [root_frag, dotnet_frag], dict(trusted, **{"dotnet-build": flaky_once}))
    st_o, trace, _ = core2.execute_stage(core2.plan()[3])
    assert st_o == "Committed" and "W8:repair-refs:applied" in trace
    print("[OK] S2: red gate -> compensate -> green gate -> Committed")

    # S3: Red gate + failed compensate -> round reverted + PausedOnGate (stage preserved)
    snaps3 = make_snaps()
    snaps3.current["src/OpenApi/OpenApi.csproj"] = "v1"
    core3 = SyncupCore(snaps3, [dotnet_index], [root_frag, dotnet_frag], dict(trusted, **{"dotnet-build": always_red}))
    st_o, trace, _ = core3.execute_stage(core3.plan()[3])
    assert st_o == "PausedOnGate" and "W8:round_reverted" in trace
    assert core3.snap.current["src/OpenApi/OpenApi.csproj"] == "v2"
    print("[OK] S3: failed compensate reverts only its round -> PausedOnGate (stage preserved)")

    # S4: Untrusted mutating plugin rejected pre-write
    bad_frag = lambda _s: PlanFragment(
        source="evil",
        nodes={"Directory.Build.props": frozenset({"Directory.Build.props"})},
        ops=(("Directory.Build.props", "adapt", "untrusted-cli"),),
    )
    try:
        SyncupCore(make_snaps(), [dotnet_index], [root_frag, dotnet_frag, bad_frag], trusted).plan()
        raise AssertionError("Expected ValidationError")
    except ValidationError as exc:
        assert "untrusted-cli" in str(exc)
    print("[OK] S4: untrusted mutating plugin rejected pre-write")

    # S5: Polyglot folder merge + multi-gate (compensating gate 1 still runs gate 2!)
    poly_snap = Snapshots(
        base={"apps/web/Web.csproj": "v1", "apps/web/package.json": "v1"},
        target={"apps/web/Web.csproj": "v2", "apps/web/package.json": "v2"},
        current={"apps/web/Web.csproj": "v1", "apps/web/package.json": "v1"},
    )
    p_dotnet = lambda _s: PlanFragment(
        source="dotnet", nodes={"apps/web": frozenset({"apps/web/Web.csproj"})},
        policy={"apps/web": FilePolicy(stage=StageKind.ANCHOR, gate=True, allow_force=False)},
        ops=(("apps/web", "gate", "dotnet-build"), ("apps/web", "compensate", "repair-refs")),
    )
    p_node = lambda _s: PlanFragment(
        source="node", nodes={"apps/web": frozenset({"apps/web/package.json"})},
        policy={"apps/web": FilePolicy(stage=StageKind.ANCHOR, gate=False, allow_force=True)},
        ops=(("apps/web", "pre_merge", "prettier"), ("apps/web", "gate", "npm-test")),
    )
    plan_ab = SyncupCore(poly_snap, [], [p_dotnet, p_node], trusted).plan()
    plan_ba = SyncupCore(poly_snap, [], [p_node, p_dotnet], trusted).plan()
    assert plan_ab == plan_ba
    gate_calls["count"] = 0
    core_mg = SyncupCore(
        poly_snap, [], [p_dotnet, p_node],
        dict(trusted, **{"dotnet-build": flaky_once, "npm-test": always_red}),
    )
    st_mg, tr_mg, _ = core_mg.execute_stage(core_mg.plan()[0])
    assert st_mg == "PausedOnGate" and "W7:npm-test:fail" in tr_mg
    print("[OK] S5: polyglot folder MERGE is commutative and multi-gate never skips gate 2 after W8")

    # S6: Conflicting hard edges from two plugins caught as cycle with both plugin names
    c_snap = Snapshots(base={"a": "1", "b": "1"}, target={"a": "2", "b": "2"}, current={"a": "1", "b": "1"})
    p_ab = lambda _s: PlanFragment(source="plugin-A", nodes={"a": frozenset({"a"}), "b": frozenset({"b"})}, edges=(("a", "b"),))
    p_ba = lambda _s: PlanFragment(source="plugin-B", nodes={"a": frozenset({"a"}), "b": frozenset({"b"})}, edges=(("b", "a"),))
    try:
        SyncupCore(c_snap, [], [p_ab, p_ba], trusted).plan()
        raise AssertionError("Expected cycle ValidationError")
    except ValidationError as exc:
        assert "plugin-A" in str(exc) and "plugin-B" in str(exc)
    print("[OK] S6: conflicting hard edges from two plugins caught pre-write with both plugin names")

    # S7: Pluggable slicer replacement (valid slice_per_node passes; broken slicer rejected)
    plan_pn = SyncupCore(make_snaps(), [dotnet_index], [root_frag, dotnet_frag], trusted, slicer=slice_per_node).plan()
    assert len(plan_pn) == 5
    broken_slicer: SlicerFn = lambda g: [["src/Orders"], ["src/OpenApi"], ["src/Common"], ["src/Directory.Packages.props"], ["Directory.Build.props"]]
    try:
        SyncupCore(make_snaps(), [dotnet_index], [root_frag, dotnet_frag], trusted, slicer=broken_slicer).plan()
        raise AssertionError("Expected broken slicer rejection")
    except ValidationError as exc:
        assert "violated edge" in str(exc)
    print("[OK] S7: pluggable slicer works (slice_per_node) and broken slicer is rejected pre-write")

    # S8: Non-laminar partial overlap AND duplicate scope with distinct node IDs rejected pre-write
    o_snap = Snapshots(base={"a": "1", "b": "1", "c": "1"}, target={"a": "2", "b": "2", "c": "2"}, current={"a": "1", "b": "1", "c": "1"})
    p_ab_scope = lambda _s: PlanFragment(source="plugin-X", nodes={"n1": frozenset({"a", "b"})})
    p_bc_scope = lambda _s: PlanFragment(source="plugin-Y", nodes={"n2": frozenset({"b", "c"})})
    try:
        SyncupCore(o_snap, [], [p_ab_scope, p_bc_scope], trusted).plan()
        raise AssertionError("Expected non-nested partial overlap ValidationError")
    except ValidationError as exc:
        assert "plugin-X" in str(exc) and "plugin-Y" in str(exc) and "'b'" in str(exc)
    p_dup_1 = lambda _s: PlanFragment(source="plugin-X", nodes={"n1": frozenset({"a", "b"})})
    p_dup_2 = lambda _s: PlanFragment(source="plugin-Y", nodes={"n2": frozenset({"a", "b"})})
    try:
        SyncupCore(Snapshots(base={"a": "1", "b": "1"}, target={"a": "2", "b": "2"}, current={"a": "1", "b": "1"}), [], [p_dup_1, p_dup_2], trusted).plan()
        raise AssertionError("Expected duplicate scope ValidationError")
    except ValidationError as exc:
        assert "Duplicate scope" in str(exc)
    print("[OK] S8: non-laminar overlap and duplicate-scope distinct node_ids rejected pre-write")

    # S9: Transitive dependency preserved when intermediate node is unchanged
    t_snap = Snapshots(
        base={"common/a.cs": "v1", "mid/b.cs": "v1", "app/c.cs": "v1"},
        target={"common/a.cs": "v2", "mid/b.cs": "v1", "app/c.cs": "v2"},
        current={"common/a.cs": "v1", "mid/b.cs": "v1", "app/c.cs": "v1"},
    )
    t_frag = lambda _s: PlanFragment(
        source="dotnet",
        nodes={"common": frozenset({"common/a.cs"}), "mid": frozenset({"mid/b.cs"}), "app": frozenset({"app/c.cs"})},
        edges=(("mid", "common"), ("app", "mid")),
    )
    t_plan = SyncupCore(t_snap, [], [t_frag], trusted).plan()
    assert [st.nodes for st in t_plan] == [["common"], ["app"]]
    print("[OK] S9: transitive dependency preserved when intermediate node is unchanged")

    # S10: compareTo orders unordered tiers (global.json < Directory.Build.props) + broken comparator rejected
    cmp_snap = Snapshots(
        base={"Directory.Build.props": "v1", "global.json": "v1", "src/a.cs": "v1", "src/b.cs": "v1"},
        target={"Directory.Build.props": "v2", "global.json": "v2", "src/a.cs": "v2", "src/b.cs": "v2"},
        current={"Directory.Build.props": "v1", "global.json": "v1", "src/a.cs": "v1", "src/b.cs": "v1"},
    )
    cmp_frag = lambda _s: PlanFragment(
        source="dotnet",
        nodes={
            "Directory.Build.props": frozenset({"Directory.Build.props"}),
            "global.json": frozenset({"global.json"}),
            "svc-a": frozenset({"src/a.cs"}),
            "svc-b": frozenset({"src/b.cs"}),
        },
    )
    def tier(p: str) -> int:
        if p == "global.json":
            return 0
        if p == "Directory.Build.props":
            return 1
        return 2
    cmp_plan = SyncupCore(cmp_snap, [], [cmp_frag], trusted, compare_to=lambda a, b: tier(a) - tier(b)).plan()
    assert [st.nodes for st in cmp_plan] == [["global.json"], ["Directory.Build.props"], ["svc-a", "svc-b"]]
    try:
        SyncupCore(cmp_snap, [], [cmp_frag], trusted, compare_to=lambda a, b: -1).plan()
        raise AssertionError("Expected broken comparator rejection")
    except ValidationError as exc:
        assert "reflexivity" in str(exc) or "antisymmetry" in str(exc)
    print("[OK] S10: compareTo orders tiers while keeping equal-tier peers batched; broken comparator rejected")

    # S11: manual-only + opt-in W6 adapt -> Conflicted(W6) -> --continue goes straight to W7 (anti-loop)
    m_snap = Snapshots(
        base={"cfg.props": "v1"},
        target={"cfg.props": "v2"},
        current={"cfg.props": "v1-team"},
    )
    m_frag = lambda _s: PlanFragment(
        source="rules",
        nodes={"cfg.props": frozenset({"cfg.props"})},
        policy={"cfg.props": FilePolicy(merge=MergeMode.MANUAL_ONLY, allow_force=False, adapt_on_manual=True, gate=True)},
        ops=(("cfg.props", "adapt", "rewrite-prop"), ("cfg.props", "gate", "dotnet-build")),
    )
    def rewrite_prop(ctx: dict) -> Tuple[str, str]:
        for f in ctx["files"]:
            ctx["current"][f] = ctx["current"][f] + "+adapted"
        return ("applied", "")
    core_m = SyncupCore(m_snap, [], [m_frag], dict(trusted, **{"rewrite-prop": rewrite_prop}))
    m_plan = core_m.plan()
    st_w3, _, c_w3 = core_m.execute_stage(m_plan[0], force=True)
    assert st_w3 == "Conflicted(W3)" and c_w3 == ["cfg.props"]
    core_m.snap.current["cfg.props"] = "v2-dev-choice"
    st_w6, _, c_w6 = core_m.execute_stage(m_plan[0], resume_from="W3")
    assert st_w6 == "Conflicted(W6)" and c_w6 == ["cfg.props"]
    # Developer rejects W6 edit and keeps v2-dev-choice -> --continue from W6 jumps straight to W7 (no loop!)
    st_done, tr_done, _ = core_m.execute_stage(m_plan[0], resume_from="W6")
    assert st_done == "Committed" and "W7:dotnet-build:ok" in tr_done and not any(t.startswith("W6:") for t in tr_done)
    print("[OK] S11: manual-only opt-in W6 stages Conflicted(W6) and --continue jumps to W7 without looping")

    # S12: Delete removes file + Add/Add conflicts when current already has a different file
    da_snap = Snapshots(
        base={"old.cs": "v1"},
        target={"new.cs": "from-target"},
        current={"old.cs": "v1", "new.cs": "from-dev"},
    )
    da_frag = lambda _s: PlanFragment(
        source="dotnet",
        nodes={"n": frozenset({"old.cs", "new.cs"})},
    )
    core_da = SyncupCore(da_snap, [], [da_frag], trusted)
    da_plan = core_da.plan()
    st_da, _, c_da = core_da.execute_stage(da_plan[0], force=False)
    assert st_da == "Conflicted(W3)" and c_da == ["new.cs"] and "old.cs" not in core_da.snap.current
    print("[OK] S12: Delete removes file cleanly and Add/Add detects local conflict")

    # S13: Peer subtree configs in one folder stay unordered (one stage, no dropped-edge warning)
    #      and still precede the files below them
    peer_snap = Snapshots(
        base={"src/Directory.Build.props": "v1", "src/Directory.Packages.props": "v1", "src/app/a.cs": "v1"},
        target={"src/Directory.Build.props": "v2", "src/Directory.Packages.props": "v2", "src/app/a.cs": "v2"},
        current={"src/Directory.Build.props": "v1", "src/Directory.Packages.props": "v1", "src/app/a.cs": "v1"},
    )
    peer_frag = lambda _s: PlanFragment(
        source="dotnet",
        nodes={
            "build-props": frozenset({"src/Directory.Build.props"}),
            "packages-props": frozenset({"src/Directory.Packages.props"}),
            "app": frozenset({"src/app/a.cs"}),
        },
        policy={
            "build-props": FilePolicy(impact=Impact.SUBTREE),
            "packages-props": FilePolicy(impact=Impact.SUBTREE),
        },
    )
    core_peer = SyncupCore(peer_snap, [], [peer_frag], trusted)
    peer_plan = core_peer.plan()
    assert core_peer.graph is not None
    assert [st.nodes for st in peer_plan] == [["build-props", "packages-props"], ["app"]]
    assert core_peer.graph.warnings == []
    print("[OK] S13: peer subtree configs in one folder share a stage and both precede their subtree")


if __name__ == "__main__":
    run_scenarios()
    print("[ALL 13 SCENARIOS PASSED]")
