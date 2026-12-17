use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::Instant;

use crate::error::CoreError;
use crate::path_safety::ensure_inside_root;

const NEW_SUFFIX: &str = ".syncup-new";
const OLD_SUFFIX: &str = ".syncup-old";

fn append_suffix(path: &Path, suffix: &str) -> PathBuf {
    let mut s = path.as_os_str().to_os_string();
    s.push(suffix);
    PathBuf::from(s)
}

/// Transactional file writer and deleter with rollback on error.
///
/// New contents are staged beside their targets (`*.syncup-new`), originals are swapped
/// to `*.syncup-old`, and any error inside the commit callback rolls back all changes
/// in reverse order.
pub struct FileTransaction {
    root: PathBuf,
    pending: BTreeMap<String, Option<Vec<u8>>>,
    guarded: Vec<String>,
}

impl FileTransaction {
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self {
            root: root.into(),
            pending: BTreeMap::new(),
            guarded: Vec::new(),
        }
    }

    pub fn write(&mut self, relative_path: impl Into<String>, content: Vec<u8>) {
        self.pending.insert(relative_path.into(), Some(content));
    }

    pub fn delete(&mut self, relative_path: impl Into<String>) {
        self.pending.insert(relative_path.into(), None);
    }

    /// Marks an existing file that an operation inside `commit` may modify in place
    /// so it is backed up and restored if the transaction fails.
    pub fn guard(&mut self, relative_path: impl Into<String>) {
        self.guarded.push(relative_path.into());
    }

    /// Stages all pending writes, swaps them in, guards extra paths, and runs `inside`.
    /// On error, rolls back all swapped and guarded files in reverse order.
    pub fn commit<F, T>(self, inside: F) -> Result<T, CoreError>
    where
        F: FnOnce() -> Result<T, CoreError>,
    {
        let started = Instant::now();
        let writes = self.pending.values().filter(|v| v.is_some()).count();
        let deletes = self.pending.values().filter(|v| v.is_none()).count();
        let guards = self.guarded.len();
        tracing::debug!(writes, deletes, guards, "starting file transaction");

        let mut resolved_pending: Vec<(PathBuf, Option<Vec<u8>>)> =
            Vec::with_capacity(self.pending.len());
        for (rel, content) in &self.pending {
            let full = ensure_inside_root(&self.root, rel)?;
            resolved_pending.push((full, content.clone()));
        }

        let mut resolved_guarded: Vec<PathBuf> = Vec::with_capacity(self.guarded.len());
        for rel in &self.guarded {
            resolved_guarded.push(ensure_inside_root(&self.root, rel)?);
        }

        let mut created_folders: Vec<PathBuf> = Vec::new();
        let mut staged_paths: Vec<PathBuf> = Vec::new();
        let mut swapped: Vec<(PathBuf, bool)> = Vec::new();

        let run_result: Result<T, CoreError> = (|| {
            for (target, content) in &resolved_pending {
                if let Some(bytes) = content {
                    create_parent_folders(target, &mut created_folders)?;
                    let new_path = append_suffix(target, NEW_SUFFIX);
                    fs::write(&new_path, bytes)?;
                    staged_paths.push(new_path);
                }
            }

            for (target, content) in &resolved_pending {
                let existed = fs::symlink_metadata(target).is_ok();
                if existed {
                    let old_path = append_suffix(target, OLD_SUFFIX);
                    if old_path.exists() {
                        let _ = fs::remove_file(&old_path);
                    }
                    fs::rename(target, &old_path)?;
                }
                swapped.push((target.clone(), existed));
                if content.is_some() {
                    let new_path = append_suffix(target, NEW_SUFFIX);
                    fs::rename(&new_path, target)?;
                }
            }

            let mut tracked: BTreeSet<PathBuf> = swapped.iter().map(|(p, _)| p.clone()).collect();
            for target in &resolved_guarded {
                if !tracked.insert(target.clone()) {
                    continue;
                }
                if target.is_file() {
                    let old_path = append_suffix(target, OLD_SUFFIX);
                    fs::copy(target, &old_path)?;
                    swapped.push((target.clone(), true));
                } else if fs::symlink_metadata(target).is_err() {
                    swapped.push((target.clone(), false));
                }
            }

            inside()
        })();

        match run_result {
            Ok(val) => {
                for (target, _) in &swapped {
                    let old_path = append_suffix(target, OLD_SUFFIX);
                    if old_path.exists() {
                        let _ = fs::remove_file(&old_path);
                    }
                }
                remove_emptied_folders(&self.root, &resolved_pending);
                tracing::info!(
                    writes,
                    deletes,
                    elapsed_ms = started.elapsed().as_millis() as u64,
                    "file transaction committed"
                );
                Ok(val)
            }
            Err(cause) => {
                tracing::warn!(
                    writes,
                    deletes,
                    error = %cause,
                    "file transaction failed; rolling back"
                );
                let not_back = rollback(&swapped);
                for staged in &staged_paths {
                    if staged.exists() {
                        let _ = fs::remove_file(staged);
                    }
                }
                remove_created_folders(&created_folders);
                if not_back.is_empty() {
                    Err(cause)
                } else {
                    let details: Vec<String> = not_back
                        .into_iter()
                        .map(|p| p.display().to_string())
                        .collect();
                    Err(CoreError::Transaction(format!(
                        "{cause}; rollback could not restore: {}",
                        details.join(", ")
                    )))
                }
            }
        }
    }
}

fn create_parent_folders(target: &Path, created: &mut Vec<PathBuf>) -> Result<(), CoreError> {
    let Some(parent) = target.parent() else {
        return Ok(());
    };
    let mut missing = Vec::new();
    let mut cur = Some(parent);
    while let Some(dir) = cur {
        if dir.exists() {
            break;
        }
        missing.push(dir.to_path_buf());
        cur = dir.parent();
    }
    missing.reverse();
    created.extend(missing);
    fs::create_dir_all(parent)?;
    Ok(())
}

fn remove_created_folders(created: &[PathBuf]) {
    for dir in created.iter().rev() {
        if dir.is_dir() {
            let is_empty = fs::read_dir(dir)
                .map(|mut d| d.next().is_none())
                .unwrap_or(false);
            if is_empty {
                let _ = fs::remove_dir(dir);
            }
        }
    }
}

fn remove_emptied_folders(root: &Path, pending: &[(PathBuf, Option<Vec<u8>>)]) {
    let Ok(canonical_root) = fs::canonicalize(root) else {
        return;
    };
    for (target, content) in pending {
        if content.is_some() {
            continue;
        }
        let mut dir_opt = target.parent().map(Path::to_path_buf);
        while let Some(dir) = dir_opt {
            let Ok(canonical_dir) = fs::canonicalize(&dir) else {
                break;
            };
            if canonical_dir == canonical_root || !canonical_dir.starts_with(&canonical_root) {
                break;
            }
            let is_empty = fs::read_dir(&dir)
                .map(|mut d| d.next().is_none())
                .unwrap_or(false);
            if !is_empty {
                break;
            }
            if fs::remove_dir(&dir).is_err() {
                break;
            }
            dir_opt = dir.parent().map(Path::to_path_buf);
        }
    }
}

fn rollback(swapped: &[(PathBuf, bool)]) -> Vec<PathBuf> {
    let mut not_back = Vec::new();
    for (target, existed) in swapped.iter().rev() {
        let old_path = append_suffix(target, OLD_SUFFIX);
        let res = if *existed && old_path.exists() {
            if target.exists() {
                let _ = fs::remove_file(target);
            }
            fs::rename(&old_path, target)
        } else if !*existed && target.exists() {
            fs::remove_file(target)
        } else {
            Ok(())
        };
        if res.is_err() {
            not_back.push(target.clone());
        }
    }
    not_back
}
