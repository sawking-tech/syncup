use rstest::rstest;

use syncup_core::path_safety::{ensure_inside_root, normalize_rel_path, validate_cli_path};

#[rstest]
#[case("a/b/c.txt", "a/b/c.txt")]
#[case(r"a\b\c.txt", "a/b/c.txt")]
#[case("README.md", "README.md")]
#[case("src/-dash-inside.txt", "src/-dash-inside.txt")]
fn normalize_rel_path_accepts_valid_relative_paths(#[case] raw: &str, #[case] expected: &str) {
    assert_eq!(normalize_rel_path(raw).unwrap(), expected);
}

#[rstest]
#[case("")]
#[case("/")]
#[case(".")]
#[case("./")]
#[case("./src/./lib.rs")]
#[case("/etc/passwd")]
#[case(r"C:\Windows\win.ini")]
#[case("../outside.txt")]
#[case("dir/../../outside.txt")]
#[case("a/\0/b")]
#[case("a/\nb")]
#[case("a/\rb")]
fn normalize_rel_path_rejects_unsafe_paths(#[case] bad: &str) {
    assert!(normalize_rel_path(bad).is_err(), "must reject {bad:?}");
}

#[rstest]
#[case("-rf", false)]
#[case("--option", false)]
#[case("src/-dash-inside.txt", true)]
#[case(r"a\b.txt", true)]
fn validate_cli_path_blocks_flag_prefixes(#[case] raw: &str, #[case] ok: bool) {
    let res = validate_cli_path(raw);
    assert_eq!(res.is_ok(), ok, "unexpected validate_cli_path({raw:?})");
}

#[rstest]
#[case("sub/file.txt", true)]
#[case("../escape", false)]
#[case("a/../../escape.txt", false)]
fn ensure_inside_root_checks_containment(#[case] rel: &str, #[case] ok: bool) {
    let tmp = tempfile::tempdir().unwrap();
    let res = ensure_inside_root(tmp.path(), rel);
    assert_eq!(res.is_ok(), ok);
    if ok {
        assert!(res.unwrap().starts_with(tmp.path()));
    }
}
