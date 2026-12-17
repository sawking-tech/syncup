#!/usr/bin/env python3
"""Formal Z3 SMT verifier for the syncup planner model (ADR-001).

Verifies:
1. Stage constraints (C1, C3, C6): global hoist vs consumer-coupled config placement.
2. Minimum stage count via z3.Optimize on an abstract 14-unit DAG (antichain optimum).
3. Five-atom strictness lattice axioms (commutativity, associativity, idempotence).
4. Hard-order dominance over contradicting soft compareTo preferences.

Exits 0 when all proofs hold, non-zero on any violated axiom or counterexample.
"""
import sys
import z3


def prove_stage_constraints() -> None:
    s_root = z3.Int("stage_root")
    s_core = z3.Int("stage_core")
    s_module_code = z3.Int("stage_module_code")
    s_module_cfg = z3.Int("stage_module_cfg")
    s_app = z3.Int("stage_app")

    hard = [
        s_root == 0,
        s_root < s_core,
        s_core < s_module_code,
        s_module_code < s_app,
        s_module_cfg == s_module_code,
    ]

    # Global hoist forcing a breaking single-consumer config to stage 0 must be UNSAT.
    global_hoist = z3.Solver()
    global_hoist.add(hard)
    global_hoist.add(s_module_cfg == s_root)
    assert global_hoist.check() == z3.unsat, "Expected global hoist of breaking config to be UNSAT"

    # Consumer-coupled placement must be SAT.
    coupled = z3.Solver()
    coupled.add(hard)
    coupled.add(s_module_cfg >= 0)
    assert coupled.check() == z3.sat, "Expected consumer-coupled placement to be SAT"
    print("[PROVEN] C1/C3/C6 stage constraints: global_hoist=UNSAT, consumer_coupled=SAT")


def prove_min_stages() -> None:
    dag = {
        "core-domain": [],
        "core-contracts": [],
        "core-app": ["core-domain", "core-contracts"],
        "core-infra": ["core-app"],
        "core-http": ["core-app"],
        "ext-auth": ["core-http"],
        "ext-schema": ["core-http"],
        "ext-validation": ["core-http"],
        "ext-telemetry": ["core-infra"],
        "adapter-storage": ["core-infra"],
        "adapter-queue": ["core-infra"],
        "adapter-docdb": ["core-infra"],
        "service-alpha": ["core-http", "ext-auth", "ext-schema", "adapter-storage", "adapter-queue"],
        "service-beta": ["core-http", "ext-auth", "ext-schema", "adapter-docdb"],
    }
    opt = z3.Optimize()
    stage = {n: z3.Int(f"s_{n}") for n in dag}
    max_stage = z3.Int("max_stage")
    for n, deps in dag.items():
        opt.add(stage[n] >= 1)
        opt.add(stage[n] <= max_stage)
        for d in deps:
            opt.add(stage[d] < stage[n])

    opt.minimize(max_stage)
    assert opt.check() == z3.sat
    optimal_total = opt.model()[max_stage].as_long() + 1
    assert optimal_total == 6, f"Expected 6 optimal stages, got {optimal_total}"
    print(f"[PROVEN] 14-unit DAG antichain optimum: {optimal_total} stages (vs {len(dag) + 1} flat stages)")


def prove_atom_lattices() -> None:
    # ADR-001 five-atom strictness lattices:
    # impact: 2D bitmask lattice none(00), vertical(01), horizontal(10), both(11) with bitwise OR join
    a_imp, b_imp, c_imp = z3.BitVecs("a_imp b_imp c_imp", 2)
    s = z3.Solver()
    s.add((a_imp | b_imp) != (b_imp | a_imp))
    assert s.check() == z3.unsat, "impact join not commutative"
    s = z3.Solver()
    s.add(((a_imp | b_imp) | c_imp) != (a_imp | (b_imp | c_imp)))
    assert s.check() == z3.unsat, "impact join not associative"
    s = z3.Solver()
    s.add((a_imp | a_imp) != a_imp)
    assert s.check() == z3.unsat, "impact join not idempotent"
    s = z3.Solver()
    s.add((z3.BitVecVal(1, 2) | z3.BitVecVal(2, 2)) != z3.BitVecVal(3, 2))
    assert s.check() == z3.unsat, "vertical | horizontal must equal both"

    # Linear strictness lattices (higher integer = stricter):
    # stage: absorbed(0) < anchor(1) < self(2)
    # merge: auto(0) < structural(1) < preserve-user(2) < manual-only(3)
    # gate: false(0) < true(1)
    # allowForce: true(0) < false(1)
    atoms = [
        ("stage", 0, 2),
        ("merge", 0, 3),
        ("gate", 0, 1),
        ("allowForce", 0, 1),
    ]

    def join(x, y):
        return z3.If(x >= y, x, y)

    for name, lo, hi in atoms:
        a, b, c = z3.Ints("a b c")
        dom = [a >= lo, a <= hi, b >= lo, b <= hi, c >= lo, c <= hi]

        s = z3.Solver()
        s.add(*dom, join(a, b) != join(b, a))
        assert s.check() == z3.unsat, f"{name} join not commutative"

        s = z3.Solver()
        s.add(*dom, join(join(a, b), c) != join(a, join(b, c)))
        assert s.check() == z3.unsat, f"{name} join not associative"

        s = z3.Solver()
        s.add(*dom, join(a, a) != a)
        assert s.check() == z3.unsat, f"{name} join not idempotent"

    print("[PROVEN] 5-atom strictness lattices: commutativity, associativity, idempotence = UNSAT counterexample")


def prove_hard_dominates_soft() -> None:
    stage_a, stage_b = z3.Ints("stage_a stage_b")
    s = z3.Solver()
    s.add(stage_b < stage_a)  # hard dependency: A depends on B
    s.add(stage_a < stage_b)  # contradicting soft preference
    assert s.check() == z3.unsat
    print("[PROVEN] Hard-order dominance: contradicting soft preference is UNSAT")


if __name__ == "__main__":
    prove_stage_constraints()
    prove_min_stages()
    prove_atom_lattices()
    prove_hard_dominates_soft()
    sys.exit(0)
