use std::fs;

use rstest::rstest;
use syncup_core::{CoreError, FileTransaction};

#[test]
fn atomic_commit_writes_deletes_and_cleans_emptied_dirs_and_temp_suffixes() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();

    fs::create_dir_all(root.join("old/sub")).unwrap();
    fs::write(root.join("old/sub/remove.txt"), b"bye").unwrap();
    fs::write(root.join("keep.txt"), b"original").unwrap();

    let mut tx = FileTransaction::new(root);
    tx.write("new/nested/hello.txt", b"world".to_vec());
    tx.write("keep.txt", b"updated".to_vec());
    tx.delete("old/sub/remove.txt");
    tx.delete("missing/nonexistent.txt");

    let value = tx.commit(|| Ok(42)).expect("commit must succeed");
    assert_eq!(value, 42);

    assert_eq!(
        fs::read(root.join("new/nested/hello.txt")).unwrap(),
        b"world"
    );
    assert_eq!(fs::read(root.join("keep.txt")).unwrap(), b"updated");
    assert!(!root.join("old/sub/remove.txt").exists());
    assert!(!root.join("old/sub").exists());
    assert!(!root.join("old").exists());
    assert!(!root.join("keep.txt.syncup-old").exists());
    assert!(!root.join("keep.txt.syncup-new").exists());
    assert!(!root.join("new/nested/hello.txt.syncup-new").exists());
}

#[derive(Clone, Copy)]
enum RollbackTarget {
    OverwriteExisting,
    BrandNewFile,
    DeleteExisting,
    GuardExisting,
    GuardNewInside,
}

#[rstest]
#[case(RollbackTarget::OverwriteExisting)]
#[case(RollbackTarget::BrandNewFile)]
#[case(RollbackTarget::DeleteExisting)]
#[case(RollbackTarget::GuardExisting)]
#[case(RollbackTarget::GuardNewInside)]
fn rollback_restores_filesystem_state_on_post_apply_error(#[case] target: RollbackTarget) {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();

    let mut tx = FileTransaction::new(root);
    let mut create_inside_cb: Option<&str> = None;
    let mut overwrite_inside_cb: Option<&str> = None;

    match target {
        RollbackTarget::OverwriteExisting => {
            fs::write(root.join("modified.txt"), b"before").unwrap();
            tx.write("modified.txt", b"after".to_vec());
        }
        RollbackTarget::BrandNewFile => {
            tx.write("brand_new.txt", b"fresh".to_vec());
        }
        RollbackTarget::DeleteExisting => {
            fs::write(root.join("deleted.txt"), b"stay").unwrap();
            tx.delete("deleted.txt");
        }
        RollbackTarget::GuardExisting => {
            fs::write(root.join("guarded_existing.txt"), b"guard-v1").unwrap();
            tx.guard("guarded_existing.txt");
            overwrite_inside_cb = Some("guarded_existing.txt");
        }
        RollbackTarget::GuardNewInside => {
            tx.guard("guarded_created_inside.txt");
            create_inside_cb = Some("guarded_created_inside.txt");
        }
    }

    let err = tx
        .commit::<_, ()>(|| {
            if let Some(rel) = overwrite_inside_cb {
                fs::write(root.join(rel), b"guard-corrupted").unwrap();
            }
            if let Some(rel) = create_inside_cb {
                fs::write(root.join(rel), b"leaked").unwrap();
            }
            Err(CoreError::OperationFailed {
                op: "side_effect".to_string(),
                message: "simulated boom".to_string(),
            })
        })
        .unwrap_err();
    assert!(matches!(err, CoreError::OperationFailed { .. }));

    match target {
        RollbackTarget::OverwriteExisting => {
            assert_eq!(fs::read(root.join("modified.txt")).unwrap(), b"before");
            assert!(!root.join("modified.txt.syncup-old").exists());
        }
        RollbackTarget::BrandNewFile => {
            assert!(!root.join("brand_new.txt").exists());
        }
        RollbackTarget::DeleteExisting => {
            assert_eq!(fs::read(root.join("deleted.txt")).unwrap(), b"stay");
        }
        RollbackTarget::GuardExisting => {
            assert_eq!(
                fs::read(root.join("guarded_existing.txt")).unwrap(),
                b"guard-v1"
            );
            assert!(!root.join("guarded_existing.txt.syncup-old").exists());
        }
        RollbackTarget::GuardNewInside => {
            assert!(!root.join("guarded_created_inside.txt").exists());
        }
    }
}

#[derive(Clone, Copy)]
enum UnsafeOp {
    Write,
    Delete,
    Guard,
}

#[rstest]
#[case(UnsafeOp::Write)]
#[case(UnsafeOp::Delete)]
#[case(UnsafeOp::Guard)]
fn transaction_rejects_unsafe_paths(#[case] op: UnsafeOp) {
    let dir = tempfile::tempdir().unwrap();
    let mut tx = FileTransaction::new(dir.path());
    match op {
        UnsafeOp::Write => tx.write("../outside.txt", b"evil".to_vec()),
        UnsafeOp::Delete => tx.delete("../outside.txt"),
        UnsafeOp::Guard => tx.guard("../outside.txt"),
    }
    let err = tx.commit(|| Ok(())).unwrap_err();
    assert!(matches!(err, CoreError::InvalidPath { .. }));
}
