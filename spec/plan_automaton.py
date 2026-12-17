#!/usr/bin/env python3
"""Finite-automaton model of syncup stage plans.

States are sets of merged units, transitions are merges of the next ready unit,
and guards are the hard dependency graph edges.
"""
from dataclasses import dataclass
from typing import Dict, FrozenSet, List, Set, Tuple


@dataclass(frozen=True)
class Unit:
    name: str
    depends_on: FrozenSet[str]
    is_add: bool = False


@dataclass(frozen=True)
class State:
    merged: FrozenSet[str]


class PlanAutomaton:
    def __init__(self, units: List[Unit]):
        self.units = {u.name: u for u in units}
        self.start = State(frozenset())
        self.end = State(frozenset(u.name for u in units))

    def transitions(self, state: State) -> List[Tuple[str, State]]:
        result = []
        for name, unit in self.units.items():
            if name in state.merged:
                continue
            if unit.depends_on <= state.merged:
                result.append((name, State(state.merged | {name})))
        return result

    def is_valid_plan(self, path: List[str]) -> bool:
        merged: Set[str] = set()
        for name in path:
            unit = self.units[name]
            if not unit.depends_on <= merged:
                return False
            merged.add(name)
        return merged == set(self.units.keys())

    def all_plans(self) -> List[List[str]]:
        plans: List[List[str]] = []

        def dfs(state: State, path: List[str]) -> None:
            if state == self.end:
                plans.append(path)
                return
            for name, next_state in self.transitions(state):
                dfs(next_state, path + [name])

        dfs(self.start, [])
        return plans

    def minimal_stages(self) -> int:
        depth: Dict[str, int] = {}

        def d(name: str) -> int:
            if name in depth:
                return depth[name]
            unit = self.units[name]
            depth[name] = 0 if not unit.depends_on else 1 + max(d(u) for u in unit.depends_on)
            return depth[name]

        return max((d(name) for name in self.units), default=0) + 1 if self.units else 0

    def has_cycle(self) -> bool:
        visited: Set[str] = set()
        rec_stack: Set[str] = set()

        def dfs(name: str) -> bool:
            visited.add(name)
            rec_stack.add(name)
            for dep in self.units[name].depends_on:
                if dep not in visited:
                    if dfs(dep):
                        return True
                elif dep in rec_stack:
                    return True
            rec_stack.remove(name)
            return False

        return any(dfs(name) for name in self.units if name not in visited)


def example_chain() -> PlanAutomaton:
    return PlanAutomaton([
        Unit("root", frozenset()),
        Unit("core", frozenset({"root"})),
        Unit("contracts", frozenset({"core"})),
        Unit("adapters", frozenset({"contracts"})),
        Unit("app-a", frozenset({"adapters"})),
        Unit("app-b", frozenset({"app-a"})),
    ])


def example_diamond_with_addition() -> PlanAutomaton:
    return PlanAutomaton([
        Unit("root", frozenset()),
        Unit("new-adapter", frozenset({"root"}), is_add=True),
        Unit("core", frozenset({"root"})),
        Unit("contracts", frozenset({"core"})),
        Unit("app-a", frozenset({"contracts", "new-adapter"})),
    ])


if __name__ == "__main__":
    for name, automaton in [
        ("chain", example_chain()),
        ("diamond_with_addition", example_diamond_with_addition()),
    ]:
        assert not automaton.has_cycle(), f"Unexpected cycle in {name}"
        plans = automaton.all_plans()
        assert all(automaton.is_valid_plan(p) for p in plans)
        print(f"[OK] {name}: minimal_stages={automaton.minimal_stages()}, valid_plans={len(plans)}")
