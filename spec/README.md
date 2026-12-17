# Formal engine specifications

English | [Русский](README.ru.md)

Z3 SMT proofs, an executable model, and a property-based fuzzer for the `syncup` engine ([ADR-001](../docs/adr/001-format-agnostic-staged-merge-engine.md), [ADR-002](../docs/adr/002-external-operations-and-trusted-registry.md)).

## Verified properties

1. `verify_engine.py` (Z3 SMT):
   - T1 (rule-merge semilattice) proves commutativity, associativity, and idempotence of `FilePolicy.join` over the full 7-field policy domain (`UNSAT` on counterexamples).
   - T2 (strict laminarity and unique owner) checks on a 4-path bitvector model (`BitVec(4)`) that disjoint or strictly nested scopes allow no dual minimal owners (`UNSAT`), while allowing `A == B` under distinct `node_id`s yields a concrete counterexample (`SAT`).
   - T3 (hard-over-soft precedence) checks on a 7-node reference graph that hard plus compatible soft edges are `SAT`, promoting a contradiction to hard is `UNSAT`, MaxSMT drops only the contradiction (`SAT`), and hard cycles are `UNSAT`.
   - T4 (Mirsky and ASAP optimality) uses `z3.Optimize` to confirm 6 stages on the 14-node reference poset (7 with one `stage: self` singleton) and matches `slice_by_levels` across 20 random DAGs of 3 to 10 nodes.
2. `physical-constraints.smt2` states C1, C3, and C6 in SMT-LIB for a breaking single-consumer config update.
3. `engine_model.py` runs the planning pipeline and 8-phase state machine (`Conflicted(W3)`, `Conflicted(W6)`, multi-gate stages, `Delete`, and Add/Add) across 13 scenarios.
4. `fuzz_engine.py` exercises 400 random planning graphs and 200 random execution runs to check commutativity, diff coverage, transitive dependencies across unchanged nodes, `stage: self` isolation, Mirsky optimality, protection under `--force`, and stopping on red gates.
5. `plan_automaton.py` and `plan_generator.py` provide the base finite-automaton model and critical-path level reference generator.

## Scope limits

These specs verify planner and state-machine logic in memory over bounded models. Real Git index stages, line endings, and partial-tree builds sit outside the model.

## Usage

```bash
pip install z3-solver
python spec/verify_engine.py
python spec/engine_model.py
python spec/fuzz_engine.py
python spec/plan_automaton.py
python spec/plan_generator.py
```
