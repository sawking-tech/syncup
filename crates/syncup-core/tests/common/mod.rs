#![allow(dead_code)]

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use syncup_core::{
    FileContent, IndexDelta, ResolvedInput, RunState, Snapshots, StagePlan, StoredPlan,
    JOURNAL_SCHEMA_VERSION,
};

/// Isolated temporary Git repository with local non-signing identity and per-repo worktree.
/// Every `git` invocation runs with `GIT_CONFIG_NOSYSTEM=1` and explicit `.current_dir(...)`
/// so tests never mutate shared environment variables or working directory.
pub struct TempGitRepo {
    dir: tempfile::TempDir,
}

impl TempGitRepo {
    pub fn new(initial_files: &[(&str, &[u8])]) -> Self {
        let dir = tempfile::tempdir().expect("create tempdir for git repo");
        let repo = Self { dir };
        repo.git(&["-c", "init.defaultBranch=main", "init"]);
        repo.git(&["config", "core.autocrlf", "false"]);
        repo.git(&["config", "user.name", "syncup-test"]);
        repo.git(&["config", "user.email", "syncup@test.local"]);
        repo.git(&["config", "commit.gpgsign", "false"]);
        repo.git(&["config", "tag.gpgsign", "false"]);
        if !initial_files.is_empty() {
            write_tree(repo.path(), initial_files);
            repo.git(&["add", "."]);
            repo.git(&["commit", "-m", "initial"]);
        }
        repo
    }

    pub fn path(&self) -> &Path {
        self.dir.path()
    }

    pub fn join(&self, rel: &str) -> PathBuf {
        self.dir.path().join(rel)
    }

    pub fn git(&self, args: &[&str]) -> String {
        let out = Command::new("git")
            .args(args)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .current_dir(self.dir.path())
            .output()
            .expect("git must execute");
        assert!(
            out.status.success(),
            "git {:?} in '{}' failed:\nstdout: {}\nstderr: {}",
            args,
            self.dir.path().display(),
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).to_string()
    }

    pub fn write_file(&self, rel: &str, bytes: &[u8]) {
        write_tree(self.dir.path(), &[(rel, bytes)]);
    }

    pub fn remove_file(&self, rel: &str) {
        fs::remove_file(self.join(rel)).expect("remove file in temp repo");
    }

    pub fn read_string(&self, rel: &str) -> String {
        fs::read_to_string(self.join(rel)).expect("read string in temp repo")
    }

    pub fn read_bytes(&self, rel: &str) -> Vec<u8> {
        fs::read(self.join(rel)).expect("read bytes in temp repo")
    }

    pub fn head_sha(&self) -> String {
        self.git(&["rev-parse", "HEAD"]).trim().to_string()
    }
}

pub fn write_tree(root: &Path, files: &[(&str, &[u8])]) {
    for (rel, bytes) in files {
        let path = root.join(rel);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).expect("create parent directories");
        }
        fs::write(path, bytes).expect("write test fixture file");
    }
}

pub fn text_map(entries: &[(&str, &str)]) -> BTreeMap<String, FileContent> {
    entries
        .iter()
        .map(|(k, v)| ((*k).to_string(), FileContent::from_text(*v)))
        .collect()
}

pub fn diff_snapshots(files: &[(&str, &str, &str)]) -> Snapshots {
    let mut base = BTreeMap::new();
    let mut target = BTreeMap::new();
    let mut current = BTreeMap::new();
    for (path, b, t) in files {
        base.insert((*path).to_string(), FileContent::from_text(*b));
        target.insert((*path).to_string(), FileContent::from_text(*t));
        current.insert((*path).to_string(), FileContent::from_text(*b));
    }
    Snapshots {
        base,
        target,
        current,
    }
}

pub fn sample_plan(
    branch: &str,
    base: ResolvedInput,
    target: ResolvedInput,
    stages: usize,
) -> StoredPlan {
    let stage_list = (0..stages)
        .map(|i| StagePlan {
            stage_id: i,
            nodes: vec![format!("n{i}")],
            paths: vec![format!("f{i}.txt")],
            gate: i + 1 == stages,
            ops_by_phase: BTreeMap::new(),
        })
        .collect();
    StoredPlan {
        schema_version: JOURNAL_SCHEMA_VERSION,
        branch: branch.to_string(),
        base,
        target,
        stages: stage_list,
        current_stage: 0,
        state: RunState::Merging,
        conflicts: Vec::new(),
        node_policies: BTreeMap::new(),
        file_policies: BTreeMap::new(),
        path_owners: BTreeMap::new(),
        index_delta: IndexDelta::default(),
        held: Vec::new(),
        paused_head: None,
        last_diagnostic: None,
    }
}
