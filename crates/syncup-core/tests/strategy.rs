use std::sync::Arc;

use rstest::rstest;
use syncup_core::{
    AutoThreeWayStrategy, CoreError, FileContent, FilePolicy, GeneratedStrategy,
    ManualOnlyStrategy, MergeDecision, MergeInput, MergeMode, MergeStrategy, PreserveUserStrategy,
    StrategyRegistry, StructuralStrategy,
};

mod common;
use common::TempGitRepo;

fn content_opt(val: Option<&'static [u8]>) -> Option<FileContent> {
    val.map(FileContent::from_bytes)
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum ExpectedDecision {
    Noop,
    WriteTarget,
    Delete,
    Held,
}

fn assert_decision_kind(
    dec: &MergeDecision,
    expected: ExpectedDecision,
    target: Option<&FileContent>,
) {
    match expected {
        ExpectedDecision::Noop => {
            assert!(dec.write.is_none() && !dec.delete && !dec.conflict && !dec.held);
        }
        ExpectedDecision::WriteTarget => {
            assert_eq!(dec.write.as_ref(), target);
            assert!(!dec.delete && !dec.conflict && !dec.held);
        }
        ExpectedDecision::Delete => {
            assert!(dec.delete && !dec.conflict && !dec.held);
        }
        ExpectedDecision::Held => {
            assert!(dec.held && dec.write.is_none() && !dec.delete && !dec.conflict);
        }
    }
}

#[rstest]
#[case(Some(b"base".as_slice()), Some(b"target".as_slice()), Some(b"local".as_slice()), true, ExpectedDecision::Noop)]
#[case(None, Some(b"target".as_slice()), None, false, ExpectedDecision::WriteTarget)]
#[case(Some(b"base".as_slice()), None, Some(b"local".as_slice()), true, ExpectedDecision::Noop)]
#[case(Some(b"base".as_slice()), Some(b"target".as_slice()), None, true, ExpectedDecision::Noop)]
fn preserve_user_strategy_matrix(
    #[case] base: Option<&'static [u8]>,
    #[case] target: Option<&'static [u8]>,
    #[case] current: Option<&'static [u8]>,
    #[case] force: bool,
    #[case] expected: ExpectedDecision,
) {
    let repo = TempGitRepo::new(&[]);
    let git = syncup_core::GitRepo::new(repo.path());
    let base_c = content_opt(base);
    let target_c = content_opt(target);
    let current_c = content_opt(current);
    let pol = FilePolicy::default();

    let dec = PreserveUserStrategy
        .apply(&MergeInput {
            path: "a.txt",
            policy: &pol,
            base: base_c.as_ref(),
            target: target_c.as_ref(),
            current: current_c.as_ref(),
            force,
            git: &git,
        })
        .unwrap();
    assert_decision_kind(&dec, expected, target_c.as_ref());
}

#[rstest]
#[case(Some(b"base".as_slice()), Some(b"target".as_slice()), Some(b"local".as_slice()), ExpectedDecision::WriteTarget)]
#[case(Some(b"base".as_slice()), Some(b"target".as_slice()), Some(b"target".as_slice()), ExpectedDecision::Noop)]
#[case(Some(b"base".as_slice()), None, Some(b"local".as_slice()), ExpectedDecision::Delete)]
#[case(Some(b"base".as_slice()), None, None, ExpectedDecision::Noop)]
fn generated_strategy_matrix(
    #[case] base: Option<&'static [u8]>,
    #[case] target: Option<&'static [u8]>,
    #[case] current: Option<&'static [u8]>,
    #[case] expected: ExpectedDecision,
) {
    let repo = TempGitRepo::new(&[]);
    let git = syncup_core::GitRepo::new(repo.path());
    let base_c = content_opt(base);
    let target_c = content_opt(target);
    let current_c = content_opt(current);
    let pol = FilePolicy::default();

    let dec = GeneratedStrategy
        .apply(&MergeInput {
            path: "gen.txt",
            policy: &pol,
            base: base_c.as_ref(),
            target: target_c.as_ref(),
            current: current_c.as_ref(),
            force: false,
            git: &git,
        })
        .unwrap();
    assert_decision_kind(&dec, expected, target_c.as_ref());
}

#[rstest]
#[case(Some(b"base".as_slice()), Some(b"target".as_slice()), Some(b"local".as_slice()), ExpectedDecision::Held)]
#[case(Some(b"base".as_slice()), Some(b"target".as_slice()), Some(b"target".as_slice()), ExpectedDecision::Noop)]
#[case(Some(b"same".as_slice()), Some(b"same".as_slice()), Some(b"local".as_slice()), ExpectedDecision::Noop)]
#[case(Some(b"base".as_slice()), None, Some(b"local".as_slice()), ExpectedDecision::Held)]
#[case(Some(b"base".as_slice()), None, None, ExpectedDecision::Noop)]
fn manual_only_strategy_matrix(
    #[case] base: Option<&'static [u8]>,
    #[case] target: Option<&'static [u8]>,
    #[case] current: Option<&'static [u8]>,
    #[case] expected: ExpectedDecision,
) {
    let repo = TempGitRepo::new(&[]);
    let git = syncup_core::GitRepo::new(repo.path());
    let base_c = content_opt(base);
    let target_c = content_opt(target);
    let current_c = content_opt(current);
    let pol = FilePolicy {
        merge: MergeMode::ManualOnly,
        adapt_on_manual: true,
        ..FilePolicy::default()
    };

    let dec = ManualOnlyStrategy
        .apply(&MergeInput {
            path: "m.txt",
            policy: &pol,
            base: base_c.as_ref(),
            target: target_c.as_ref(),
            current: current_c.as_ref(),
            force: true,
            git: &git,
        })
        .unwrap();
    assert_decision_kind(&dec, expected, target_c.as_ref());
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum AutoOutcomeKind {
    Noop,
    WriteExact(&'static [u8]),
    Delete,
    Conflict,
}

#[rstest]
// Both-added: identical -> Noop, distinct -> Conflict, forced -> target
#[case(None, Some(b"same\n".as_slice()), Some(b"same\n".as_slice()), false, true, AutoOutcomeKind::Noop)]
#[case(None, Some(b"from-t\n".as_slice()), Some(b"from-u\n".as_slice()), false, true, AutoOutcomeKind::Conflict)]
#[case(None, Some(b"from-t\n".as_slice()), Some(b"from-u\n".as_slice()), true, true, AutoOutcomeKind::WriteExact(b"from-t\n"))]
// Target deleted: unchanged local -> Delete, modified local -> Conflict, forced -> Delete
#[case(Some(b"v1\n".as_slice()), None, Some(b"v1\n".as_slice()), false, true, AutoOutcomeKind::Delete)]
#[case(Some(b"v1\n".as_slice()), None, Some(b"edited\n".as_slice()), false, true, AutoOutcomeKind::Conflict)]
#[case(Some(b"v1\n".as_slice()), None, Some(b"edited\n".as_slice()), true, true, AutoOutcomeKind::Delete)]
// Delete/Modify (deleted locally): unchanged upstream -> Noop, modified upstream -> Conflict, forced -> restore target
#[case(Some(b"v1\n".as_slice()), Some(b"v1\n".as_slice()), None, false, true, AutoOutcomeKind::Noop)]
#[case(Some(b"v1\n".as_slice()), Some(b"v2\n".as_slice()), None, false, true, AutoOutcomeKind::Conflict)]
#[case(Some(b"v1\n".as_slice()), Some(b"v2\n".as_slice()), None, true, true, AutoOutcomeKind::WriteExact(b"v2\n"))]
// 3-way text: fast-forward, disjoint clean merge, conflict honoring allow_force=false, binary forced vs conflicted
#[case(Some(b"v1\n".as_slice()), Some(b"v2\n".as_slice()), Some(b"v1\n".as_slice()), false, true, AutoOutcomeKind::WriteExact(b"v2\n"))]
#[case(Some(b"a\nb\nc\n".as_slice()), Some(b"t\nb\nc\n".as_slice()), Some(b"a\nb\nu\n".as_slice()), false, true, AutoOutcomeKind::WriteExact(b"t\nb\nu\n"))]
#[case(Some(b"a\nb\nc\n".as_slice()), Some(b"a\nt\nc\n".as_slice()), Some(b"a\nu\nc\n".as_slice()), true, false, AutoOutcomeKind::Conflict)]
#[case(Some(b"\x00\x01".as_slice()), Some(b"\x00\x02".as_slice()), Some(b"\x00\x03".as_slice()), false, true, AutoOutcomeKind::Conflict)]
#[case(Some(b"\x00\x01".as_slice()), Some(b"\x00\x02".as_slice()), Some(b"\x00\x03".as_slice()), true, true, AutoOutcomeKind::WriteExact(b"\x00\x02"))]
fn auto_three_way_strategy_matrix(
    #[case] base: Option<&'static [u8]>,
    #[case] target: Option<&'static [u8]>,
    #[case] current: Option<&'static [u8]>,
    #[case] force: bool,
    #[case] allow_force: bool,
    #[case] expected: AutoOutcomeKind,
) {
    let repo = TempGitRepo::new(&[]);
    let git = syncup_core::GitRepo::new(repo.path());
    let base_c = content_opt(base);
    let target_c = content_opt(target);
    let current_c = content_opt(current);
    let pol = FilePolicy {
        allow_force,
        ..FilePolicy::default()
    };

    let dec = AutoThreeWayStrategy
        .apply(&MergeInput {
            path: "file.txt",
            policy: &pol,
            base: base_c.as_ref(),
            target: target_c.as_ref(),
            current: current_c.as_ref(),
            force,
            git: &git,
        })
        .unwrap();

    match expected {
        AutoOutcomeKind::Noop => {
            assert!(dec.write.is_none() && !dec.delete && !dec.conflict);
        }
        AutoOutcomeKind::WriteExact(bytes) => {
            assert!(!dec.conflict && !dec.delete);
            assert_eq!(dec.write.as_ref().unwrap().to_bytes(), bytes);
        }
        AutoOutcomeKind::Delete => {
            assert!(dec.delete && !dec.conflict);
        }
        AutoOutcomeKind::Conflict => {
            assert!(dec.conflict);
        }
    }
}

#[test]
fn strategy_registry_delegates_structural_fallback_and_supports_custom_registration() {
    let repo = TempGitRepo::new(&[]);
    let git = syncup_core::GitRepo::new(repo.path());
    let base = FileContent::from_text("base");
    let target = FileContent::from_text("target");
    let current = FileContent::from_text("base");
    let pol = FilePolicy::default();

    let structural_fallback = StructuralStrategy
        .apply(&MergeInput {
            path: "a.csproj",
            policy: &pol,
            base: Some(&base),
            target: Some(&target),
            current: Some(&current),
            force: false,
            git: &git,
        })
        .unwrap();
    assert_eq!(structural_fallback.write, Some(target.clone()));

    struct CustomMarkerStrategy;
    impl MergeStrategy for CustomMarkerStrategy {
        fn apply(&self, input: &MergeInput<'_>) -> Result<MergeDecision, CoreError> {
            Ok(MergeDecision::write(
                FileContent::from_text(format!("custom:{}", input.path)),
                "custom",
            ))
        }
    }

    let mut reg = StrategyRegistry::new();
    reg.register(MergeMode::Structural, Arc::new(CustomMarkerStrategy));
    let out = reg
        .strategy_for(MergeMode::Structural)
        .apply(&MergeInput {
            path: "proj.csproj",
            policy: &pol,
            base: Some(&base),
            target: Some(&target),
            current: Some(&current),
            force: false,
            git: &git,
        })
        .unwrap();
    assert_eq!(
        out.write,
        Some(FileContent::from_text("custom:proj.csproj"))
    );
}
