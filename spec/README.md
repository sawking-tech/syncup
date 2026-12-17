# Formal planner specifications

[English](README.md) | [Русский](README.ru.md)

Executable models and Z3 SMT proofs for the `syncup` planner ([ADR-001](../docs/adr/001-format-agnostic-staged-merge-engine.md)).

## What is verified

1. `verify_planner.py` and `physical-constraints.smt2` (Z3 SMT):
   - C1, C3, and C6 stage constraints: hoisting a breaking single-consumer config into stage 0 (`root`) is `unsat`, while coupling it to its consumer's stage is `sat`.
   - Antichain minimum stage count: `z3.Optimize` on an abstract 14-unit DAG finds a global minimum of 6 stages (5 antichain levels plus `root`) instead of 15 flat stages (2.5x fewer verification gates).
   - Five-atom lattice axioms: commutativity, associativity, and idempotence hold (`unsat` on any counterexample) when joining upstream and local rules atom by atom (`impact`, `stage`, `merge`, `gate`, `allowForce`).
   - Hard-over-soft order dominance: hard dependency edges override contradicting soft `compareTo` preferences.
2. `plan_automaton.py`: finite-automaton model of valid merge plans, cycle detection, and minimal stage count.
3. `plan_generator.py`: format-agnostic reference implementation of antichain level planning over abstract units, diff kinds, and move edges (dropping move edges that contradict hard L1 edges).

## Running

```bash
pip install z3-solver
python spec/verify_planner.py
python spec/plan_automaton.py
python spec/plan_generator.py
```
