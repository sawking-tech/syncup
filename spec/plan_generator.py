#!/usr/bin/env python3
"""Format-agnostic reference planner: topological depth levels over an abstract dependency DAG.

Derives minimal deterministic stages from:
- units and their hard dependency edges (L1),
- a caller-supplied path->unit resolver (no hardcoded folder or file formats),
- diff kinds (Add / Update / Delete),
- move edges (L4), added only when they do not contradict L1 hard edges.
"""
from dataclasses import dataclass
from enum import Enum
from typing import Callable, Dict, FrozenSet, List, Set


class ChangeKind(Enum):
    ADD = "add"
    UPDATE = "update"
    DELETE = "delete"


@dataclass(frozen=True)
class FileChange:
    path: str
    kind: ChangeKind


@dataclass(frozen=True)
class DependencyNode:
    id: str
    depends_on: FrozenSet[str]


@dataclass(frozen=True)
class Move:
    old_path: str
    new_path: str


@dataclass(frozen=True)
class StageUnit:
    name: str
    depends_on: FrozenSet[str]
    is_add: bool = False


def _reachable(edges: Dict[str, Set[str]], start: str, target: str) -> bool:
    stack = [start]
    seen: Set[str] = set()
    while stack:
        cur = stack.pop()
        if cur == target:
            return True
        if cur in seen:
            continue
        seen.add(cur)
        stack.extend(edges.get(cur, ()))
    return False


class PlanGenerator:
    def __init__(
        self,
        nodes: List[DependencyNode],
        changes: List[FileChange],
        moves: List[Move],
        unit_of: Callable[[str], str],
    ):
        self.unit_of = unit_of
        self.dropped_moves: List[Move] = []
        self.units = self._build_units(nodes, changes, moves)

    def _build_units(
        self,
        nodes: List[DependencyNode],
        changes: List[FileChange],
        moves: List[Move],
    ) -> Dict[str, StageUnit]:
        edges: Dict[str, Set[str]] = {}
        is_add: Dict[str, bool] = {}

        # L1: hard dependency edges
        for node in nodes:
            u = self.unit_of(node.id)
            deps = edges.setdefault(u, set())
            for dep in node.depends_on:
                dep_u = self.unit_of(dep)
                if dep_u != u:
                    deps.add(dep_u)

        # L3: diff kinds
        for change in changes:
            u = self.unit_of(change.path)
            edges.setdefault(u, set())
            is_add[u] = is_add.get(u, True) and change.kind == ChangeKind.ADD

        # L4: move edges (old home waits for new home) unless they contradict L1 hard edges
        for move in moves:
            old_u = self.unit_of(move.old_path)
            new_u = self.unit_of(move.new_path)
            if old_u == new_u:
                continue
            if _reachable(edges, new_u, old_u):
                # Adding edge old_u to new_u would create a cycle against L1; hard edge wins.
                self.dropped_moves.append(move)
            else:
                edges.setdefault(old_u, set()).add(new_u)

        return {
            name: StageUnit(name, frozenset(deps), is_add.get(name, False))
            for name, deps in edges.items()
        }

    def generate_levels(self) -> List[List[str]]:
        levels: Dict[str, int] = {}

        def level(name: str) -> int:
            if name in levels:
                return levels[name]
            deps = [u for u in self.units[name].depends_on if u in self.units]
            levels[name] = 1 + max((level(u) for u in deps), default=-1)
            return levels[name]

        for name in self.units:
            level(name)

        max_lvl = max(levels.values(), default=-1)
        return [
            sorted(name for name, lvl in levels.items() if lvl == i)
            for i in range(max_lvl + 1)
        ]

    def prove(self, levels: List[List[str]]) -> bool:
        merged: Set[str] = set()
        for stage in levels:
            for name in stage:
                if name not in self.units or not self.units[name].depends_on <= merged:
                    return False
            merged.update(stage)
        return merged == set(self.units)


def _prefix_resolver(path: str) -> str:
    parts = path.split("/")
    if len(parts) >= 2 and parts[0] in ("packages", "apps"):
        return f"{parts[0]}/{parts[1]}"
    return "root"


def example_layered() -> PlanGenerator:
    return PlanGenerator(
        nodes=[
            DependencyNode("packages/core/manifest", frozenset()),
            DependencyNode("packages/contracts/manifest", frozenset({"packages/core/manifest"})),
            DependencyNode("apps/alpha/manifest", frozenset({"packages/contracts/manifest"})),
            DependencyNode("apps/beta/manifest", frozenset({"apps/alpha/manifest"})),
        ],
        changes=[
            FileChange("workspace.toml", ChangeKind.UPDATE),
            FileChange("packages/core/entity.txt", ChangeKind.UPDATE),
            FileChange("apps/beta/main.txt", ChangeKind.UPDATE),
        ],
        moves=[],
        unit_of=_prefix_resolver,
    )


def example_move_contradicting_l1() -> PlanGenerator:
    return PlanGenerator(
        nodes=[
            DependencyNode("packages/core/manifest", frozenset()),
            DependencyNode("packages/queue/manifest", frozenset({"packages/core/manifest"})),
            DependencyNode("apps/alpha/manifest", frozenset({"packages/queue/manifest"})),
        ],
        changes=[
            FileChange("workspace.toml", ChangeKind.UPDATE),
            FileChange("packages/queue/consumer.txt", ChangeKind.ADD),
            FileChange("packages/core/entity.txt", ChangeKind.UPDATE),
            FileChange("apps/alpha/main.txt", ChangeKind.UPDATE),
        ],
        moves=[Move("packages/core/consumer.txt", "packages/queue/consumer.txt")],
        unit_of=_prefix_resolver,
    )


if __name__ == "__main__":
    for name, gen in [
        ("layered", example_layered()),
        ("move_contradicting_l1", example_move_contradicting_l1()),
    ]:
        levels = gen.generate_levels()
        assert gen.prove(levels), f"Plan proof failed for {name}"
        print(f"[OK] {name}: levels={levels}, dropped_moves={len(gen.dropped_moves)}")
