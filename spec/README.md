# Formal planner specifications

Executable models and Z3 SMT proofs for the `syncup` planner ([ADR-001](../docs/adr/001-format-agnostic-staged-merge-engine.md)).

## What is verified

1. **`verify_planner.py` & `physical-constraints.smt2` (Z3 SMT):**
   - **C1 / C3 / C6 physical constraints:** proves that hoisting a breaking single-consumer configuration file into stage 0 (`root`) while its consumer merges in a later stage is `unsat`, whereas coupling it to its consumer's stage is `sat`.
   - **Antichain minimum stage count:** uses `z3.Optimize` on an abstract 14-unit DAG to prove the global minimum is 6 stages (5 antichain levels + `root`) vs 15 flat stages (2.5x fewer verification gates).
   - **Five-atom lattice axioms:** proves commutativity, associativity, and idempotence (`unsat` on any counterexample) for joining upstream and local rules atom by atom (`impact`, `stage`, `merge`, `gate`, `allowForce`).
   - **Hard-over-soft order dominance:** proves that hard dependency edges always dominate contradicting soft `compareTo` preferences.
2. **`plan_automaton.py`:** finite-automaton model of valid merge plans, reachability, cycle detection, and minimal stage count.
3. **`plan_generator.py`:** format-agnostic reference implementation of antichain level planning over abstract units, diff kinds, and move edges (dropping move edges that contradict hard dependency edges).

## Running

```bash
pip install z3-solver
python spec/verify_planner.py
python spec/plan_automaton.py
python spec/plan_generator.py
```
