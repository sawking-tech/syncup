use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::time::Instant;

use crate::error::CoreError;
use crate::path_safety::{normalize_rel_path, validate_cli_path};
use crate::ports::GitWorkspace;
use crate::snapshot::FileContent;

const FALLBACK_USER_NAME: &str = "syncup";
const FALLBACK_USER_EMAIL: &str = "syncup@local";
const MERGE_STATE_FILES: [&str; 3] = ["MERGE_HEAD", "MERGE_MODE", "MERGE_MSG"];
const ZERO_OID: &str = "0000000000000000000000000000000000000000";

/// Outcome of a 3-way text merge executed through `git merge-file`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TextMergeOutcome {
    pub content: FileContent,
    pub conflicts: usize,
    pub taken_theirs: usize,
}

/// Thin, direct (`Command::new("git")`, never `sh -c`) wrapper around a Git working repository.
#[derive(Debug, Clone)]
pub struct GitRepo {
    root: PathBuf,
}

impl GitRepo {
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self { root: root.into() }
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    fn run_raw(
        &self,
        args: &[&str],
        env: Option<&[(&str, &str)]>,
        stdin_bytes: Option<&[u8]>,
    ) -> Result<Output, CoreError> {
        let mut cmd = Command::new("git");
        cmd.args(args).current_dir(&self.root);
        if let Some(vars) = env {
            for (k, v) in vars {
                cmd.env(k, v);
            }
        }
        if stdin_bytes.is_some() {
            cmd.stdin(Stdio::piped());
        } else {
            cmd.stdin(Stdio::null());
        }
        cmd.stdout(Stdio::piped()).stderr(Stdio::piped());

        let started = Instant::now();
        let mut child = cmd.spawn().map_err(|e| {
            tracing::error!(program = "git", args = %args.join(" "), error = %e, "failed to start git");
            CoreError::Git(format!("failed to start git {:?}: {e}", args))
        })?;
        if let Some(input) = stdin_bytes {
            if let Some(mut pipe) = child.stdin.take() {
                pipe.write_all(input)?;
            }
        }
        let out = child.wait_with_output().map_err(|e| {
            tracing::error!(program = "git", args = %args.join(" "), error = %e, "git process wait failed");
            CoreError::Git(format!("git {:?} failed: {e}", args))
        })?;
        tracing::debug!(
            program = "git",
            args = %args.join(" "),
            exit_code = ?out.status.code(),
            elapsed_ms = started.elapsed().as_millis() as u64,
            "git process completed"
        );
        Ok(out)
    }

    fn run_checked(
        &self,
        args: &[&str],
        env: Option<&[(&str, &str)]>,
        stdin_bytes: Option<&[u8]>,
    ) -> Result<Vec<u8>, CoreError> {
        let out = self.run_raw(args, env, stdin_bytes)?;
        if !out.status.success() {
            let stderr = String::from_utf8_lossy(&out.stderr);
            let stdout = String::from_utf8_lossy(&out.stdout);
            let msg = if stderr.trim().is_empty() {
                stdout.trim()
            } else {
                stderr.trim()
            };
            tracing::warn!(
                program = "git",
                args = %args.join(" "),
                exit_code = ?out.status.code(),
                stderr = %msg,
                "git command failed"
            );
            return Err(CoreError::Git(format!(
                "git {:?} exited with {:?}: {msg}",
                args,
                out.status.code()
            )));
        }
        Ok(out.stdout)
    }

    pub fn is_repo(&self) -> Result<bool, CoreError> {
        let out = self.run_raw(&["rev-parse", "--is-inside-work-tree"], None, None)?;
        Ok(out.status.success())
    }

    pub fn is_clean(&self) -> Result<bool, CoreError> {
        let out = self.run_raw(&["status", "--porcelain"], None, None)?;
        Ok(out.status.success() && out.stdout.iter().all(|b| b.is_ascii_whitespace()))
    }

    pub fn head_sha(&self) -> Result<String, CoreError> {
        let out = self.run_checked(&["rev-parse", "HEAD"], None, None)?;
        Ok(String::from_utf8_lossy(&out).trim().to_string())
    }

    pub fn git_dir(&self) -> Result<PathBuf, CoreError> {
        let out = self.run_checked(&["rev-parse", "--absolute-git-dir"], None, None)?;
        let text = String::from_utf8_lossy(&out).trim().to_string();
        Ok(PathBuf::from(text))
    }

    /// Reads the checked-out branch name from `<git_dir>/HEAD`; returns `None` when detached.
    pub fn current_branch(&self) -> Result<Option<String>, CoreError> {
        let git_dir = self.git_dir()?;
        let head_path = git_dir.join("HEAD");
        if !head_path.exists() {
            return Ok(None);
        }
        let text = fs::read_to_string(head_path)?;
        let trimmed = text.trim();
        Ok(trimmed
            .strip_prefix("ref: refs/heads/")
            .map(ToString::to_string))
    }

    pub fn merge_in_progress(&self) -> Result<bool, CoreError> {
        let out = self.run_raw(&["rev-parse", "-q", "--verify", "MERGE_HEAD"], None, None)?;
        Ok(out.status.success())
    }

    pub fn unmerged_conflicts(&self) -> Result<BTreeSet<String>, CoreError> {
        let out = self.run_checked(
            &["diff", "--name-only", "-z", "--diff-filter=U"],
            None,
            None,
        )?;
        let mut set = BTreeSet::new();
        for chunk in out.split(|&b| b == 0) {
            if chunk.is_empty() {
                continue;
            }
            let s = String::from_utf8_lossy(chunk);
            set.insert(normalize_rel_path(&s)?);
        }
        Ok(set)
    }

    pub fn resolve_commit(&self, rev: &str) -> Result<String, CoreError> {
        let spec = format!("{rev}^{{commit}}");
        let out = self.run_checked(&["rev-parse", "--verify", &spec], None, None)?;
        Ok(String::from_utf8_lossy(&out).trim().to_string())
    }

    pub fn commit_exists(&self, sha: &str) -> Result<bool, CoreError> {
        let spec = format!("{sha}^{{commit}}");
        let out = self.run_raw(&["rev-parse", "-q", "--verify", &spec], None, None)?;
        Ok(out.status.success())
    }

    /// Loads all blobs at `rev` into an in-memory snapshot map.
    pub fn load_snapshot_from_ref(
        &self,
        rev: &str,
    ) -> Result<BTreeMap<String, FileContent>, CoreError> {
        let tree_spec = format!("{rev}^{{tree}}");
        let ls = self.run_checked(
            &["ls-tree", "-r", "-z", "--full-tree", &tree_spec],
            None,
            None,
        )?;
        let mut entries: Vec<(String, String)> = Vec::new();
        for rec in ls.split(|&b| b == 0) {
            if rec.is_empty() {
                continue;
            }
            let Some(tab_pos) = rec.iter().position(|&b| b == b'\t') else {
                continue;
            };
            let meta = String::from_utf8_lossy(&rec[..tab_pos]);
            let path_raw = String::from_utf8_lossy(&rec[tab_pos + 1..]);
            let mut parts = meta.split_whitespace();
            let _mode = parts.next();
            let kind = parts.next();
            let oid = parts.next();
            if kind == Some("blob") {
                if let Some(oid_str) = oid {
                    let norm = normalize_rel_path(&path_raw)?;
                    entries.push((norm, oid_str.to_string()));
                }
            }
        }

        if entries.is_empty() {
            return Ok(BTreeMap::new());
        }

        let mut batch_in = String::new();
        for (_path, oid) in &entries {
            batch_in.push_str(oid);
            batch_in.push('\n');
        }
        let batch_out =
            self.run_checked(&["cat-file", "--batch"], None, Some(batch_in.as_bytes()))?;
        let mut cursor: &[u8] = &batch_out;
        let mut result = BTreeMap::new();

        for (path, oid) in entries {
            let Some(nl) = cursor.iter().position(|&b| b == b'\n') else {
                return Err(CoreError::Git(format!(
                    "unexpected EOF from git cat-file --batch for {oid}"
                )));
            };
            let header = String::from_utf8_lossy(&cursor[..nl]);
            cursor = &cursor[nl + 1..];
            let mut hparts = header.split_whitespace();
            let _resp_oid = hparts.next();
            let resp_type = hparts.next();
            let size_str = hparts.next();
            if resp_type != Some("blob") {
                return Err(CoreError::Git(format!(
                    "unexpected cat-file response '{header}' for {oid}"
                )));
            }
            let size: usize = size_str
                .and_then(|s| s.parse().ok())
                .ok_or_else(|| CoreError::Git(format!("invalid blob size in '{header}'")))?;
            if cursor.len() < size {
                return Err(CoreError::Git(format!(
                    "truncated blob bytes for {oid}: expected {size}, got {}",
                    cursor.len()
                )));
            }
            let bytes = &cursor[..size];
            cursor = &cursor[size..];
            if cursor.first() == Some(&b'\n') {
                cursor = &cursor[1..];
            }
            result.insert(path, FileContent::from_bytes(bytes));
        }

        Ok(result)
    }

    /// Ensures `pattern` (e.g. `.syncup/`) is present in `<git_dir>/info/exclude`.
    pub fn ensure_excluded(&self, pattern: &str) -> Result<(), CoreError> {
        let git_dir = self.git_dir()?;
        let info_dir = git_dir.join("info");
        fs::create_dir_all(&info_dir)?;
        let exclude_file = info_dir.join("exclude");
        let existing = if exclude_file.exists() {
            fs::read_to_string(&exclude_file)?
        } else {
            String::new()
        };
        if existing.lines().any(|l| l.trim() == pattern) {
            return Ok(());
        }
        let mut updated = existing;
        if !updated.is_empty() && !updated.ends_with('\n') {
            updated.push('\n');
        }
        updated.push_str(pattern);
        updated.push('\n');
        fs::write(&exclude_file, updated.as_bytes())?;
        Ok(())
    }

    /// Runs `git merge-file` on three LF-normalized temporary files and preserves `current`'s BOM and CRLF.
    pub fn merge_text_3way(
        &self,
        current: &FileContent,
        base: &FileContent,
        target: &FileContent,
        prefer_target: bool,
        zdiff3: bool,
    ) -> Result<TextMergeOutcome, CoreError> {
        let (cur_text, cur_bom, cur_crlf) = match current {
            FileContent::Text { text, bom, crlf } => (text.as_str(), *bom, *crlf),
            FileContent::Binary(_) => {
                return Err(CoreError::Git(
                    "merge_text_3way called on binary current file".to_string(),
                ));
            }
        };
        let base_text = match base {
            FileContent::Text { text, .. } => text.as_str(),
            FileContent::Binary(_) => {
                return Err(CoreError::Git(
                    "merge_text_3way called on binary base file".to_string(),
                ));
            }
        };
        let tgt_text = match target {
            FileContent::Text { text, .. } => text.as_str(),
            FileContent::Binary(_) => {
                return Err(CoreError::Git(
                    "merge_text_3way called on binary target file".to_string(),
                ));
            }
        };

        let tmp = tempfile::tempdir()?;
        let cur_p = tmp.path().join("current");
        let base_p = tmp.path().join("base");
        let tgt_p = tmp.path().join("target");
        fs::write(&cur_p, cur_text.as_bytes())?;
        fs::write(&base_p, base_text.as_bytes())?;
        fs::write(&tgt_p, tgt_text.as_bytes())?;

        let cur_s = cur_p.to_string_lossy().into_owned();
        let base_s = base_p.to_string_lossy().into_owned();
        let tgt_s = tgt_p.to_string_lossy().into_owned();

        let mut args = vec!["merge-file", "-p"];
        if zdiff3 {
            args.push("--zdiff3");
        }
        args.extend([
            "-L", "current", "-L", "base", "-L", "target", &cur_s, &base_s, &tgt_s,
        ]);

        let out = self.run_raw(&args, None, None)?;
        let code = out.status.code().unwrap_or(255);
        if !(0..=127).contains(&code) {
            let err = String::from_utf8_lossy(&out.stderr);
            return Err(CoreError::Git(format!(
                "git merge-file failed with code {code}: {}",
                err.trim()
            )));
        }

        if !prefer_target || code == 0 {
            let merged_lf = String::from_utf8_lossy(&out.stdout).replace("\r\n", "\n");
            tracing::debug!(
                has_conflicts = code > 0,
                conflicts = code,
                "3-way text merge completed"
            );
            return Ok(TextMergeOutcome {
                content: FileContent::Text {
                    text: merged_lf,
                    bom: cur_bom,
                    crlf: cur_crlf,
                },
                conflicts: code as usize,
                taken_theirs: 0,
            });
        }

        let mut force_args = vec!["merge-file", "-p", "--theirs"];
        force_args.extend([
            "-L", "current", "-L", "base", "-L", "target", &cur_s, &base_s, &tgt_s,
        ]);
        let forced = self.run_raw(&force_args, None, None)?;
        let fcode = forced.status.code().unwrap_or(255);
        if !(0..=127).contains(&fcode) {
            let err = String::from_utf8_lossy(&forced.stderr);
            return Err(CoreError::Git(format!(
                "git merge-file --theirs failed with code {fcode}: {}",
                err.trim()
            )));
        }
        let merged_lf = String::from_utf8_lossy(&forced.stdout).replace("\r\n", "\n");
        tracing::debug!(
            has_conflicts = false,
            taken_theirs = code,
            "3-way text merge completed"
        );
        Ok(TextMergeOutcome {
            content: FileContent::Text {
                text: merged_lf,
                bom: cur_bom,
                crlf: cur_crlf,
            },
            conflicts: 0,
            taken_theirs: code as usize,
        })
    }

    pub fn hash_object_write(&self, bytes: &[u8]) -> Result<String, CoreError> {
        let out = self.run_checked(&["hash-object", "-w", "--stdin"], None, Some(bytes))?;
        Ok(String::from_utf8_lossy(&out).trim().to_string())
    }

    /// Writes unmerged stages (1=base, 2=ours, 3=theirs) into the Git index so `git status`
    /// and IDE merge tools see a proper conflict.
    pub fn stage_conflict_in_index(
        &self,
        rel_path: &str,
        base_blob: Option<&str>,
        ours_blob: Option<&str>,
        theirs_blob: Option<&str>,
    ) -> Result<(), CoreError> {
        let path = validate_cli_path(rel_path)?;
        let mut info = format!("0 {ZERO_OID}\t{path}\n");
        if let Some(oid) = base_blob {
            info.push_str(&format!("100644 {oid} 1\t{path}\n"));
        }
        if let Some(oid) = ours_blob {
            info.push_str(&format!("100644 {oid} 2\t{path}\n"));
        }
        if let Some(oid) = theirs_blob {
            info.push_str(&format!("100644 {oid} 3\t{path}\n"));
        }
        self.run_checked(
            &["update-index", "--index-info"],
            None,
            Some(info.as_bytes()),
        )?;
        tracing::debug!(path, "staged conflict entries 1/2/3 in git index");
        Ok(())
    }

    /// Creates a synthetic target commit in Git object storage and writes `ORIG_HEAD`,
    /// `MERGE_HEAD`, `MERGE_MODE`, and `MERGE_MSG` so Git treats the paused stage as a live merge.
    pub fn begin_merge_state(
        &self,
        message: &str,
        target_entries: &[(String, Option<Vec<u8>>)],
    ) -> Result<(), CoreError> {
        let head = self.head_sha()?;
        let git_dir = self.git_dir()?;

        let tmp = tempfile::tempdir()?;
        let tmp_index = tmp.path().join("merge-state-index");
        let tmp_index_str = tmp_index.to_string_lossy().into_owned();
        let env = [("GIT_INDEX_FILE", tmp_index_str.as_str())];

        self.run_checked(&["read-tree", "HEAD"], Some(&env), None)?;

        let mut info = String::new();
        for (rel, content) in target_entries {
            let clean = validate_cli_path(rel)?;
            match content {
                Some(bytes) => {
                    let oid = self.hash_object_write(bytes)?;
                    info.push_str(&format!("100644 {oid} 0\t{clean}\n"));
                }
                None => {
                    info.push_str(&format!("0 {ZERO_OID} 0\t{clean}\n"));
                }
            }
        }
        if !info.is_empty() {
            self.run_checked(
                &["update-index", "--index-info"],
                Some(&env),
                Some(info.as_bytes()),
            )?;
        }

        let tree_out = self.run_checked(&["write-tree"], Some(&env), None)?;
        let tree = String::from_utf8_lossy(&tree_out).trim().to_string();

        let id_args = self.identity_args()?;
        let mut commit_args: Vec<&str> = id_args.iter().map(String::as_str).collect();
        commit_args.extend(["commit-tree", &tree, "-m", message]);
        let target_commit_out = self.run_checked(&commit_args, None, None)?;
        let target_commit = String::from_utf8_lossy(&target_commit_out)
            .trim()
            .to_string();

        fs::write(git_dir.join("ORIG_HEAD"), format!("{head}\n"))?;
        fs::write(git_dir.join("MERGE_HEAD"), format!("{target_commit}\n"))?;
        fs::write(git_dir.join("MERGE_MODE"), b"")?;
        fs::write(git_dir.join("MERGE_MSG"), format!("{message}\n"))?;
        tracing::info!(
            theirs_commit = %target_commit,
            entries = target_entries.len(),
            "entered synthetic git merge state"
        );
        Ok(())
    }

    /// Commits the current stage by plumbing on top of `HEAD`, preserving `MERGE_HEAD` as second
    /// parent when present and clearing Git's merge state files. Skips creating an empty commit
    /// when there is no `MERGE_HEAD` and the tree matches `HEAD^{tree}`.
    pub fn commit_stage(&self, message: &str) -> Result<Option<String>, CoreError> {
        let previous = self.head_sha()?;
        let merge_head_out =
            self.run_raw(&["rev-parse", "-q", "--verify", "MERGE_HEAD"], None, None)?;
        let merge_head = if merge_head_out.status.success() {
            Some(
                String::from_utf8_lossy(&merge_head_out.stdout)
                    .trim()
                    .to_string(),
            )
        } else {
            None
        };

        self.run_checked(&["add", "-A", "--", "."], None, None)?;
        let tree_out = self.run_checked(&["write-tree"], None, None)?;
        let tree = String::from_utf8_lossy(&tree_out).trim().to_string();

        if merge_head.is_none() {
            let head_tree_out =
                self.run_raw(&["rev-parse", "-q", "--verify", "HEAD^{tree}"], None, None)?;
            let head_tree = String::from_utf8_lossy(&head_tree_out.stdout)
                .trim()
                .to_string();
            if !head_tree.is_empty() && head_tree == tree {
                return Ok(None);
            }
        }

        let id_args = self.identity_args()?;
        let mut args: Vec<String> = id_args;
        args.push("commit-tree".to_string());
        args.push(tree);
        args.push("-p".to_string());
        args.push(previous.clone());
        if let Some(mh) = merge_head {
            args.push("-p".to_string());
            args.push(mh);
        }
        args.push("-m".to_string());
        args.push(message.to_string());

        let arg_refs: Vec<&str> = args.iter().map(String::as_str).collect();
        let commit_out = self.run_checked(&arg_refs, None, None)?;
        let commit = String::from_utf8_lossy(&commit_out).trim().to_string();

        self.run_checked(&["update-ref", "HEAD", &commit, &previous], None, None)?;

        let git_dir = self.git_dir()?;
        for name in MERGE_STATE_FILES {
            let p = git_dir.join(name);
            if p.exists() {
                let _ = fs::remove_file(p);
            }
        }
        tracing::info!(
            commit_message = message,
            commit = %commit,
            "created stage merge commit"
        );
        Ok(Some(commit))
    }

    pub fn abort_merge(&self) -> Result<(), CoreError> {
        if self.merge_in_progress()? {
            self.run_checked(&["merge", "--abort"], None, None)?;
            tracing::warn!("aborted git merge state");
        }
        Ok(())
    }

    fn identity_args(&self) -> Result<Vec<String>, CoreError> {
        let name = self.run_raw(&["config", "user.name"], None, None)?;
        let email = self.run_raw(&["config", "user.email"], None, None)?;
        let mut args = Vec::new();
        if !name.status.success() || String::from_utf8_lossy(&name.stdout).trim().is_empty() {
            args.push("-c".to_string());
            args.push(format!("user.name={FALLBACK_USER_NAME}"));
        }
        if !email.status.success() || String::from_utf8_lossy(&email.stdout).trim().is_empty() {
            args.push("-c".to_string());
            args.push(format!("user.email={FALLBACK_USER_EMAIL}"));
        }
        Ok(args)
    }
}

impl GitWorkspace for GitRepo {
    fn root(&self) -> &Path {
        self.root()
    }

    fn is_repo(&self) -> Result<bool, CoreError> {
        self.is_repo()
    }

    fn is_clean(&self) -> Result<bool, CoreError> {
        self.is_clean()
    }

    fn head_sha(&self) -> Result<String, CoreError> {
        self.head_sha()
    }

    fn git_dir(&self) -> Result<PathBuf, CoreError> {
        self.git_dir()
    }

    fn current_branch(&self) -> Result<Option<String>, CoreError> {
        self.current_branch()
    }

    fn merge_in_progress(&self) -> Result<bool, CoreError> {
        self.merge_in_progress()
    }

    fn unmerged_conflicts(&self) -> Result<BTreeSet<String>, CoreError> {
        self.unmerged_conflicts()
    }

    fn resolve_commit(&self, rev: &str) -> Result<String, CoreError> {
        self.resolve_commit(rev)
    }

    fn commit_exists(&self, sha: &str) -> Result<bool, CoreError> {
        self.commit_exists(sha)
    }

    fn load_snapshot_from_ref(
        &self,
        rev: &str,
    ) -> Result<BTreeMap<String, FileContent>, CoreError> {
        self.load_snapshot_from_ref(rev)
    }

    fn ensure_excluded(&self, pattern: &str) -> Result<(), CoreError> {
        self.ensure_excluded(pattern)
    }

    fn merge_text_3way(
        &self,
        current: &FileContent,
        base: &FileContent,
        target: &FileContent,
        prefer_target: bool,
        zdiff3: bool,
    ) -> Result<TextMergeOutcome, CoreError> {
        self.merge_text_3way(current, base, target, prefer_target, zdiff3)
    }

    fn hash_object_write(&self, bytes: &[u8]) -> Result<String, CoreError> {
        self.hash_object_write(bytes)
    }

    fn stage_conflict_in_index(
        &self,
        rel_path: &str,
        base_blob: Option<&str>,
        ours_blob: Option<&str>,
        theirs_blob: Option<&str>,
    ) -> Result<(), CoreError> {
        self.stage_conflict_in_index(rel_path, base_blob, ours_blob, theirs_blob)
    }

    fn begin_merge_state(
        &self,
        message: &str,
        target_entries: &[(String, Option<Vec<u8>>)],
    ) -> Result<(), CoreError> {
        self.begin_merge_state(message, target_entries)
    }

    fn commit_stage(&self, message: &str) -> Result<Option<String>, CoreError> {
        self.commit_stage(message)
    }

    fn abort_merge(&self) -> Result<(), CoreError> {
        self.abort_merge()
    }
}
