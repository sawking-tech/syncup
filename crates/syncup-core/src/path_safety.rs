use std::fs;
use std::path::{Path, PathBuf};

use crate::error::CoreError;

/// Normalizes a relative repository path to forward slashes and rejects traversal,
/// absolute/drive paths, empty segments, and control characters.
pub fn normalize_rel_path(raw: &str) -> Result<String, CoreError> {
    if raw.is_empty() {
        return Err(CoreError::InvalidPath {
            path: raw.to_string(),
            reason: "path must not be empty".to_string(),
        });
    }

    if raw.bytes().any(|b| b < 0x20 || b == 0x7f) {
        return Err(CoreError::InvalidPath {
            path: raw.to_string(),
            reason: "path contains control characters or NUL".to_string(),
        });
    }

    let bytes = raw.as_bytes();
    if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
        return Err(CoreError::InvalidPath {
            path: raw.to_string(),
            reason: "drive-prefixed paths are not allowed".to_string(),
        });
    }

    let normalized = raw.replace('\\', "/");
    if normalized.starts_with('/') || normalized.ends_with('/') {
        return Err(CoreError::InvalidPath {
            path: raw.to_string(),
            reason: "path must be relative without leading or trailing slash".to_string(),
        });
    }

    for seg in normalized.split('/') {
        if seg.is_empty() || seg == "." || seg == ".." {
            return Err(CoreError::InvalidPath {
                path: raw.to_string(),
                reason: format!("disallowed path segment '{seg}'"),
            });
        }
    }

    Ok(normalized)
}

/// Validates a path before passing it to an external command after `--`.
pub fn validate_cli_path(path: &str) -> Result<String, CoreError> {
    let normalized = normalize_rel_path(path)?;
    if normalized.starts_with('-') {
        return Err(CoreError::InvalidPath {
            path: path.to_string(),
            reason: "CLI path must not start with '-' (option injection guard)".to_string(),
        });
    }
    Ok(normalized)
}

/// Resolves `rel` inside `root`, ensuring neither path traversal nor existing symlinks
/// allow escaping `root`.
pub fn ensure_inside_root(root: &Path, rel: &str) -> Result<PathBuf, CoreError> {
    let clean = normalize_rel_path(rel)?;
    let canonical_root = fs::canonicalize(root)?;

    let mut cur = canonical_root.clone();
    for seg in clean.split('/') {
        cur.push(seg);
        if let Ok(meta) = fs::symlink_metadata(&cur) {
            if meta.file_type().is_symlink() {
                // Reject symlinks that resolve outside root or dangle into an external target.
                match fs::canonicalize(&cur) {
                    Ok(resolved) if resolved.starts_with(&canonical_root) => {}
                    _ => {
                        return Err(CoreError::PathEscape {
                            path: clean,
                            root: root.to_path_buf(),
                        });
                    }
                }
            }
        }
    }

    if let Some(existing_ancestor) = cur.ancestors().find(|p| p.exists()) {
        let canonical_ancestor = fs::canonicalize(existing_ancestor)?;
        if !canonical_ancestor.starts_with(&canonical_root) {
            return Err(CoreError::PathEscape {
                path: clean,
                root: root.to_path_buf(),
            });
        }
    }

    Ok(root.join(clean.replace('/', std::path::MAIN_SEPARATOR_STR)))
}
