use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::Instant;

use serde::{Deserialize, Serialize};

use crate::error::CoreError;
use crate::path_safety::normalize_rel_path;

const UTF8_BOM: [u8; 3] = [0xEF, 0xBB, 0xBF];

/// In-memory file representation preserving UTF-8 BOM, CRLF/LF style, and exact binary bytes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FileContent {
    Text { text: String, bom: bool, crlf: bool },
    Binary(Vec<u8>),
}

impl FileContent {
    /// Decodes raw bytes as UTF-8 text (LF-normalized internally) or `Binary` when
    /// NUL bytes or invalid UTF-8 sequences are present.
    pub fn from_bytes(bytes: &[u8]) -> Self {
        let bom = bytes.starts_with(&UTF8_BOM);
        let payload = if bom { &bytes[UTF8_BOM.len()..] } else { bytes };
        if payload.contains(&0) {
            return Self::Binary(bytes.to_vec());
        }
        match std::str::from_utf8(payload) {
            Ok(s) => {
                let crlf = s.contains("\r\n");
                let text = s.replace("\r\n", "\n");
                Self::Text { text, bom, crlf }
            }
            Err(_) => Self::Binary(bytes.to_vec()),
        }
    }

    /// Convenience constructor for plain UTF-8 LF text in memory and tests.
    pub fn from_text(text: impl Into<String>) -> Self {
        let raw = text.into();
        let crlf = raw.contains("\r\n");
        Self::Text {
            text: raw.replace("\r\n", "\n"),
            bom: false,
            crlf,
        }
    }

    /// Serializes back to bytes, restoring CRLF and UTF-8 BOM if present.
    pub fn to_bytes(&self) -> Vec<u8> {
        match self {
            Self::Binary(bytes) => bytes.clone(),
            Self::Text { text, bom, crlf } => {
                let rendered = if *crlf {
                    text.replace('\n', "\r\n")
                } else {
                    text.clone()
                };
                let mut out = Vec::with_capacity(rendered.len() + if *bom { 3 } else { 0 });
                if *bom {
                    out.extend_from_slice(&UTF8_BOM);
                }
                out.extend_from_slice(rendered.as_bytes());
                out
            }
        }
    }

    pub fn is_binary(&self) -> bool {
        matches!(self, Self::Binary(_))
    }

    /// Compares file content ignoring line endings and BOM on text files,
    /// and comparing exact bytes on binary files.
    pub fn same_content_as(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Text { text: a, .. }, Self::Text { text: b, .. }) => a == b,
            (Self::Binary(a), Self::Binary(b)) => a == b,
            _ => false,
        }
    }
}

/// Classification of how a path changed from `base` to `target`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum DiffKind {
    Add,
    Update,
    Delete,
}

/// Three in-memory tree snapshots: `base`, `target`, and `current`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Snapshots {
    pub base: BTreeMap<String, FileContent>,
    pub target: BTreeMap<String, FileContent>,
    pub current: BTreeMap<String, FileContent>,
}

impl Snapshots {
    /// Returns all relative paths whose content differs between `base` and `target`.
    pub fn diff_paths(&self) -> BTreeSet<String> {
        let mut all = BTreeSet::new();
        all.extend(self.base.keys().cloned());
        all.extend(self.target.keys().cloned());
        all.into_iter()
            .filter(|p| match (self.base.get(p), self.target.get(p)) {
                (Some(b), Some(t)) => !b.same_content_as(t),
                (None, None) => false,
                _ => true,
            })
            .collect()
    }

    /// Returns the diff kind from `base` to `target`, or `None` if unchanged.
    pub fn diff_kind(&self, path: &str) -> Option<DiffKind> {
        match (self.base.get(path), self.target.get(path)) {
            (None, Some(_)) => Some(DiffKind::Add),
            (Some(_), None) => Some(DiffKind::Delete),
            (Some(b), Some(t)) if !b.same_content_as(t) => Some(DiffKind::Update),
            _ => None,
        }
    }

    /// Returns true when both `current` and `target` modified/added/deleted `path`
    /// differently relative to `base`.
    pub fn is_both_changed(&self, path: &str) -> bool {
        match (
            self.base.get(path),
            self.target.get(path),
            self.current.get(path),
        ) {
            // Add/Add conflict when current already has a different file at the path.
            (None, Some(t), Some(c)) => !c.same_content_as(t),
            // Modify/Delete or Update/Update conflict.
            (Some(b), Some(t), Some(c)) => {
                !b.same_content_as(c) && !b.same_content_as(t) && !c.same_content_as(t)
            }
            (Some(b), None, Some(c)) => !b.same_content_as(c),
            (Some(b), Some(t), None) => !b.same_content_as(t),
            _ => false,
        }
    }
}

/// Source specification for loading a `base` or `target` snapshot.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SnapshotSource {
    Directory(PathBuf),
    GitRef { repo: PathBuf, rev: String },
}

/// Recursively loads all regular files under `root`, skipping `.git` and `.syncup`.
pub fn load_from_directory(root: &Path) -> Result<BTreeMap<String, FileContent>, CoreError> {
    let started = Instant::now();
    let mut out = BTreeMap::new();
    if !root.exists() {
        return Err(CoreError::Io(std::io::Error::new(
            std::io::ErrorKind::NotFound,
            format!("snapshot directory '{}' does not exist", root.display()),
        )));
    }
    walk_dir(root, root, &mut out)?;
    tracing::debug!(
        root = %root.display(),
        files = out.len(),
        elapsed_ms = started.elapsed().as_millis() as u64,
        "loaded directory snapshot"
    );
    Ok(out)
}

fn walk_dir(
    root: &Path,
    dir: &Path,
    out: &mut BTreeMap<String, FileContent>,
) -> Result<(), CoreError> {
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let name = entry.file_name();
        let name_str = name.to_string_lossy();
        if name_str == ".git" || name_str == ".syncup" {
            continue;
        }
        let path = entry.path();
        let ftype = entry.file_type()?;
        if ftype.is_dir() {
            walk_dir(root, &path, out)?;
        } else if ftype.is_file() {
            let rel = path
                .strip_prefix(root)
                .map_err(|e| CoreError::InvalidPath {
                    path: path.display().to_string(),
                    reason: e.to_string(),
                })?;
            let rel_str = normalize_rel_path(&rel.to_string_lossy())?;
            let bytes = fs::read(&path)?;
            out.insert(rel_str, FileContent::from_bytes(&bytes));
        }
    }
    Ok(())
}

/// Symbol movements and deletions between `base` and `target` symbol indices.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct IndexDelta {
    /// `(symbol, old_path, new_path)`
    pub moved: Vec<(String, String, String)>,
    /// `(symbol, old_path)`
    pub deleted: Vec<(String, String)>,
}

/// Computes deterministic `IndexDelta` from `base` and `target` symbol maps (`symbol -> path`).
pub fn diff_indices(
    base_idx: &BTreeMap<String, String>,
    target_idx: &BTreeMap<String, String>,
) -> IndexDelta {
    let mut moved = Vec::new();
    let mut deleted = Vec::new();

    for (sym, old_p) in base_idx {
        match target_idx.get(sym) {
            Some(new_p) if new_p != old_p => {
                moved.push((sym.clone(), old_p.clone(), new_p.clone()));
            }
            None => {
                deleted.push((sym.clone(), old_p.clone()));
            }
            _ => {}
        }
    }

    moved.sort();
    deleted.sort();
    IndexDelta { moved, deleted }
}
