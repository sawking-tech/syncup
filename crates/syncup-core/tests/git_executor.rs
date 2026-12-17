use std::fs;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use rstest::rstest;
use syncup_core::{
    ApplyOptions, CoreError, Engine, ExitCode, FilePolicy, FnSlicer, MergeMode, OpOutcome, Phase,
    PlanFragmentBuilder, RunState, SnapshotSource, StageKind, TrustedRegistry,
};

mod common;
use common::TempGitRepo;

#[derive(Clone, Copy)]
enum PreconditionCase {
    DirtyWorktreeRejected,
    NotAGitRepo,
    DetachedHeadRejected,
    ContinueWithoutActiveRun,
    AbortWhenIdle,
    EmptyDiffNoCommits,
    AlreadyActiveRunRejected,
}

#[rstest]
#[case(PreconditionCase::DirtyWorktreeRejected)]
#[case(PreconditionCase::NotAGitRepo)]
#[case(PreconditionCase::DetachedHeadRejected)]
#[case(PreconditionCase::ContinueWithoutActiveRun)]
#[case(PreconditionCase::AbortWhenIdle)]
#[case(PreconditionCase::EmptyDiffNoCommits)]
#[case(PreconditionCase::AlreadyActiveRunRejected)]
fn engine_preconditions_and_idle_states(#[case] case: PreconditionCase) {
    let base_dir = tempfile::tempdir().unwrap();
    let target_dir = tempfile::tempdir().unwrap();

    match case {
        PreconditionCase::DirtyWorktreeRejected => {
            let repo = TempGitRepo::new(&[("a.txt", b"v1\n")]);
            repo.write_file("dirty.txt", b"untracked");
            let engine = Engine::builder(repo.path()).build();
            let err = engine
                .apply(&ApplyOptions::new(
                    SnapshotSource::Directory(base_dir.path().into()),
                    SnapshotSource::Directory(target_dir.path().into()),
                ))
                .unwrap_err();
            assert!(matches!(err, CoreError::Git(_)));
        }
        PreconditionCase::NotAGitRepo => {
            let non_git = tempfile::tempdir().unwrap();
            let engine = Engine::builder(non_git.path()).build();
            assert!(!engine.status().unwrap().active);
            assert!(matches!(
                engine.apply(&ApplyOptions::new(
                    SnapshotSource::Directory(base_dir.path().into()),
                    SnapshotSource::Directory(target_dir.path().into()),
                )),
                Err(CoreError::Git(_))
            ));
        }
        PreconditionCase::DetachedHeadRejected => {
            let repo = TempGitRepo::new(&[("a.txt", b"v1\n")]);
            repo.git(&["checkout", "--detach"]);
            let engine = Engine::builder(repo.path()).build();
            assert!(!engine.status().unwrap().active);
            assert!(matches!(
                engine.apply(&ApplyOptions::new(
                    SnapshotSource::Directory(base_dir.path().into()),
                    SnapshotSource::Directory(target_dir.path().into()),
                )),
                Err(CoreError::Git(_))
            ));
            assert!(matches!(
                engine.continue_run(false, 3),
                Err(CoreError::Git(_))
            ));
        }
        PreconditionCase::ContinueWithoutActiveRun => {
            let repo = TempGitRepo::new(&[("a.txt", b"v1\n")]);
            let engine = Engine::builder(repo.path()).build();
            assert!(matches!(
                engine.continue_run(false, 3),
                Err(CoreError::Journal(_))
            ));
        }
        PreconditionCase::AbortWhenIdle => {
            let repo = TempGitRepo::new(&[("a.txt", b"v1\n")]);
            let engine = Engine::builder(repo.path()).build();
            assert!(!engine.abort().unwrap());
            assert!(!engine.status().unwrap().active);
        }
        PreconditionCase::EmptyDiffNoCommits => {
            common::write_tree(base_dir.path(), &[("same.txt", b"1\n")]);
            common::write_tree(target_dir.path(), &[("same.txt", b"1\n")]);
            let repo = TempGitRepo::new(&[("same.txt", b"1\n")]);
            let head_before = repo.head_sha();
            let engine = Engine::builder(repo.path()).build();
            let out = engine
                .apply(&ApplyOptions::new(
                    SnapshotSource::Directory(base_dir.path().into()),
                    SnapshotSource::Directory(target_dir.path().into()),
                ))
                .unwrap();
            assert_eq!(out.exit_code, ExitCode::Success);
            assert_eq!(out.total_stages, 0);
            assert!(out.committed_shas.is_empty());
            assert_eq!(repo.head_sha(), head_before);
        }
        PreconditionCase::AlreadyActiveRunRejected => {
            common::write_tree(base_dir.path(), &[("core.txt", b"1\n2\n3\n")]);
            common::write_tree(target_dir.path(), &[("core.txt", b"1\ntarget\n3\n")]);
            let repo = TempGitRepo::new(&[("core.txt", b"1\nuser\n3\n")]);
            let frag = PlanFragmentBuilder::new("p")
                .node("c", ["core.txt"])
                .build();
            let engine = Engine::builder(repo.path()).fragment(frag).build();
            let paused = engine
                .apply(&ApplyOptions::new(
                    SnapshotSource::Directory(base_dir.path().into()),
                    SnapshotSource::Directory(target_dir.path().into()),
                ))
                .unwrap();
            assert_eq!(paused.exit_code, ExitCode::Conflict);
            let second = engine.apply(&ApplyOptions::new(
                SnapshotSource::Directory(base_dir.path().into()),
                SnapshotSource::Directory(target_dir.path().into()),
            ));
            assert!(matches!(second, Err(CoreError::Journal(_))));
        }
    }
}

#[rstest]
#[case(false)]
#[case(true)]
fn multi_stage_apply_and_plan_commit_stages_in_order(#[case] use_git_ref: bool) {
    let base_dir = tempfile::tempdir().unwrap();
    let target_dir = tempfile::tempdir().unwrap();
    let upstream = TempGitRepo::new(&[("foundation.txt", b"v1\n"), ("app.txt", b"v1\n")]);
    let v1_sha = upstream.head_sha();
    upstream.write_file("foundation.txt", b"v2\n");
    upstream.write_file("app.txt", b"v2\n");
    upstream.git(&["add", "-A"]);
    upstream.git(&["commit", "-m", "v2"]);
    let v2_sha = upstream.head_sha();

    common::write_tree(
        base_dir.path(),
        &[("foundation.txt", b"v1\n"), ("app.txt", b"v1\n")],
    );
    common::write_tree(
        target_dir.path(),
        &[("foundation.txt", b"v2\n"), ("app.txt", b"v2\n")],
    );
    let repo = TempGitRepo::new(&[("foundation.txt", b"v1\n"), ("app.txt", b"v1\n")]);

    let (base_src, target_src) = if use_git_ref {
        (
            SnapshotSource::GitRef {
                repo: upstream.path().into(),
                rev: v1_sha,
            },
            SnapshotSource::GitRef {
                repo: upstream.path().into(),
                rev: v2_sha,
            },
        )
    } else {
        (
            SnapshotSource::Directory(base_dir.path().into()),
            SnapshotSource::Directory(target_dir.path().into()),
        )
    };

    let frag = PlanFragmentBuilder::new("plugin")
        .node("foundation", ["foundation.txt"])
        .node("app", ["app.txt"])
        .edge("app", "foundation")
        .build();
    let engine = Engine::builder(repo.path())
        .slicer(Arc::new(FnSlicer(|g: &syncup_core::FullGraph| {
            syncup_core::slice_by_levels(g)
        })))
        .fragment(frag)
        .build();

    let (graph, planned, _) = engine.plan(&base_src, &target_src).unwrap();
    assert_eq!(graph.node_paths.len(), 2);
    assert_eq!(planned.len(), 2);

    let out = engine
        .apply(&ApplyOptions::new(base_src, target_src))
        .unwrap();
    assert_eq!(out.exit_code, ExitCode::Success);
    assert_eq!(out.stages_completed, 2);
    assert_eq!(out.total_stages, 2);
    assert_eq!(out.committed_shas.len(), 2);

    let log = repo.git(&["log", "--oneline"]);
    let lines: Vec<&str> = log.lines().collect();
    assert_eq!(lines.len(), 3);
    assert!(lines[0].contains("syncup stage 1: app"));
    assert!(lines[1].contains("syncup stage 0: foundation"));
    assert!(!engine.status().unwrap().active);
}

#[test]
fn w3_conflict_respects_allow_force_false_and_resumes_into_merge_commit() {
    let base_dir = tempfile::tempdir().unwrap();
    let target_dir = tempfile::tempdir().unwrap();
    common::write_tree(base_dir.path(), &[("core.txt", b"line1\nline2\nline3\n")]);
    common::write_tree(
        target_dir.path(),
        &[("core.txt", b"line1\ntarget-line2\nline3\n")],
    );
    let repo = TempGitRepo::new(&[("core.txt", b"line1\nuser-line2\nline3\n")]);

    let frag = PlanFragmentBuilder::new("strict")
        .node("core", ["core.txt"])
        .policy(
            "core.txt",
            FilePolicy {
                allow_force: false,
                ..FilePolicy::default()
            },
        )
        .build();

    let engine = Engine::builder(repo.path()).fragment(frag).build();
    let mut opts = ApplyOptions::new(
        SnapshotSource::Directory(base_dir.path().into()),
        SnapshotSource::Directory(target_dir.path().into()),
    );
    opts.force = true; // Must NOT bypass allow_force=false.

    let paused = engine.apply(&opts).unwrap();
    assert_eq!(paused.exit_code, ExitCode::Conflict);
    assert_eq!(paused.state, Some(RunState::ConflictedW3));
    assert_eq!(paused.conflicts, vec!["core.txt"]);

    let porcelain = repo.git(&["status", "--porcelain"]);
    assert!(porcelain.contains("UU core.txt"), "porcelain: {porcelain}");
    let disk = repo.read_string("core.txt");
    assert!(
        disk.contains("<<<<<<<") && disk.contains("user-line2") && disk.contains("target-line2")
    );

    // Unresolved --continue stays Conflicted(W3).
    assert_eq!(
        engine.continue_run(true, 3).unwrap().exit_code,
        ExitCode::Conflict
    );

    repo.write_file("core.txt", b"line1\nresolved-line2\nline3\n");
    repo.git(&["add", "core.txt"]);

    let resumed = engine.continue_run(false, 3).unwrap();
    assert_eq!(resumed.exit_code, ExitCode::Success);
    assert_eq!(resumed.committed_shas.len(), 1);
    assert!(!engine.status().unwrap().active);

    let parents = repo.git(&["rev-list", "--parents", "-n", "1", "HEAD"]);
    assert_eq!(parents.split_whitespace().count(), 3);
}

#[test]
fn w1_w6_lifecycle_runs_hooks_pauses_in_w6_and_skips_re_adapt_on_continue() {
    let base_dir = tempfile::tempdir().unwrap();
    let target_dir = tempfile::tempdir().unwrap();
    common::write_tree(base_dir.path(), &[("manual.txt", b"a\nb\nc\n")]);
    common::write_tree(
        target_dir.path(),
        &[("manual.txt", b"a\ntarget-changed\nc\n")],
    );
    let repo = TempGitRepo::new(&[("manual.txt", b"a\nlocal-manual\nc\n")]);

    let preflight_calls = Arc::new(AtomicUsize::new(0));
    let premerge_saw_backup = Arc::new(AtomicUsize::new(0));
    let adapt_calls = Arc::new(AtomicUsize::new(0));

    let preflight_ref = Arc::clone(&preflight_calls);
    let premerge_ref = Arc::clone(&premerge_saw_backup);
    let adapt_ref = Arc::clone(&adapt_calls);

    let mut reg = TrustedRegistry::new();
    reg.register_fn("hook-preflight", move |_| {
        preflight_ref.fetch_add(1, Ordering::SeqCst);
        Ok(OpOutcome::ok())
    });
    reg.register_fn("hook-premerge", move |ctx| {
        if ctx
            .pre_merge_temp_dir
            .is_some_and(|d| d.join("manual.txt").exists())
        {
            premerge_ref.fetch_add(1, Ordering::SeqCst);
        }
        Ok(OpOutcome::ok())
    });
    reg.register_fn("adapt-manual", move |ctx| {
        adapt_ref.fetch_add(1, Ordering::SeqCst);
        let pdir = ctx.proposal_dir.expect("W6 must provide proposal_dir");
        fs::write(pdir.join("manual.txt"), b"a\nadapted-proposal\nc\n")?;
        Ok(OpOutcome::applied("wrote proposal for manual.txt"))
    });

    let frag = PlanFragmentBuilder::new("manual")
        .node("man", ["manual.txt"])
        .policy(
            "man",
            FilePolicy {
                stage: StageKind::SelfStage,
                merge: MergeMode::ManualOnly,
                adapt_on_manual: true,
                allow_force: false,
                ..FilePolicy::default()
            },
        )
        .op("man", Phase::Preflight, "hook-preflight")
        .op("man", Phase::PreMerge, "hook-premerge")
        .op("man", Phase::Adapt, "adapt-manual")
        .build();

    let engine = Engine::builder(repo.path())
        .registry(reg)
        .fragment(frag)
        .build();

    let paused = engine
        .apply(&ApplyOptions::new(
            SnapshotSource::Directory(base_dir.path().into()),
            SnapshotSource::Directory(target_dir.path().into()),
        ))
        .unwrap();

    assert_eq!(paused.exit_code, ExitCode::Conflict);
    assert_eq!(paused.state, Some(RunState::ConflictedW6));
    assert_eq!(paused.conflicts, vec!["manual.txt"]);
    assert_eq!(paused.held, vec!["manual.txt"]);
    assert_eq!(preflight_calls.load(Ordering::SeqCst), 1);
    assert_eq!(premerge_saw_backup.load(Ordering::SeqCst), 1);
    assert_eq!(adapt_calls.load(Ordering::SeqCst), 1);

    let disk = repo.read_string("manual.txt");
    assert!(
        disk.contains("<<<<<<<")
            && disk.contains("local-manual")
            && disk.contains("adapted-proposal")
    );

    // Resolve and continue: anti-loop goes straight to Checking (Adapt stays at 1).
    repo.write_file("manual.txt", b"a\nfinal-manual\nc\n");
    repo.git(&["add", "manual.txt"]);

    let done = engine.continue_run(false, 3).unwrap();
    assert_eq!(done.exit_code, ExitCode::Success);
    assert_eq!(adapt_calls.load(Ordering::SeqCst), 1);
    assert_eq!(repo.read_string("manual.txt"), "a\nfinal-manual\nc\n");
}

#[rstest]
#[case(true)]
#[case(false)]
fn w7_red_gate_heals_with_compensation_or_rolls_back_and_pauses(#[case] heals: bool) {
    let base_dir = tempfile::tempdir().unwrap();
    let target_dir = tempfile::tempdir().unwrap();
    common::write_tree(base_dir.path(), &[("module.txt", b"v1\n")]);
    common::write_tree(target_dir.path(), &[("module.txt", b"broken-v2\n")]);
    let repo = TempGitRepo::new(&[
        ("module.txt", b"v1\n"),
        ("outside_stage.txt", b"pristine\n"),
    ]);

    let mut reg = TrustedRegistry::new();
    reg.register_fn("gate-build", |ctx| {
        let s = fs::read_to_string(ctx.repo_root.join("module.txt"))?;
        if s.contains("fixed") || s.contains("green") {
            Ok(OpOutcome::ok())
        } else {
            Ok(OpOutcome::stop("build failed: broken-v2"))
        }
    });
    reg.register_fn("gate-lint", |ctx| {
        let s = fs::read_to_string(ctx.repo_root.join("module.txt"))?;
        if s.contains("linted") || s.contains("green") {
            Ok(OpOutcome::ok())
        } else {
            Ok(OpOutcome::stop("lint missing marker"))
        }
    });
    reg.register_fn("compensate-op", move |ctx| {
        let path = ctx.repo_root.join("module.txt");
        if heals {
            let diag = ctx.diagnostic.unwrap_or("");
            if diag.contains("build failed") {
                fs::write(path, b"fixed\n")?;
            } else {
                fs::write(path, b"fixed linted\n")?;
            }
            Ok(OpOutcome::applied("applied compensation"))
        } else {
            fs::write(path, b"botched-comp\n")?;
            fs::write(ctx.repo_root.join("outside_stage.txt"), b"corrupted\n")?;
            Ok(OpOutcome::applied("attempted fix"))
        }
    });

    let frag = PlanFragmentBuilder::new("g")
        .node("m", ["module.txt"])
        .op("m", Phase::Gate, "gate-build")
        .op("m", Phase::Gate, "gate-lint")
        .op("m", Phase::Compensate, "compensate-op")
        .build();

    let engine = Engine::builder(repo.path())
        .registry(reg)
        .fragment(frag)
        .build();

    let outcome = engine
        .apply(&ApplyOptions::new(
            SnapshotSource::Directory(base_dir.path().into()),
            SnapshotSource::Directory(target_dir.path().into()),
        ))
        .unwrap();

    if heals {
        assert_eq!(outcome.exit_code, ExitCode::Success);
        assert_eq!(outcome.committed_shas.len(), 1);
        assert_eq!(repo.read_string("module.txt"), "fixed linted\n");
    } else {
        assert_eq!(outcome.exit_code, ExitCode::PausedOnGate);
        assert_eq!(outcome.state, Some(RunState::PausedOnGate));
        assert_eq!(repo.read_string("module.txt"), "broken-v2\n");
        assert_eq!(repo.read_string("outside_stage.txt"), "pristine\n");

        let old_head = engine.status().unwrap().paused_head.expect("paused_head");
        repo.write_file("module.txt", b"green\n");
        repo.git(&["add", "module.txt"]);
        repo.git(&["commit", "-m", "dev fixes gate"]);
        let new_head = repo.head_sha();
        assert_ne!(new_head, old_head);

        let done = engine.continue_run(false, 2).unwrap();
        assert_eq!(done.exit_code, ExitCode::Success);
        assert!(!engine.status().unwrap().active);
        assert_eq!(repo.head_sha(), new_head);
    }
}

#[test]
fn real_git_edge_cases_crlf_bom_delete_both_added_and_abort_force_binary() {
    // Part A: CRLF + UTF-8 BOM + delete + PreserveUser + Generated + both-added AA conflict.
    let base_dir = tempfile::tempdir().unwrap();
    let target_dir = tempfile::tempdir().unwrap();
    common::write_tree(
        base_dir.path(),
        &[
            ("crlf.txt", b"\xEF\xBB\xBFline1\r\nline2\r\nline3\r\n"),
            ("del.txt", b"bye\n"),
            ("keep.txt", b"base-keep\n"),
            ("gen.txt", b"gen-v1\n"),
        ],
    );
    common::write_tree(
        target_dir.path(),
        &[
            ("crlf.txt", b"\xEF\xBB\xBFtarget1\r\nline2\r\nline3\r\n"),
            ("added_by_both.txt", b"from target\n"),
            ("keep.txt", b"target-keep\n"),
            ("gen.txt", b"gen-v2\n"),
        ],
    );
    let repo_a = TempGitRepo::new(&[
        ("crlf.txt", b"\xEF\xBB\xBFline1\r\nline2\r\nlocal3\r\n"),
        ("del.txt", b"bye\n"),
        ("added_by_both.txt", b"from user\n"),
        ("keep.txt", b"user-keep\n"),
        ("gen.txt", b"user-dirty-gen\n"),
    ]);

    let frag_a = PlanFragmentBuilder::new("modes")
        .node(
            "all",
            [
                "crlf.txt",
                "del.txt",
                "added_by_both.txt",
                "keep.txt",
                "gen.txt",
            ],
        )
        .policy(
            "keep.txt",
            FilePolicy {
                merge: MergeMode::PreserveUser,
                ..FilePolicy::default()
            },
        )
        .policy(
            "gen.txt",
            FilePolicy {
                merge: MergeMode::Generated,
                ..FilePolicy::default()
            },
        )
        .build();

    let engine_a = Engine::builder(repo_a.path()).fragment(frag_a).build();
    let paused_a = engine_a
        .apply(&ApplyOptions::new(
            SnapshotSource::Directory(base_dir.path().into()),
            SnapshotSource::Directory(target_dir.path().into()),
        ))
        .unwrap();
    assert_eq!(paused_a.exit_code, ExitCode::Conflict);
    assert_eq!(paused_a.conflicts, vec!["added_by_both.txt"]);

    let merged_bytes = repo_a.read_bytes("crlf.txt");
    assert!(merged_bytes.starts_with(b"\xEF\xBB\xBF"));
    let merged_str = std::str::from_utf8(&merged_bytes[3..]).unwrap();
    assert!(
        merged_str.contains("\r\n")
            && merged_str.contains("target1")
            && merged_str.contains("local3")
    );
    assert!(!repo_a.join("del.txt").exists());
    assert_eq!(repo_a.read_string("keep.txt"), "user-keep\n");
    assert_eq!(repo_a.read_string("gen.txt"), "gen-v2\n");

    assert!(repo_a.read_string("added_by_both.txt").contains("<<<<<<<"));
    repo_a.write_file("added_by_both.txt", b"combined\n");
    repo_a.git(&["add", "added_by_both.txt"]);
    assert_eq!(
        engine_a.continue_run(false, 3).unwrap().exit_code,
        ExitCode::Success
    );

    // Part B: Binary + modify/delete conflict -> abort restores clean tree -> --force succeeds.
    let base_bin = [0x00u8, 0xFF, 0x10];
    let cur_bin = [0x00u8, 0xAA, 0x10];
    let tgt_bin = [0x00u8, 0xBB, 0x20];
    let upstream = TempGitRepo::new(&[("bin.dat", &base_bin), ("mod_del.txt", b"base\n")]);
    let v1_sha = upstream.head_sha();
    upstream.write_file("bin.dat", &tgt_bin);
    upstream.remove_file("mod_del.txt");
    upstream.git(&["add", "-A"]);
    upstream.git(&["commit", "-m", "v2"]);
    let v2_sha = upstream.head_sha();

    let repo_b = TempGitRepo::new(&[("bin.dat", &cur_bin), ("mod_del.txt", b"local edit\n")]);
    let frag_b = PlanFragmentBuilder::new("ext")
        .node("all", ["bin.dat", "mod_del.txt"])
        .build();
    let engine_b = Engine::builder(repo_b.path()).fragment(frag_b).build();
    let opts_b = ApplyOptions::new(
        SnapshotSource::GitRef {
            repo: upstream.path().into(),
            rev: v1_sha,
        },
        SnapshotSource::GitRef {
            repo: upstream.path().into(),
            rev: v2_sha,
        },
    );

    let paused_b = engine_b.apply(&opts_b).unwrap();
    assert_eq!(paused_b.exit_code, ExitCode::Conflict);
    assert_eq!(paused_b.conflicts, vec!["bin.dat", "mod_del.txt"]);
    assert_eq!(repo_b.read_bytes("bin.dat"), cur_bin);

    let status = engine_b.status().unwrap();
    assert!(status.active);
    assert_eq!(status.unmerged_git_paths, vec!["bin.dat", "mod_del.txt"]);

    assert!(engine_b.abort().unwrap());
    assert!(!engine_b.status().unwrap().active);
    assert!(repo_b.git(&["status", "--porcelain"]).trim().is_empty());

    let mut forced = opts_b;
    forced.force = true;
    let done_b = engine_b.apply(&forced).unwrap();
    assert_eq!(done_b.exit_code, ExitCode::Success);
    assert_eq!(repo_b.read_bytes("bin.dat"), tgt_bin);
    assert!(!repo_b.join("mod_del.txt").exists());
}

#[rstest]
#[case(Phase::BesideMerge, false)]
#[case(Phase::BesideMerge, true)]
#[case(Phase::Regenerate, false)]
#[case(Phase::Regenerate, true)]
fn phase_hooks_apply_or_roll_back_transaction_on_fail(
    #[case] phase: Phase,
    #[case] should_fail: bool,
) {
    let base_dir = tempfile::tempdir().unwrap();
    let target_dir = tempfile::tempdir().unwrap();
    common::write_tree(base_dir.path(), &[("item.txt", b"v1\n")]);
    common::write_tree(target_dir.path(), &[("item.txt", b"v2\n")]);
    let repo = TempGitRepo::new(&[("item.txt", b"v1\n")]);

    let mut reg = TrustedRegistry::new();
    reg.register_fn("hook-op", move |ctx| {
        if should_fail {
            fs::write(ctx.repo_root.join("item.txt"), b"corrupted\n")?;
            Ok(OpOutcome::fail("hook boom"))
        } else {
            fs::write(ctx.repo_root.join("item.txt"), b"hooked\n")?;
            Ok(OpOutcome::applied("hook updated"))
        }
    });

    let frag = PlanFragmentBuilder::new("hooks")
        .node("n", ["item.txt"])
        .op("n", phase, "hook-op")
        .build();
    let engine = Engine::builder(repo.path())
        .registry(reg)
        .fragment(frag)
        .build();

    let res = engine.apply(&ApplyOptions::new(
        SnapshotSource::Directory(base_dir.path().into()),
        SnapshotSource::Directory(target_dir.path().into()),
    ));

    if should_fail {
        assert!(matches!(res, Err(CoreError::OperationFailed { .. })));
        let expected_after_rollback = match phase {
            Phase::BesideMerge => "v1\n",
            Phase::Regenerate => "v2\n",
            _ => unreachable!(),
        };
        assert_eq!(repo.read_string("item.txt"), expected_after_rollback);
    } else {
        let out = res.unwrap();
        assert_eq!(out.exit_code, ExitCode::Success);
        assert_eq!(repo.read_string("item.txt"), "hooked\n");
    }
}
