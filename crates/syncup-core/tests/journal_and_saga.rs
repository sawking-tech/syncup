use std::fs;
use std::sync::Arc;

use rstest::rstest;
use syncup_core::{
    CoreError, FileJournalStore, GitRepo, PlanStore, ResolvedInput, RunSaga, RunState,
    RunStateDiagram, SnapshotSource, JOURNAL_SCHEMA_VERSION,
};

mod common;
use common::TempGitRepo;

#[rstest]
#[case(RunState::Merging, RunState::Adapting, false, true)]
#[case(RunState::Merging, RunState::ConflictedW3, false, true)]
#[case(RunState::Merging, RunState::Checking, false, false)]
#[case(RunState::Merging, RunState::PausedOnGate, false, false)]
#[case(RunState::Adapting, RunState::Checking, false, true)]
#[case(RunState::Adapting, RunState::ConflictedW6, false, true)]
#[case(RunState::Adapting, RunState::Merging, false, false)]
#[case(RunState::Checking, RunState::Committed, false, true)]
#[case(RunState::Checking, RunState::Advising, false, true)]
#[case(RunState::Checking, RunState::PausedOnGate, false, false)]
#[case(RunState::Advising, RunState::PausedOnGate, false, true)]
#[case(RunState::Advising, RunState::Committed, false, false)]
#[case(RunState::Committed, RunState::Merging, false, true)]
#[case(RunState::Committed, RunState::Checking, false, false)]
#[case(RunState::ConflictedW3, RunState::Adapting, false, false)]
#[case(RunState::ConflictedW6, RunState::Checking, false, false)]
#[case(RunState::PausedOnGate, RunState::Checking, false, false)]
#[case(RunState::ConflictedW3, RunState::Adapting, true, true)]
#[case(RunState::ConflictedW3, RunState::Checking, true, false)]
#[case(RunState::ConflictedW6, RunState::Checking, true, true)]
#[case(RunState::ConflictedW6, RunState::Adapting, true, false)]
#[case(RunState::PausedOnGate, RunState::Checking, true, true)]
#[case(RunState::PausedOnGate, RunState::Committed, true, false)]
fn run_state_diagram_enforces_transitions(
    #[case] from: RunState,
    #[case] to: RunState,
    #[case] from_outside: bool,
    #[case] expected: bool,
) {
    assert_eq!(
        RunStateDiagram::allows(from, to, from_outside),
        expected,
        "transition {from:?} -> {to:?} (from_outside={from_outside})"
    );
}

#[derive(Clone, Copy)]
enum JournalRejection {
    NonMergingStartState,
    CorruptJson,
    UnsupportedSchema,
    MissingDirectoryInput,
    MissingExternalGitCommit,
}

#[rstest]
#[case(JournalRejection::NonMergingStartState)]
#[case(JournalRejection::CorruptJson)]
#[case(JournalRejection::UnsupportedSchema)]
#[case(JournalRejection::MissingDirectoryInput)]
#[case(JournalRejection::MissingExternalGitCommit)]
fn journal_and_saga_reject_corrupt_or_missing_state(#[case] case: JournalRejection) {
    let repo = TempGitRepo::new(&[("README.md", b"init\n")]);
    let snap_dir = tempfile::tempdir().unwrap();
    fs::write(snap_dir.path().join("f0.txt"), b"v1\n").unwrap();

    let git = GitRepo::new(repo.path());
    let store = Arc::new(FileJournalStore);
    let saga = RunSaga::new(store.clone());

    let base_ref =
        ResolvedInput::resolve(&SnapshotSource::Directory(snap_dir.path().into()), &git).unwrap();
    let target_ref =
        ResolvedInput::resolve(&SnapshotSource::Directory(snap_dir.path().into()), &git).unwrap();

    match case {
        JournalRejection::NonMergingStartState => {
            let mut bad = common::sample_plan("main", base_ref, target_ref, 1);
            bad.state = RunState::Checking;
            assert!(matches!(
                saga.start(&git, bad),
                Err(CoreError::InvalidStateTransition { .. })
            ));
        }
        JournalRejection::CorruptJson => {
            let plan_file = store.plan_path(&git).unwrap().unwrap();
            fs::create_dir_all(plan_file.parent().unwrap()).unwrap();
            fs::write(&plan_file, b"{not valid json").unwrap();
            assert!(matches!(saga.load(&git), Err(CoreError::Journal(_))));
        }
        JournalRejection::UnsupportedSchema => {
            let plan_file = store.plan_path(&git).unwrap().unwrap();
            fs::create_dir_all(plan_file.parent().unwrap()).unwrap();
            let mut future = common::sample_plan("main", base_ref, target_ref, 1);
            future.schema_version = JOURNAL_SCHEMA_VERSION + 99;
            fs::write(&plan_file, serde_json::to_vec(&future).unwrap()).unwrap();
            assert!(matches!(saga.load(&git), Err(CoreError::Journal(_))));
        }
        JournalRejection::MissingDirectoryInput => {
            let missing_dir = tempfile::tempdir().unwrap();
            let resolved =
                ResolvedInput::resolve(&SnapshotSource::Directory(missing_dir.path().into()), &git)
                    .unwrap();
            drop(missing_dir);
            assert!(matches!(
                resolved.verify_exists(&git, "target"),
                Err(CoreError::Journal(_))
            ));
        }
        JournalRejection::MissingExternalGitCommit => {
            let ext = TempGitRepo::new(&[("a.txt", b"1\n")]);
            let sha = ext.head_sha();
            let resolved = ResolvedInput::resolve(
                &SnapshotSource::GitRef {
                    repo: ext.path().into(),
                    rev: sha,
                },
                &git,
            )
            .unwrap();
            assert!(resolved.verify_exists(&git, "target").is_ok());
            drop(ext);
            assert!(matches!(
                resolved.verify_exists(&git, "target"),
                Err(CoreError::Journal(_))
            ));
        }
    }
}

#[test]
fn journal_store_and_saga_isolate_branches_and_cleanup_on_completion() {
    let repo = TempGitRepo::new(&[("README.md", b"init\n")]);
    let snap_dir = tempfile::tempdir().unwrap();
    fs::write(snap_dir.path().join("f0.txt"), b"v1\n").unwrap();

    let git = GitRepo::new(repo.path());
    let store = Arc::new(FileJournalStore);
    let saga = RunSaga::new(store.clone());

    let base_ref =
        ResolvedInput::resolve(&SnapshotSource::Directory(snap_dir.path().into()), &git).unwrap();
    let target_ref =
        ResolvedInput::resolve(&SnapshotSource::Directory(snap_dir.path().into()), &git).unwrap();

    let plan = saga
        .start(&git, common::sample_plan("main", base_ref, target_ref, 2))
        .unwrap();
    let plan_file = store.plan_path(&git).unwrap().unwrap();
    assert!(plan_file.exists());
    assert!(plan_file
        .to_string_lossy()
        .replace('\\', "/")
        .contains(".syncup/plans/main."));

    let exclude = fs::read_to_string(git.git_dir().unwrap().join("info/exclude")).unwrap();
    assert!(exclude.lines().any(|l| l.trim() == ".syncup/"));

    // Branch isolation: switching to another branch hides `main`'s journal.
    repo.git(&["checkout", "-b", "other/branch"]);
    assert!(saga.load(&git).unwrap().is_none());

    // Switch back to main and drive two stages to completion.
    repo.git(&["checkout", "main"]);
    let loaded = saga.load(&git).unwrap().unwrap();
    assert_eq!(loaded, plan);

    let s0 = saga
        .transition(&git, loaded, RunState::Adapting, false, None)
        .unwrap();
    let s0 = saga
        .transition(&git, s0, RunState::Checking, false, None)
        .unwrap();
    let s0 = saga
        .transition(&git, s0, RunState::Committed, false, None)
        .unwrap();
    let stage1 = saga.advance_after_commit(&git, s0).unwrap().unwrap();
    assert_eq!(stage1.current_stage, 1);
    assert_eq!(stage1.state, RunState::Merging);

    let s1 = saga
        .transition(&git, stage1, RunState::Adapting, false, None)
        .unwrap();
    let s1 = saga
        .transition(&git, s1, RunState::Checking, false, None)
        .unwrap();
    let s1 = saga
        .transition(&git, s1, RunState::Committed, false, None)
        .unwrap();
    assert!(saga.advance_after_commit(&git, s1).unwrap().is_none());
    assert!(!plan_file.exists());
}
