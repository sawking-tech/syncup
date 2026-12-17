use rstest::rstest;

use syncup_core::{DiffKind, FileClass, FileContent, FilePolicy, Impact, MergeMode, StageKind};

mod common;

#[rstest]
#[case(
    " Composable ",
    FileClass::Composable,
    StageKind::Anchor,
    MergeMode::Structural,
    false,
    true
)]
#[case(
    "structural-aggregator",
    FileClass::StructuralAggregator,
    StageKind::Absorbed,
    MergeMode::Generated,
    false,
    true
)]
#[case(
    "cascading",
    FileClass::Cascading,
    StageKind::SelfStage,
    MergeMode::ManualOnly,
    false,
    true
)]
#[case(
    "mergeable",
    FileClass::Mergeable,
    StageKind::Absorbed,
    MergeMode::Auto,
    true,
    false
)]
#[case(
    "atomic",
    FileClass::Atomic,
    StageKind::SelfStage,
    MergeMode::ManualOnly,
    false,
    true
)]
#[case(
    "opaque",
    FileClass::Opaque,
    StageKind::SelfStage,
    MergeMode::ManualOnly,
    false,
    true
)]
#[case(
    "custom-unknown",
    FileClass::Opaque,
    StageKind::SelfStage,
    MergeMode::ManualOnly,
    false,
    true
)]
fn file_class_presets_and_unknown_fallback(
    #[case] preset: &str,
    #[case] expected_class: FileClass,
    #[case] stage: StageKind,
    #[case] merge: MergeMode,
    #[case] allow_force: bool,
    #[case] gate: bool,
) {
    let class = FileClass::from_preset_name(preset);
    assert_eq!(class, expected_class);
    let pol = class.default_policy();
    assert_eq!(pol.stage, stage);
    assert_eq!(pol.merge, merge);
    assert_eq!(pol.allow_force, allow_force);
    assert_eq!(pol.gate, gate);
}

#[test]
fn file_policy_join_satisfies_semilattice_laws() {
    let samples = [
        FilePolicy::default(),
        FilePolicy {
            impact: Impact::Subtree,
            stage: StageKind::Anchor,
            merge: MergeMode::Structural,
            gate: true,
            allow_force: false,
            priority: Some(25),
            adapt_on_manual: true,
        },
        FilePolicy {
            impact: Impact::Repo,
            stage: StageKind::SelfStage,
            merge: MergeMode::ManualOnly,
            gate: false,
            allow_force: true,
            priority: Some(-10),
            adapt_on_manual: false,
        },
        FilePolicy {
            impact: Impact::None,
            stage: StageKind::Absorbed,
            merge: MergeMode::PreserveUser,
            gate: true,
            allow_force: false,
            priority: None,
            adapt_on_manual: true,
        },
        FilePolicy {
            impact: Impact::Subtree,
            stage: StageKind::SelfStage,
            merge: MergeMode::Generated,
            gate: false,
            allow_force: true,
            priority: Some(0),
            adapt_on_manual: false,
        },
    ];

    for a in &samples {
        assert_eq!(a.join(a), *a, "idempotence failed for {a:?}");
        for b in &samples {
            assert_eq!(a.join(b), b.join(a), "commutativity failed");
            for c in &samples {
                assert_eq!(
                    a.join(b).join(c),
                    a.join(&b.join(c)),
                    "associativity failed"
                );
            }
        }
    }
}

#[rstest]
#[case(None, Some(25), Some(25))]
#[case(Some(-10), Some(25), Some(25))]
#[case(Some(-10), None, Some(-10))]
#[case(None, None, None)]
fn file_policy_join_priority_and_booleans(
    #[case] p_a: Option<i32>,
    #[case] p_b: Option<i32>,
    #[case] expected_prio: Option<i32>,
) {
    let a = FilePolicy {
        priority: p_a,
        allow_force: true,
        adapt_on_manual: false,
        ..FilePolicy::default()
    };
    let b = FilePolicy {
        priority: p_b,
        allow_force: false,
        adapt_on_manual: true,
        ..FilePolicy::default()
    };
    let joined = a.join(&b);
    assert_eq!(joined.priority, expected_prio);
    assert!(!joined.allow_force, "allow_force joins with AND");
    assert!(!joined.adapt_on_manual, "adapt_on_manual joins with AND");
    assert!(
        FilePolicy {
            adapt_on_manual: true,
            ..a
        }
        .join(&b)
        .adapt_on_manual
    );
}

#[rstest]
#[case("add.txt", Some(DiffKind::Add))]
#[case("upd.txt", Some(DiffKind::Update))]
#[case("del.txt", Some(DiffKind::Delete))]
#[case("kept.txt", None)]
fn snapshots_classify_diff_kind(#[case] path: &str, #[case] expected: Option<DiffKind>) {
    let snaps = syncup_core::Snapshots {
        base: common::text_map(&[("kept.txt", "1"), ("del.txt", "old"), ("upd.txt", "v1")]),
        target: syncup_core::Snapshots {
            base: Default::default(),
            target: common::text_map(&[("kept.txt", "1"), ("add.txt", "new"), ("upd.txt", "v2")]),
            current: Default::default(),
        }
        .target,
        current: common::text_map(&[("kept.txt", "1"), ("del.txt", "old"), ("upd.txt", "v1")]),
    };
    assert_eq!(snaps.diff_kind(path), expected);
}

#[rstest]
#[case(b"hello\n".as_slice(), false, false, false)]
#[case(b"\xEF\xBB\xBFhello\r\n".as_slice(), false, true, true)]
#[case(b"\x00\x01\x02".as_slice(), true, false, false)]
#[case(&[0xFF, 0xFE, 0xFD], true, false, false)]
fn file_content_preserves_text_metadata_and_binary_flag(
    #[case] bytes: &[u8],
    #[case] expect_binary: bool,
    #[case] expect_bom: bool,
    #[case] expect_crlf: bool,
) {
    let content = FileContent::from_bytes(bytes);
    assert_eq!(content.is_binary(), expect_binary);
    assert_eq!(content.to_bytes(), bytes);
    if let FileContent::Text { bom, crlf, .. } = content {
        assert_eq!(bom, expect_bom);
        assert_eq!(crlf, expect_crlf);
    }
}

#[rstest]
#[case(None, Some("t"), Some("u"), true)]
#[case(None, Some("same"), Some("same"), false)]
#[case(Some("b"), Some("t"), Some("u"), true)]
#[case(Some("b"), Some("t"), Some("b"), false)]
#[case(Some("b"), None, Some("u"), true)]
#[case(Some("b"), None, Some("b"), false)]
#[case(Some("b"), Some("t"), None, true)]
#[case(Some("b"), Some("b"), None, false)]
fn snapshots_detect_both_changed_cases(
    #[case] base: Option<&str>,
    #[case] target: Option<&str>,
    #[case] current: Option<&str>,
    #[case] expected: bool,
) {
    let mut snaps = syncup_core::Snapshots::default();
    if let Some(b) = base {
        snaps.base.insert("f.txt".into(), FileContent::from_text(b));
    }
    if let Some(t) = target {
        snaps
            .target
            .insert("f.txt".into(), FileContent::from_text(t));
    }
    if let Some(c) = current {
        snaps
            .current
            .insert("f.txt".into(), FileContent::from_text(c));
    }
    assert_eq!(snaps.is_both_changed("f.txt"), expected);
}
