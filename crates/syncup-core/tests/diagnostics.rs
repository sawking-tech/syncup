use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, UNIX_EPOCH};

use rstest::rstest;
use serde_json::Value;
use syncup_core::{
    format_utc_filename_stamp, format_utc_rfc3339, install_scoped, install_scoped_with_formatter,
    log_core_error, record_panic, ApplyOptions, CoreError, Engine, ExitCode, FileJournalStore,
    FilePolicy, FileTransaction, FnLogFormatter, FnSlicer, GitRepo, LogFormat, LogLevel,
    LogSettings, LogTarget, MergeMode, OpOutcome, Phase, PlanFragmentBuilder, PlanStore,
    SnapshotSource, TrustedRegistry, LOGS_FOLDER, LOG_FILE_PREFIX, MAX_RETAINED_LOGS,
};

mod common;
use common::{write_tree, TempGitRepo};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum ExpectedTarget {
    Managed,
    External,
    Stderr,
    Disabled,
}

#[rstest]
#[case(
    false,
    None,
    None,
    Some("C:/ws"),
    LogLevel::Info,
    ExpectedTarget::Managed
)]
#[case(
    false,
    Some(""),
    None,
    Some("C:/ws"),
    LogLevel::Info,
    ExpectedTarget::Managed
)]
#[case(
    false,
    Some("   "),
    None,
    Some("C:/ws"),
    LogLevel::Info,
    ExpectedTarget::Managed
)]
#[case(false, None, None, None, LogLevel::Off, ExpectedTarget::Disabled)]
#[case(
    false,
    Some("off"),
    None,
    Some("C:/ws"),
    LogLevel::Off,
    ExpectedTarget::Disabled
)]
#[case(
    true,
    Some("none"),
    Some("C:/host/dotskit.jsonl"),
    Some("C:/ws"),
    LogLevel::Off,
    ExpectedTarget::Disabled
)]
#[case(
    true,
    None,
    None,
    Some("C:/ws"),
    LogLevel::Debug,
    ExpectedTarget::Managed
)]
#[case(
    false,
    Some("info"),
    None,
    Some("C:/ws"),
    LogLevel::Info,
    ExpectedTarget::Managed
)]
#[case(
    false,
    Some("information"),
    None,
    Some("C:/ws"),
    LogLevel::Info,
    ExpectedTarget::Managed
)]
#[case(
    false,
    Some("warn"),
    None,
    Some("C:/ws"),
    LogLevel::Warn,
    ExpectedTarget::Managed
)]
#[case(
    false,
    Some("warning"),
    None,
    Some("C:/ws"),
    LogLevel::Warn,
    ExpectedTarget::Managed
)]
#[case(
    false,
    Some("error"),
    None,
    Some("C:/ws"),
    LogLevel::Error,
    ExpectedTarget::Managed
)]
#[case(
    false,
    Some("critical"),
    None,
    Some("C:/ws"),
    LogLevel::Error,
    ExpectedTarget::Managed
)]
#[case(
    true,
    Some("trace"),
    None,
    Some("C:/ws"),
    LogLevel::Trace,
    ExpectedTarget::Managed
)]
#[case(
    false,
    Some("unknown-level"),
    None,
    Some("C:/ws"),
    LogLevel::Info,
    ExpectedTarget::Managed
)]
#[case(
    false,
    None,
    Some("C:/host/dotskit.jsonl"),
    None,
    LogLevel::Info,
    ExpectedTarget::External
)]
#[case(
    true,
    Some("trace"),
    Some("  C:/host/dotskit.jsonl  "),
    Some("C:/ws"),
    LogLevel::Trace,
    ExpectedTarget::External
)]
#[case(
    false,
    Some("debug"),
    Some("stderr"),
    None,
    LogLevel::Debug,
    ExpectedTarget::Stderr
)]
#[case(
    false,
    Some("warn"),
    Some("-"),
    Some("C:/ws"),
    LogLevel::Warn,
    ExpectedTarget::Stderr
)]
fn log_settings_resolve_respects_verbose_env_and_target(
    #[case] verbose: bool,
    #[case] env_level: Option<&str>,
    #[case] env_file: Option<&str>,
    #[case] root: Option<&str>,
    #[case] expected_level: LogLevel,
    #[case] expected_target: ExpectedTarget,
) {
    let ts = UNIX_EPOCH + Duration::from_millis(1_735_689_600_123);
    let root_path = root.map(PathBuf::from);
    let settings = LogSettings::resolve_at(verbose, env_level, env_file, root_path.as_deref(), ts);

    assert_eq!(settings.min_level, expected_level);
    assert_eq!(
        settings.is_enabled(),
        expected_target != ExpectedTarget::Disabled
    );

    match (expected_target, &settings.target) {
        (
            ExpectedTarget::Managed,
            LogTarget::ManagedFile {
                path,
                max_retained_logs,
                ..
            },
        ) => {
            assert_eq!(*max_retained_logs, MAX_RETAINED_LOGS);
            let name = path.file_name().and_then(|n| n.to_str()).unwrap();
            assert!(name.starts_with(LOG_FILE_PREFIX));
            assert!(name.ends_with(".jsonl"));
            assert_eq!(settings.log_file_path(), Some(path.as_path()));
        }
        (ExpectedTarget::External, LogTarget::ExternalFile(path)) => {
            assert_eq!(path, &PathBuf::from("C:/host/dotskit.jsonl"));
            assert_eq!(settings.log_file_path(), Some(path.as_path()));
        }
        (ExpectedTarget::Stderr, LogTarget::Stderr) => {
            assert!(settings.log_file_path().is_none());
        }
        (ExpectedTarget::Disabled, LogTarget::Disabled) => {
            assert!(settings.log_file_path().is_none());
        }
        other => panic!("unexpected target resolution: {other:?}"),
    }
}

#[rstest]
#[case(None, LogFormat::Jsonl)]
#[case(Some(""), LogFormat::Jsonl)]
#[case(Some("jsonl"), LogFormat::Jsonl)]
#[case(Some("json"), LogFormat::Jsonl)]
#[case(Some("compact"), LogFormat::Compact)]
#[case(Some("TEXT"), LogFormat::Compact)]
#[case(Some("  plain "), LogFormat::Compact)]
#[case(Some("unknown"), LogFormat::Jsonl)]
fn log_format_parse_covers_presets_and_fallback(
    #[case] raw: Option<&str>,
    #[case] expected: LogFormat,
) {
    assert_eq!(LogFormat::parse(raw), expected);
}

#[rstest]
#[case(0, 0, "1970-01-01T00:00:00.000Z", "19700101-000000-000")]
#[case(1_709_210_096, 42, "2024-02-29T12:34:56.042Z", "20240229-123456-042")]
#[case(1_704_067_199, 999, "2023-12-31T23:59:59.999Z", "20231231-235959-999")]
fn utc_timestamp_formatting(
    #[case] secs: u64,
    #[case] millis: u32,
    #[case] expected_rfc3339: &str,
    #[case] expected_stamp: &str,
) {
    let ts = UNIX_EPOCH + Duration::from_secs(secs) + Duration::from_millis(u64::from(millis));
    assert_eq!(format_utc_rfc3339(ts), expected_rfc3339);
    assert_eq!(format_utc_filename_stamp(ts), expected_stamp);
}

#[derive(Clone, Copy)]
enum GitLayout {
    Directory,
    WorktreeWithCommondir,
}

#[rstest]
#[case(GitLayout::Directory)]
#[case(GitLayout::WorktreeWithCommondir)]
fn jsonl_sink_writes_rotates_filters_and_excludes_git(#[case] layout: GitLayout) {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("workspace");
    fs::create_dir_all(&root).unwrap();

    let exclude_path = match layout {
        GitLayout::Directory => {
            let info = root.join(".git").join("info");
            fs::create_dir_all(&info).unwrap();
            fs::write(info.join("exclude"), b"# existing").unwrap();
            info.join("exclude")
        }
        GitLayout::WorktreeWithCommondir => {
            let common = tmp.path().join("common-git");
            let wt_git = common.join("worktrees").join("wt1");
            fs::create_dir_all(common.join("info")).unwrap();
            fs::create_dir_all(&wt_git).unwrap();
            fs::write(wt_git.join("commondir"), b"../..\n").unwrap();
            fs::write(root.join(".git"), format!("gitdir: {}\n", wt_git.display())).unwrap();
            common.join("info").join("exclude")
        }
    };

    let logs_dir = root.join(LOGS_FOLDER);
    fs::create_dir_all(&logs_dir).unwrap();
    for stamp in [
        "20260101-000001-000",
        "20260101-000002-000",
        "20260101-000003-000",
    ] {
        fs::write(
            logs_dir.join(format!("{LOG_FILE_PREFIX}{stamp}.jsonl")),
            "{}\n",
        )
        .unwrap();
    }
    fs::write(logs_dir.join("unrelated.txt"), "keep\n").unwrap();

    let log_path = logs_dir.join(format!("{LOG_FILE_PREFIX}20260101-000004-000.jsonl"));
    let settings = LogSettings {
        min_level: LogLevel::Debug,
        target: LogTarget::ManagedFile {
            path: log_path.clone(),
            workspace_root: Some(root.clone()),
            max_retained_logs: 2,
        },
        format: LogFormat::Jsonl,
    };

    let guard = install_scoped(&settings);
    // Lazy file creation: still absent before the first qualifying event.
    assert!(!log_path.exists());

    tracing::trace!("filtered out trace");
    assert!(!log_path.exists());

    let span = tracing::info_span!(
        "diag_span",
        stage_id = 3_u64,
        dynamic = tracing::field::Empty
    );
    span.record("dynamic", "recorded");
    let _entered = span.enter();
    tracing::debug!(
        count = 42_i64,
        ratio = 1.5_f64,
        ok = true,
        exception = "SimulatedException: details",
        "debug structured"
    );
    tracing::info!("info event");
    tracing::warn!("warn event");
    tracing::error!("error event");

    guard.close();
    tracing::info!("after close must be ignored");
    drop(guard);

    let text = fs::read_to_string(&log_path).unwrap();
    let lines: Vec<Value> = text
        .lines()
        .map(|l| serde_json::from_str::<Value>(l).unwrap())
        .collect();
    assert_eq!(lines.len(), 4);

    assert_eq!(lines[0]["level"], "Debug");
    assert_eq!(lines[0]["category"], "diagnostics");
    assert_eq!(lines[0]["message"], "debug structured");
    assert_eq!(lines[0]["properties"]["count"], 42);
    assert_eq!(lines[0]["properties"]["ok"], true);
    assert_eq!(lines[0]["exception"], "SimulatedException: details");
    assert_eq!(lines[0]["spans"][0]["name"], "diag_span");
    assert_eq!(lines[0]["spans"][0]["fields"]["stage_id"], 3);
    assert_eq!(lines[0]["spans"][0]["fields"]["dynamic"], "recorded");
    assert_eq!(lines[1]["level"], "Information");
    assert_eq!(lines[2]["level"], "Warning");
    assert_eq!(lines[3]["level"], "Error");

    let exclude = fs::read_to_string(&exclude_path).unwrap();
    assert!(exclude.lines().any(|line| line == ".syncup/logs/"));

    // Idempotent second exclude check does not duplicate lines.
    syncup_core::diagnostics::ensure_git_excluded(&root, ".syncup/logs/");
    let exclude_again = fs::read_to_string(&exclude_path).unwrap();
    assert_eq!(
        exclude_again
            .lines()
            .filter(|line| *line == ".syncup/logs/")
            .count(),
        1
    );

    let jsonl_count = fs::read_dir(&logs_dir)
        .unwrap()
        .filter_map(|e| e.ok())
        .filter(|e| e.file_name().to_string_lossy().starts_with(LOG_FILE_PREFIX))
        .count();
    assert_eq!(jsonl_count, 2);
    assert!(logs_dir.join("unrelated.txt").exists());
}

#[test]
fn external_log_file_redirection_appends_without_touching_git_exclude_or_rotating() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("host-repo");
    let info_dir = root.join(".git").join("info");
    fs::create_dir_all(&info_dir).unwrap();
    let exclude_file = info_dir.join("exclude");
    fs::write(&exclude_file, "# existing host exclude\n.dotskit/logs/\n").unwrap();

    let dotskit_logs = root.join(".dotskit").join("logs");
    fs::create_dir_all(&dotskit_logs).unwrap();
    let sibling_syncup = dotskit_logs.join("syncup-20260101-000001-000.jsonl");
    fs::write(&sibling_syncup, "{\"message\":\"keep sibling\"}\n").unwrap();

    let host_log = dotskit_logs.join("dotskit-20261218-010000-000.jsonl");
    let host_header = r#"{"timestamp":"2026-12-18T01:00:00.0000000Z","level":"Information","category":"DotsKit.Cli","message":"host started"}"#;
    fs::write(&host_log, format!("{host_header}\n")).unwrap();

    let host_log_str = host_log.to_string_lossy().into_owned();
    let settings = LogSettings::resolve(true, None, Some(&host_log_str), None);
    assert!(matches!(settings.target, LogTarget::ExternalFile(_)));

    let guard = install_scoped(&settings);
    tracing::debug!(step = "syncup", "appended to dotskit log");
    guard.close();

    let lines: Vec<Value> = fs::read_to_string(&host_log)
        .unwrap()
        .lines()
        .map(|l| serde_json::from_str::<Value>(l).unwrap())
        .collect();
    assert_eq!(lines.len(), 2);
    assert_eq!(lines[0]["category"], "DotsKit.Cli");
    assert_eq!(lines[0]["message"], "host started");
    assert_eq!(lines[1]["level"], "Debug");
    assert_eq!(lines[1]["category"], "diagnostics");
    assert_eq!(lines[1]["message"], "appended to dotskit log");
    assert_eq!(lines[1]["properties"]["step"], "syncup");

    // Must not create .syncup/logs, touch .git/info/exclude, or prune sibling files.
    assert!(!root.join(LOGS_FOLDER).exists());
    assert!(sibling_syncup.exists());
    assert_eq!(
        fs::read_to_string(&exclude_file).unwrap(),
        "# existing host exclude\n.dotskit/logs/\n"
    );
}

#[derive(Clone, Copy)]
enum FormatterKind {
    Compact,
    CustomFn,
}

#[rstest]
#[case(FormatterKind::Compact)]
#[case(FormatterKind::CustomFn)]
fn pluggable_log_formatters_override_output(#[case] kind: FormatterKind) {
    let tmp = tempfile::tempdir().unwrap();
    let out_file = tmp.path().join("custom.log");
    let out_str = out_file.to_string_lossy().into_owned();
    let settings = LogSettings::resolve(false, Some("info"), Some(&out_str), None);

    let guard = match kind {
        FormatterKind::Compact => install_scoped(&settings.with_format(LogFormat::Compact)),
        FormatterKind::CustomFn => install_scoped_with_formatter(
            &settings,
            Arc::new(FnLogFormatter(|rec: &syncup_core::LogRecord<'_>| {
                if rec.message == "skip me" {
                    None
                } else {
                    Some(format!(
                        "CUSTOM|{}|{}",
                        rec.level.as_dotskit_str(),
                        rec.message
                    ))
                }
            })),
        ),
    };

    tracing::info!(answer = 7_i64, "skip me");
    tracing::warn!(answer = 9_i64, "keep me");
    guard.close();

    let content = fs::read_to_string(&out_file).unwrap();
    let lines: Vec<&str> = content.lines().collect();
    match kind {
        FormatterKind::Compact => {
            assert_eq!(lines.len(), 2);
            assert!(lines[1].contains("[Warning] diagnostics: keep me answer=9"));
        }
        FormatterKind::CustomFn => {
            assert_eq!(lines, vec!["CUSTOM|Warning|keep me"]);
        }
    }
}

#[rstest]
#[case(CoreError::InvalidPath { path: "../x".into(), reason: "escape".into() }, "invalid_path")]
#[case(CoreError::Journal("corrupt".into()), "journal")]
#[case(CoreError::Git("dirty".into()), "git")]
#[case(CoreError::Transaction("rollback".into()), "transaction")]
#[case(CoreError::Diagnostics("init failed".into()), "diagnostics")]
#[case(CoreError::OperationFailed { op: "gate".into(), message: "red".into() }, "operation_failed")]
fn log_core_error_and_record_panic_emit_structured_errors(
    #[case] err: CoreError,
    #[case] expected_kind: &str,
) {
    let tmp = tempfile::tempdir().unwrap();
    let out_file = tmp.path().join("errors.jsonl");
    let out_str = out_file.to_string_lossy().into_owned();
    let settings = LogSettings::resolve(false, Some("info"), Some(&out_str), None);
    let guard = install_scoped(&settings);

    log_core_error(&err);
    record_panic("kaboom", Some("src/lib.rs:10:5"), "frame0\nframe1");
    guard.close();

    let entries: Vec<Value> = fs::read_to_string(&out_file)
        .unwrap()
        .lines()
        .map(|l| serde_json::from_str::<Value>(l).unwrap())
        .collect();
    assert_eq!(entries.len(), 2);

    assert_eq!(entries[0]["level"], "Error");
    assert_eq!(entries[0]["message"], "core operation failed");
    assert_eq!(entries[0]["properties"]["kind"], expected_kind);
    assert!(entries[0]["exception"].as_str().is_some());

    assert_eq!(entries[1]["level"], "Error");
    assert_eq!(entries[1]["message"], "unhandled panic");
    assert_eq!(entries[1]["properties"]["panic"], true);
    assert_eq!(entries[1]["properties"]["location"], "src/lib.rs:10:5");
    assert!(entries[1]["exception"]
        .as_str()
        .is_some_and(|e| e.contains("kaboom") && e.contains("frame1")));
}

#[test]
fn disabled_scoped_guard_writes_nothing() {
    let disabled =
        LogSettings::resolve(false, Some("off"), None, Some(PathBuf::from(".").as_path()));
    assert!(!disabled.is_enabled());
    let guard = install_scoped(&disabled);
    tracing::error!("should not create any file");
    guard.close();
}

#[test]
fn full_engine_pipeline_and_rollback_emit_trace_jsonl_logs() {
    let repo = TempGitRepo::new(&[("a.txt", b"base\n"), ("b.txt", b"base\n")]);
    // Diverge locally so stage 0 creates a real 3-way conflict on a.txt.
    repo.write_file("a.txt", b"ours\n");
    repo.git(&["add", "."]);
    repo.git(&["commit", "-m", "ours"]);

    let base_dir = tempfile::tempdir().unwrap();
    write_tree(
        base_dir.path(),
        &[("a.txt", b"base\n"), ("b.txt", b"base\n")],
    );
    let target_dir = tempfile::tempdir().unwrap();
    write_tree(
        target_dir.path(),
        &[("a.txt", b"theirs\n"), ("b.txt", b"target\n")],
    );

    let settings = LogSettings::resolve(false, Some("trace"), None, Some(repo.path()));
    let log_path = settings.log_file_path().unwrap().to_path_buf();
    let guard = install_scoped(&settings);

    let frag = PlanFragmentBuilder::new("diag-pack")
        .node("A", ["a.txt"])
        .node("B", ["b.txt"])
        .edge("B", "A")
        .policy(
            "a.txt",
            FilePolicy {
                merge: MergeMode::Auto,
                ..FilePolicy::default()
            },
        )
        .policy(
            "b.txt",
            FilePolicy {
                merge: MergeMode::Generated,
                ..FilePolicy::default()
            },
        )
        .op("B", Phase::Gate, "gate.once")
        .build();

    let gate_attempts = Arc::new(AtomicUsize::new(0));
    let attempts_clone = gate_attempts.clone();
    let mut registry = TrustedRegistry::new();
    registry.register_fn("gate.once", move |_ctx| {
        if attempts_clone.fetch_add(1, Ordering::SeqCst) == 0 {
            Ok(OpOutcome::fail("first gate red"))
        } else {
            Ok(OpOutcome::ok())
        }
    });

    let engine = Engine::builder(repo.path())
        .fragment(frag)
        .registry(registry)
        .slicer(Arc::new(FnSlicer(|g: &syncup_core::FullGraph| {
            g.node_paths
                .keys()
                .map(|k| vec![k.clone()])
                .collect::<Vec<_>>()
        })))
        .build();

    let first = engine
        .apply(&ApplyOptions::new(
            SnapshotSource::Directory(base_dir.path().into()),
            SnapshotSource::Directory(target_dir.path().into()),
        ))
        .unwrap();
    assert_eq!(first.exit_code, ExitCode::Conflict);

    repo.write_file("a.txt", b"resolved\n");
    repo.git(&["add", "a.txt"]);
    let second = engine.continue_run(false, 0).unwrap();
    assert_eq!(second.exit_code, ExitCode::PausedOnGate);

    let status = engine.status().unwrap();
    assert!(status.active);
    assert_eq!(status.state, Some(syncup_core::RunState::PausedOnGate));

    let third = engine.continue_run(false, 0).unwrap();
    assert_eq!(third.exit_code, ExitCode::Success);

    let mut tx = FileTransaction::new(repo.path());
    tx.write("rollback.tmp", b"x".to_vec());
    let _ = tx.commit(|| -> Result<(), CoreError> { Err(CoreError::Transaction("boom".into())) });

    let journal_dir = repo.join(".syncup/plans");
    fs::create_dir_all(&journal_dir).unwrap();
    let git = GitRepo::new(repo.path());
    let plan_path = FileJournalStore::plan_path_for_branch(repo.path(), "main");
    fs::write(&plan_path, "{broken json").unwrap();
    assert!(matches!(
        FileJournalStore.load(&git),
        Err(CoreError::Journal(_))
    ));
    let _ = engine.abort();

    guard.close();

    let entries: Vec<Value> = fs::read_to_string(&log_path)
        .unwrap()
        .lines()
        .map(|l| serde_json::from_str::<Value>(l).unwrap())
        .collect();
    let messages: Vec<&str> = entries
        .iter()
        .filter_map(|e| e["message"].as_str())
        .collect();

    for expected in [
        "planner merged fragments",
        "planner validated stage plan",
        "started run saga",
        "git process completed",
        "merge strategy decision",
        "entered synthetic git merge state",
        "staged conflict entries 1/2/3 in git index",
        "paused on W3 conflicts",
        "paused on red gate",
        "created stage merge commit",
        "saga state transition",
        "advanced saga after stage commit",
        "inspected branch sync status",
        "file transaction committed",
        "file transaction failed; rolling back",
        "corrupt journal encountered",
        "engine apply completed",
        "engine continue completed",
    ] {
        assert!(
            messages.contains(&expected),
            "missing expected log message '{expected}' in {messages:?}"
        );
    }

    assert!(entries.iter().any(|e| {
        e["spans"]
            .as_array()
            .is_some_and(|s| s.iter().any(|item| item["name"] == "engine.apply"))
    }));
}
