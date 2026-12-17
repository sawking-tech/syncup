use std::collections::{BTreeMap, BTreeSet};

use rstest::rstest;
use syncup_core::{
    ByLevelsSlicer, CoreError, FileContent, FilePolicy, FnSlicer, Impact, IndexDelta, MergeMode,
    PerNodeSlicer, Phase, PlanFragment, PlanFragmentBuilder, Planner, Snapshots, StageKind,
    StageSlicer, TrustedRegistry,
};

mod common;

#[test]
fn effective_policy_preserves_adapt_on_manual_when_node_unset() {
    let snaps = common::diff_snapshots(&[("manual.txt", "b", "t")]);
    let manual_pol = FilePolicy {
        merge: MergeMode::ManualOnly,
        adapt_on_manual: true,
        ..FilePolicy::default()
    };
    let frag = PlanFragmentBuilder::new("plugin")
        .node("root", ["manual.txt"])
        .policy("manual.txt", manual_pol)
        .build();

    let (graph, _) = Planner::plan(
        &snaps,
        &[frag],
        &IndexDelta::default(),
        &TrustedRegistry::new(),
        &ByLevelsSlicer,
    )
    .expect("plan must succeed");

    let eff = graph.effective_policy("root", "manual.txt");
    assert!(eff.adapt_on_manual);
    assert_eq!(eff.merge, MergeMode::ManualOnly);
}

#[derive(Clone, Copy)]
enum PlanErrorCase {
    DuplicateScope,
    NonNestedOverlap,
    UnclassifiedPath,
    HardCycle,
    InvalidPathInFragment,
    UntrustedOp,
    SlicerEmptyStage,
    SlicerUnknownNode,
    SlicerDuplicateNode,
    SlicerDroppedNode,
    SlicerEdgeViolation,
    SlicerUnisolatedSelfStage,
}

#[rstest]
#[case(PlanErrorCase::DuplicateScope)]
#[case(PlanErrorCase::NonNestedOverlap)]
#[case(PlanErrorCase::UnclassifiedPath)]
#[case(PlanErrorCase::HardCycle)]
#[case(PlanErrorCase::InvalidPathInFragment)]
#[case(PlanErrorCase::UntrustedOp)]
#[case(PlanErrorCase::SlicerEmptyStage)]
#[case(PlanErrorCase::SlicerUnknownNode)]
#[case(PlanErrorCase::SlicerDuplicateNode)]
#[case(PlanErrorCase::SlicerDroppedNode)]
#[case(PlanErrorCase::SlicerEdgeViolation)]
#[case(PlanErrorCase::SlicerUnisolatedSelfStage)]
fn planner_rejects_invalid_graphs_and_bad_slicers(#[case] case: PlanErrorCase) {
    let snaps_ab = common::diff_snapshots(&[("a.txt", "1", "2"), ("b.txt", "1", "2")]);
    let err = match case {
        PlanErrorCase::DuplicateScope => {
            let s = common::diff_snapshots(&[("a.txt", "1", "2")]);
            let f1 = PlanFragmentBuilder::new("p1").node("n1", ["a.txt"]).build();
            let f2 = PlanFragmentBuilder::new("p2").node("n2", ["a.txt"]).build();
            Planner::plan(
                &s,
                &[f1, f2],
                &IndexDelta::default(),
                &TrustedRegistry::new(),
                &ByLevelsSlicer,
            )
            .unwrap_err()
        }
        PlanErrorCase::NonNestedOverlap => {
            let s = common::diff_snapshots(&[
                ("a.txt", "1", "2"),
                ("b.txt", "1", "2"),
                ("c.txt", "1", "2"),
            ]);
            let f = PlanFragmentBuilder::new("ov")
                .node("left", ["a.txt", "b.txt"])
                .node("right", ["b.txt", "c.txt"])
                .build();
            Planner::plan(
                &s,
                &[f],
                &IndexDelta::default(),
                &TrustedRegistry::new(),
                &ByLevelsSlicer,
            )
            .unwrap_err()
        }
        PlanErrorCase::UnclassifiedPath => {
            let f = PlanFragmentBuilder::new("partial")
                .node("a", ["a.txt"])
                .build();
            Planner::plan(
                &snaps_ab,
                &[f],
                &IndexDelta::default(),
                &TrustedRegistry::new(),
                &ByLevelsSlicer,
            )
            .unwrap_err()
        }
        PlanErrorCase::HardCycle => {
            let f = PlanFragmentBuilder::new("cyc")
                .node("a", ["a.txt"])
                .node("b", ["b.txt"])
                .edge("a", "b")
                .edge("b", "a")
                .build();
            Planner::plan(
                &snaps_ab,
                &[f],
                &IndexDelta::default(),
                &TrustedRegistry::new(),
                &ByLevelsSlicer,
            )
            .unwrap_err()
        }
        PlanErrorCase::InvalidPathInFragment => {
            let s = common::diff_snapshots(&[("a.txt", "1", "2")]);
            let f = PlanFragmentBuilder::new("bad")
                .node("a", ["a.txt", "../escape.txt"])
                .build();
            Planner::plan(
                &s,
                &[f],
                &IndexDelta::default(),
                &TrustedRegistry::new(),
                &ByLevelsSlicer,
            )
            .unwrap_err()
        }
        PlanErrorCase::UntrustedOp => {
            let f = PlanFragmentBuilder::new("ops")
                .node("a", ["a.txt"])
                .node("b", ["b.txt"])
                .op("a", Phase::Gate, "unknown.exec")
                .build();
            Planner::plan(
                &snaps_ab,
                &[f],
                &IndexDelta::default(),
                &TrustedRegistry::new(),
                &ByLevelsSlicer,
            )
            .unwrap_err()
        }
        PlanErrorCase::SlicerEmptyStage
        | PlanErrorCase::SlicerUnknownNode
        | PlanErrorCase::SlicerDuplicateNode
        | PlanErrorCase::SlicerDroppedNode
        | PlanErrorCase::SlicerEdgeViolation
        | PlanErrorCase::SlicerUnisolatedSelfStage => {
            let self_pol = FilePolicy {
                stage: StageKind::SelfStage,
                ..FilePolicy::default()
            };
            let f = PlanFragmentBuilder::new("s")
                .node("a", ["a.txt"])
                .node("b", ["b.txt"])
                .edge("b", "a")
                .policy("a", self_pol)
                .build();
            let raw = match case {
                PlanErrorCase::SlicerEmptyStage => vec![vec![], vec!["a".into()], vec!["b".into()]],
                PlanErrorCase::SlicerUnknownNode => vec![vec!["ghost".into()]],
                PlanErrorCase::SlicerDuplicateNode => {
                    vec![vec!["a".into()], vec!["a".into()], vec!["b".into()]]
                }
                PlanErrorCase::SlicerDroppedNode => vec![vec!["a".into()]],
                PlanErrorCase::SlicerEdgeViolation => {
                    vec![vec!["b".into()], vec!["a".into()]]
                }
                PlanErrorCase::SlicerUnisolatedSelfStage => {
                    vec![vec!["a".into(), "b".into()]]
                }
                _ => unreachable!(),
            };
            let slicer = FnSlicer(move |_: &syncup_core::FullGraph| raw.clone());
            Planner::plan(
                &snaps_ab,
                &[f],
                &IndexDelta::default(),
                &TrustedRegistry::new(),
                &slicer,
            )
            .unwrap_err()
        }
    };

    match case {
        PlanErrorCase::DuplicateScope => assert!(matches!(err, CoreError::DuplicateScope(_))),
        PlanErrorCase::NonNestedOverlap => {
            assert!(matches!(err, CoreError::NonNestedOverlap(_)))
        }
        PlanErrorCase::UnclassifiedPath => {
            assert!(matches!(err, CoreError::UnclassifiedPaths { paths } if paths == vec!["b.txt"]))
        }
        PlanErrorCase::HardCycle => assert!(matches!(err, CoreError::CycleDetected { .. })),
        PlanErrorCase::InvalidPathInFragment => {
            assert!(matches!(err, CoreError::InvalidPath { .. }))
        }
        PlanErrorCase::UntrustedOp => {
            assert!(matches!(err, CoreError::UntrustedOperation { .. }))
        }
        PlanErrorCase::SlicerEmptyStage
        | PlanErrorCase::SlicerUnknownNode
        | PlanErrorCase::SlicerDuplicateNode
        | PlanErrorCase::SlicerDroppedNode
        | PlanErrorCase::SlicerEdgeViolation
        | PlanErrorCase::SlicerUnisolatedSelfStage => {
            assert!(matches!(err, CoreError::InvalidSlicer(_)), "got {err:?}")
        }
    }
}

#[test]
fn core_error_stays_below_clippy_large_err_threshold_and_formats_scope_conflict() {
    assert!(
        std::mem::size_of::<CoreError>() < 128,
        "CoreError must stay under 128 bytes to satisfy clippy::result_large_err, got {}",
        std::mem::size_of::<CoreError>()
    );
    let conflict = syncup_core::ScopeConflict {
        node_a: "a".into(),
        sources_a: vec!["s1".into()],
        node_b: "b".into(),
        sources_b: vec!["s2".into()],
        paths: vec!["p.txt".into()],
    };
    let dup = CoreError::DuplicateScope(Box::new(conflict.clone())).to_string();
    let overlap = CoreError::NonNestedOverlap(Box::new(conflict)).to_string();
    assert!(dup.contains("duplicate scope with distinct node IDs 'a'"));
    assert!(overlap.contains("non-nested partial overlap between nodes 'a'"));
}

#[test]
fn s1_and_s2_batch_independent_nodes_and_assign_laminar_innermost_owner() {
    let snaps = common::diff_snapshots(&[
        ("src/mod/a.txt", "1", "2"),
        ("src/root.txt", "1", "2"),
        ("peer.txt", "1", "2"),
    ]);
    let frag = PlanFragmentBuilder::new("hier")
        .node("repo", ["src/mod/a.txt", "src/root.txt"])
        .node("module", ["src/mod/a.txt"])
        .node("peer", ["peer.txt"])
        .build();

    let (graph, stages) = Planner::plan(
        &snaps,
        &[frag],
        &IndexDelta::default(),
        &TrustedRegistry::new(),
        &ByLevelsSlicer,
    )
    .expect("S1+S2 plan");

    assert_eq!(graph.node_paths["module"], vec!["src/mod/a.txt"]);
    assert_eq!(graph.node_paths["repo"], vec!["src/root.txt"]);
    assert_eq!(stages.len(), 1);
    assert_eq!(stages[0].nodes, vec!["module", "peer", "repo"]);
    assert!(stages[0].gate);
}

#[test]
fn s7_and_s8_bridge_unchanged_nodes_and_order_index_delta_moves() {
    let snaps = Snapshots {
        base: common::text_map(&[
            ("a.txt", "1"),
            ("mid.txt", "same"),
            ("c.txt", "1"),
            ("old.txt", "1"),
            ("new.txt", "1"),
        ]),
        target: common::text_map(&[
            ("a.txt", "2"),
            ("mid.txt", "same"),
            ("c.txt", "2"),
            ("old.txt", "2"),
            ("new.txt", "2"),
        ]),
        current: common::text_map(&[
            ("a.txt", "1"),
            ("mid.txt", "same"),
            ("c.txt", "1"),
            ("old.txt", "1"),
            ("new.txt", "1"),
        ]),
    };
    let frag = PlanFragmentBuilder::new("bridge-move")
        .node("a", ["a.txt"])
        .node("mid", ["mid.txt"])
        .node("c", ["c.txt"])
        .node("old-node", ["old.txt"])
        .node("new-node", ["new.txt"])
        .edge("a", "mid")
        .edge("mid", "c")
        .build();
    let delta = IndexDelta {
        moved: vec![("Widget".into(), "old.txt".into(), "new.txt".into())],
        deleted: Vec::new(),
    };

    let (graph, stages) = Planner::plan(
        &snaps,
        &[frag],
        &delta,
        &TrustedRegistry::new(),
        &ByLevelsSlicer,
    )
    .expect("S7+S8 plan");

    assert!(graph.hard_deps["a"].contains("c"));
    assert!(graph.deps["old-node"].contains("new-node"));
    assert_eq!(stages.len(), 2);
    assert!(stages[0].nodes.contains(&"c".to_string()));
    assert!(stages[0].nodes.contains(&"new-node".to_string()));
    assert!(stages[1].nodes.contains(&"a".to_string()));
    assert!(stages[1].nodes.contains(&"old-node".to_string()));
}

#[test]
fn s9_and_s10_subtree_and_repo_impacts_derive_soft_edges() {
    let snaps = common::diff_snapshots(&[
        ("pkg/a.txt", "1", "2"),
        ("pkg/cfg1.json", "1", "2"),
        ("pkg/cfg2.json", "1", "2"),
        ("root.lock", "1", "2"),
        ("All.sln", "1", "2"),
    ]);
    let subtree_pol = FilePolicy {
        impact: Impact::Subtree,
        ..FilePolicy::default()
    };
    let repo_pol = FilePolicy {
        impact: Impact::Repo,
        ..FilePolicy::default()
    };
    let low_prio_pol = FilePolicy {
        priority: Some(-10),
        ..FilePolicy::default()
    };
    let frag = PlanFragmentBuilder::new("impacts")
        .node("code", ["pkg/a.txt"])
        .node("cfg1", ["pkg/cfg1.json"])
        .node("cfg2", ["pkg/cfg2.json"])
        .node("repo-file", ["root.lock"])
        .node("sln", ["All.sln"])
        .policy("pkg/cfg1.json", subtree_pol)
        .policy("pkg/cfg2.json", subtree_pol)
        .policy("root.lock", repo_pol)
        .policy("All.sln", low_prio_pol)
        .build();

    let (graph, stages) = Planner::plan(
        &snaps,
        &[frag],
        &IndexDelta::default(),
        &TrustedRegistry::new(),
        &ByLevelsSlicer,
    )
    .expect("S9+S10 plan");

    assert!(graph.warnings.is_empty());
    assert!(graph.deps["cfg1"].contains("repo-file"));
    assert!(graph.deps["cfg2"].contains("repo-file"));
    assert!(graph.deps["code"].contains("repo-file"));
    assert!(graph.deps["sln"].contains("repo-file"));
    assert!(!graph.deps["cfg1"].contains("cfg2"));
    assert!(!graph.deps["cfg2"].contains("cfg1"));
    assert!(graph.deps["code"].contains("cfg1"));
    assert!(graph.deps["code"].contains("cfg2"));

    assert_eq!(stages.len(), 4);
    assert_eq!(stages[0].nodes, vec!["repo-file"]);
    assert_eq!(stages[1].nodes, vec!["cfg1", "cfg2"]);
    assert_eq!(stages[2].nodes, vec!["code"]);
    assert_eq!(stages[3].nodes, vec!["sln"]);
}

#[rstest]
#[case(false, &["early", "late"], false)]
#[case(true, &["late", "early"], true)]
fn s11_priority_orders_softly_and_yields_to_hard_dependency(
    #[case] add_hard_edge: bool,
    #[case] expected_order: &[&str],
    #[case] expect_warning: bool,
) {
    let snaps = common::diff_snapshots(&[("foundation.txt", "1", "2"), ("leaf.txt", "1", "2")]);
    let mut fb = PlanFragmentBuilder::new("prio")
        .node("early", ["foundation.txt"])
        .node("late", ["leaf.txt"])
        .policy(
            "early",
            FilePolicy {
                priority: Some(100),
                ..FilePolicy::default()
            },
        )
        .policy(
            "late",
            FilePolicy {
                priority: Some(-10),
                ..FilePolicy::default()
            },
        );
    if add_hard_edge {
        fb = fb.edge("early", "late");
    }

    let (graph, stages) = Planner::plan(
        &snaps,
        &[fb.build()],
        &IndexDelta::default(),
        &TrustedRegistry::new(),
        &ByLevelsSlicer,
    )
    .expect("priority plan");

    assert_eq!(!graph.warnings.is_empty(), expect_warning);
    assert_eq!(stages.len(), 2);
    assert_eq!(stages[0].nodes, vec![expected_order[0]]);
    assert_eq!(stages[1].nodes, vec![expected_order[1]]);
}

#[rstest]
#[case(false, 2)]
#[case(true, 2)]
fn s12_self_stage_isolates_across_built_in_slicers(
    #[case] per_node: bool,
    #[case] expected_stages: usize,
) {
    let snaps = common::diff_snapshots(&[("a.txt", "1", "2"), ("b.txt", "1", "2")]);
    let frag = PlanFragmentBuilder::new("plug")
        .node("a", ["a.txt"])
        .node("b", ["b.txt"])
        .policy(
            "a",
            FilePolicy {
                stage: StageKind::SelfStage,
                ..FilePolicy::default()
            },
        )
        .build();

    let slicer: &dyn StageSlicer = if per_node {
        &PerNodeSlicer
    } else {
        &ByLevelsSlicer
    };
    let (_, stages) = Planner::plan(
        &snaps,
        &[frag],
        &IndexDelta::default(),
        &TrustedRegistry::new(),
        slicer,
    )
    .expect("valid stage slicing");

    assert_eq!(stages.len(), expected_stages);
    assert!(stages.iter().all(|s| s.nodes.len() == 1));
}

#[test]
fn fragment_merge_is_commutative() {
    let snaps = Snapshots {
        base: common::text_map(&[("kept.txt", "1"), ("del.txt", "old"), ("upd.txt", "v1")]),
        target: common::text_map(&[("kept.txt", "1"), ("add.txt", "new"), ("upd.txt", "v2")]),
        current: common::text_map(&[("kept.txt", "1"), ("del.txt", "old"), ("upd.txt", "v1")]),
    };
    let f1: PlanFragment = PlanFragmentBuilder::new("p1")
        .node("n-add", ["add.txt"])
        .node("n-upd", ["upd.txt"])
        .edge("n-upd", "n-add")
        .build();
    let f2: PlanFragment = PlanFragmentBuilder::new("p2")
        .node("n-del", ["del.txt"])
        .policy(
            "del.txt",
            FilePolicy {
                priority: Some(-5),
                ..FilePolicy::default()
            },
        )
        .build();

    let (_, st_fwd) = Planner::plan(
        &snaps,
        &[f1.clone(), f2.clone()],
        &IndexDelta::default(),
        &TrustedRegistry::new(),
        &ByLevelsSlicer,
    )
    .unwrap();
    let (_, st_rev) = Planner::plan(
        &snaps,
        &[f2, f1],
        &IndexDelta::default(),
        &TrustedRegistry::new(),
        &ByLevelsSlicer,
    )
    .unwrap();
    assert_eq!(st_fwd, st_rev);
}

struct Lcg(u64);
impl Lcg {
    fn next_u32(&mut self) -> u32 {
        self.0 = self
            .0
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        (self.0 >> 32) as u32
    }
    fn gen_range(&mut self, n: usize) -> usize {
        (self.next_u32() as usize) % n
    }
}

#[rstest]
#[case(0x5EED_CAFE_BEEF_1234)]
#[case(0xA11C_E5EC_0202_6001)]
fn property_fuzz_random_dags_preserve_all_planner_invariants(#[case] seed: u64) {
    let mut rng = Lcg(seed);
    for _trial in 0..100 {
        let count = 2 + rng.gen_range(7);
        let mut base = BTreeMap::new();
        let mut target = BTreeMap::new();
        let mut current = BTreeMap::new();
        let mut frags = Vec::new();

        for i in 0..count {
            let dir = format!("m{i}");
            let path = format!("{dir}/f{i}.txt");
            let changed = i == 0 || rng.gen_range(4) != 0;
            base.insert(path.clone(), FileContent::from_text("base"));
            current.insert(path.clone(), FileContent::from_text("base"));
            target.insert(
                path.clone(),
                FileContent::from_text(if changed { "target" } else { "base" }),
            );

            let mut fb =
                PlanFragmentBuilder::new(format!("src-{i}")).node(format!("n{i}"), [path.as_str()]);
            let prio = match rng.gen_range(4) {
                0 => None,
                1 => Some(-20),
                2 => Some(0),
                _ => Some(30),
            };
            let stage_kind = match rng.gen_range(5) {
                0 => StageKind::SelfStage,
                1 => StageKind::Anchor,
                _ => StageKind::Absorbed,
            };
            let impact = match rng.gen_range(6) {
                0 => Impact::Repo,
                1 => Impact::Subtree,
                _ => Impact::None,
            };
            fb = fb.policy(
                path,
                FilePolicy {
                    impact,
                    stage: stage_kind,
                    priority: prio,
                    ..FilePolicy::default()
                },
            );
            for j in (i + 1)..count {
                if rng.gen_range(3) == 0 {
                    fb = fb.edge(format!("n{j}"), format!("n{i}"));
                }
            }
            frags.push(fb.build());
        }

        let snaps = Snapshots {
            base,
            target,
            current,
        };
        let expected_diff = snaps.diff_paths();
        let (graph, stages) = Planner::plan(
            &snaps,
            &frags,
            &IndexDelta::default(),
            &TrustedRegistry::new(),
            &ByLevelsSlicer,
        )
        .expect("acyclic random graph must plan cleanly");

        let mut rev_frags = frags;
        rev_frags.reverse();
        let (_, rev_stages) = Planner::plan(
            &snaps,
            &rev_frags,
            &IndexDelta::default(),
            &TrustedRegistry::new(),
            &ByLevelsSlicer,
        )
        .expect("reversed fragment order must succeed");
        assert_eq!(stages, rev_stages, "fragment merge must be commutative");

        let mut node_stage = BTreeMap::new();
        let mut seen_paths = BTreeSet::new();
        for (idx, st) in stages.iter().enumerate() {
            assert!(!st.nodes.is_empty());
            for n in &st.nodes {
                node_stage.insert(n.clone(), idx);
                if graph.node_policy[n].stage == StageKind::SelfStage {
                    assert_eq!(st.nodes.len(), 1, "SelfStage node must be isolated");
                }
            }
            for p in &st.paths {
                assert!(seen_paths.insert(p.clone()), "duplicate path across stages");
            }
        }
        assert_eq!(seen_paths, expected_diff, "every diff path covered once");
        assert!(stages.last().unwrap().gate, "last stage must be gated");

        for (u, deps) in &graph.deps {
            let su = node_stage[u];
            for v in deps {
                let sv = node_stage[v];
                assert!(sv < su, "dependency {v} ({sv}) must precede {u} ({su})");
            }
        }
    }
}
