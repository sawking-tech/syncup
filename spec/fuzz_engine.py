#!/usr/bin/env python3
"""Property-based fuzzer for the syncup engine model (spec/engine_model.py).

Generates hundreds of random DAGs, polyglot PlanFragments, impact policies (including
peer subtree configs in the same folder and at root), unchanged intermediate nodes,
compareTo tier functions, conflicts, and multi-gate failures, verifying universal
invariants on every run.
"""
import random
from typing import Dict, FrozenSet, List, Set, Tuple

from engine_model import (
    FilePolicy,
    Impact,
    MergeMode,
    PlanFragment,
    Snapshots,
    StageKind,
    SyncupCore,
    ValidationError,
    _reaches,
    slice_by_levels,
)


def _longest_chain_len(nodes: List[str], deps: Dict[str, Set[str]]) -> int:
    memo: Dict[str, int] = {}

    def depth(u: str) -> int:
        if u not in memo:
            memo[u] = 1 if not deps[u] else 1 + max(depth(v) for v in deps[u])
        return memo[u]

    return max((depth(n) for n in nodes), default=0)


def fuzz_planning_invariants(trials: int = 400, seed: int = 20261217) -> None:
    rng = random.Random(seed)
    folders = ["", "src/", "src/common/", "src/caps/", "src/services/a/", "src/services/b/", "deploy/"]
    ok_op = lambda _ctx: ("ok", "")
    trusted = {f"op-{i}": ok_op for i in range(6)}

    for t in range(trials):
        n_nodes = rng.randint(2, 12)
        node_names = [f"n{i}" for i in range(n_nodes)]

        # Build random acyclic hard edges (only from higher index to lower index -> guaranteed DAG)
        hard_edges: List[Tuple[str, str]] = []
        for i in range(n_nodes):
            for j in range(i):
                if rng.random() < 0.25:
                    hard_edges.append((node_names[i], node_names[j]))

        base: Dict[str, str] = {}
        target: Dict[str, str] = {}
        current: Dict[str, str] = {}
        node_files: Dict[str, Set[str]] = {}
        tiers: Dict[str, int] = {}

        # Assign 1..3 files per node; some nodes remain unchanged (to test transitive projection)
        changed_any = False
        for idx, nid in enumerate(node_names):
            folder = rng.choice(folders)
            k_files = rng.randint(1, 3)
            files = {f"{folder}{nid}_f{k}.txt" for k in range(k_files)}
            node_files[nid] = files
            is_changed = rng.random() < 0.7 or (idx == n_nodes - 1 and not changed_any)
            if is_changed:
                changed_any = True
            node_tier = rng.randint(0, 3)
            for p in files:
                base[p] = "v1"
                target[p] = "v2" if is_changed else "v1"
                current[p] = "v1-local" if (is_changed and rng.random() < 0.35) else "v1"
                tiers[p] = node_tier

        snaps = Snapshots(base=base, target=target, current=current)

        # Split nodes and edges across 2..4 independent plugins (including shared polyglot node_ids)
        n_frags = rng.randint(2, 4)
        frag_nodes: List[Dict[str, Set[str]]] = [{} for _ in range(n_frags)]
        frag_edges: List[List[Tuple[str, str]]] = [[] for _ in range(n_frags)]
        frag_pols: List[Dict[str, FilePolicy]] = [{} for _ in range(n_frags)]
        frag_ops: List[List[Tuple[str, str, str]]] = [[] for _ in range(n_frags)]

        for nid, files in node_files.items():
            # Either place whole node in one fragment or split its files across 2 fragments under same node_id
            file_list = sorted(files)
            if len(file_list) >= 2 and rng.random() < 0.3:
                f1, f2 = rng.sample(range(n_frags), 2)
                frag_nodes[f1].setdefault(nid, set()).add(file_list[0])
                frag_nodes[f2].setdefault(nid, set()).update(file_list[1:])
                owners = [f1, f2]
            else:
                f1 = rng.randrange(n_frags)
                frag_nodes[f1].setdefault(nid, set()).update(file_list)
                owners = [f1]

            for fi in owners:
                frag_pols[fi][nid] = FilePolicy(
                    impact=rng.choice(list(Impact)),
                    stage=rng.choice(list(StageKind)),
                    merge=rng.choice(list(MergeMode)),
                    gate=rng.choice([False, True]),
                    allow_force=rng.choice([False, True]),
                    adapt_on_manual=rng.choice([False, True]),
                )
                if rng.random() < 0.4:
                    p_pick = rng.choice(file_list)
                    frag_pols[fi][p_pick] = FilePolicy(
                        impact=rng.choice(list(Impact)),
                        stage=rng.choice(list(StageKind)),
                        merge=rng.choice(list(MergeMode)),
                        gate=rng.choice([False, True]),
                        allow_force=rng.choice([False, True]),
                    )
                if rng.random() < 0.5:
                    frag_ops[fi].append((nid, rng.choice(["preflight", "pre_merge", "adapt", "gate"]), f"op-{rng.randrange(6)}"))

        for u, v in hard_edges:
            frag_edges[rng.randrange(n_frags)].append((u, v))

        fragments = [
            PlanFragment(
                source=f"plugin-{i}",
                nodes={k: frozenset(v) for k, v in frag_nodes[i].items()},
                edges=tuple(frag_edges[i]),
                policy=frag_pols[i],
                ops=tuple(frag_ops[i]),
            )
            for i in range(n_frags)
        ]

        cmp_fn = (lambda a, b: tiers[a] - tiers[b]) if rng.random() < 0.6 else None

        # Invariant 1: Planning succeeds on acyclic hard graph (soft edges NEVER cause cycles!)
        plugins_a = [lambda _s, f=frag: f for frag in fragments]
        core_a = SyncupCore(snaps, [], plugins_a, trusted, compare_to=cmp_fn)
        plan_a = core_a.plan()
        assert core_a.graph is not None

        # Invariant 2: Commutativity across random permutation of fragments
        perm = list(fragments)
        rng.shuffle(perm)
        plugins_b = [lambda _s, f=frag: f for frag in perm]
        core_b = SyncupCore(snaps, [], plugins_b, trusted, compare_to=cmp_fn)
        plan_b = core_b.plan()
        assert plan_a == plan_b, f"Trial {t}: non-commutative MERGE!"
        assert core_a.graph.deps == core_b.graph.deps

        # Invariant 3: 100% diff coverage, zero duplicates
        planned_paths = [p for st in plan_a for p in st.paths]
        assert sorted(planned_paths) == sorted(snaps.diff_paths), f"Trial {t}: diff coverage mismatch"

        # Invariant 4: Transitive hard dependencies preserved even across unchanged intermediate nodes
        full_adj: Dict[str, Set[str]] = {n: set() for n in node_names}
        for u, v in hard_edges:
            full_adj[u].add(v)
        stage_of = {n: st.stage_id for st in plan_a for n in st.nodes}
        for u in stage_of:
            for v in stage_of:
                if u != v and _reaches(full_adj, u, v):
                    assert stage_of[v] < stage_of[u], (
                        f"Trial {t}: transitive hard dep {u} ->* {v} violated: stage({v})={stage_of[v]} >= stage({u})={stage_of[u]}"
                    )

        # Invariant 5: stage=SELF isolation
        for st in plan_a:
            if len(st.nodes) > 1:
                for n in st.nodes:
                    assert core_a.graph.node_policy[n].stage != StageKind.SELF

        # Invariant 6: Mirsky optimality when no stage=SELF nodes exist
        if all(core_a.graph.node_policy[n].stage != StageKind.SELF for n in core_a.graph.node_paths):
            longest = _longest_chain_len(list(core_a.graph.node_paths.keys()), core_a.graph.deps)
            assert len(plan_a) == longest, f"Trial {t}: expected {longest} Mirsky stages, got {len(plan_a)}"

        # Invariant 7: Final stage is always gated
        if plan_a:
            assert plan_a[-1].gate is True


def fuzz_execution_invariants(trials: int = 200, seed: int = 20261218) -> None:
    rng = random.Random(seed)
    for t in range(trials):
        n_files = rng.randint(1, 5)
        paths = [f"mod/f{i}.cs" for i in range(n_files)]
        base = {p: "v1" for p in paths}
        target = {p: ("v2" if rng.random() < 0.85 else None) for p in paths}
        target_clean = {p: v for p, v in target.items() if v is not None}
        current = {p: ("v1-dev" if rng.random() < 0.5 else "v1") for p in paths}
        snaps = Snapshots(base=base, target=target_clean, current=dict(current))

        node_pol = FilePolicy(
            merge=rng.choice(list(MergeMode)),
            gate=True,
            allow_force=rng.choice([False, True]),
            adapt_on_manual=rng.choice([False, True]),
        )
        file_pols: Dict[str, FilePolicy] = {"mod": node_pol}
        for p in paths:
            if rng.random() < 0.5:
                file_pols[p] = FilePolicy(
                    merge=rng.choice(list(MergeMode)),
                    allow_force=rng.choice([False, True]),
                    adapt_on_manual=rng.choice([False, True]),
                )

        # Configure 2 gates where gate 2 may always fail
        gate2_fails = rng.random() < 0.5
        gate1_state = {"calls": 0}

        def gate1(_ctx):
            gate1_state["calls"] += 1
            return ("fail", "E1") if gate1_state["calls"] == 1 else ("ok", "")

        def gate2(_ctx):
            return ("fail", "E2") if gate2_fails else ("ok", "")

        trusted = {
            "regen": lambda _ctx: ("ok", ""),
            "adapt": lambda _ctx: ("ok", ""),
            "gate1": gate1,
            "gate2": gate2,
            "comp": lambda _ctx: ("applied", "fixed"),
        }
        frag = lambda _s: PlanFragment(
            source="p",
            nodes={"mod": frozenset(paths)},
            policy=file_pols,
            ops=(
                ("mod", "regenerate", "regen"),
                ("mod", "adapt", "adapt"),
                ("mod", "gate", "gate1"),
                ("mod", "gate", "gate2"),
                ("mod", "compensate", "comp"),
            ),
        )
        core = SyncupCore(snaps, [], [frag], trusted)
        plan = core.plan()
        assert core.graph is not None
        if not plan:
            continue

        orig_current = dict(core.snap.current)
        pre_both_changed = {p for p in plan[0].paths if core._is_both_changed(p)}
        status, _trace, conflicts = core.execute_stage(plan[0], force=True)

        # Invariant A: allow_force=False or MANUAL_ONLY on both-changed file is NEVER overwritten by --force
        for p in plan[0].paths:
            eff = core.graph.effective_policy("mod", p)
            if eff.merge == MergeMode.PRESERVE_USER:
                assert core.snap.current.get(p) == orig_current.get(p), f"Trial {t}: PRESERVE_USER overwritten"
            elif eff.merge != MergeMode.GENERATED and p in pre_both_changed:
                if not eff.allow_force or eff.merge == MergeMode.MANUAL_ONLY:
                    assert p in conflicts, f"Trial {t}: protected file {p} bypassed conflict under --force"
                    assert core.snap.current.get(p) == orig_current.get(p)

        # Invariant B: if gate2 always fails, stage NEVER commits (even after W8 fixes gate1)
        if status == "Conflicted(W3)":
            status, _trace, _ = core.execute_stage(plan[0], force=True, resume_from="W3")
        if status == "Conflicted(W6)":
            status, _trace, _ = core.execute_stage(plan[0], force=True, resume_from="W6")
        if gate2_fails:
            assert status == "PausedOnGate", f"Trial {t}: committed despite failing gate2!"
        else:
            assert status == "Committed", f"Trial {t}: expected Committed, got {status}"


if __name__ == "__main__":
    fuzz_planning_invariants()
    fuzz_execution_invariants()
    print("[OK] FUZZING PASSED: 400 random planning graphs + 200 random execution runs verified all invariants")
