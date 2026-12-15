// SPDX-License-Identifier: GPL-3.0-or-later
//! Integration tests for the SigmaOS chmod port — binary-level
//! differential checks against GNU chmod where deterministic, plus
//! unit coverage of mode_compile/mode_create_from_ref.

use pretty_assertions::assert_eq;
use sigmaos_chmod::{mode_compile, mode_create_from_ref};
use std::fs;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;

fn tmpdir(tag: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("sigchmod-{}-{}", tag, std::process::id()));
    let _ = fs::remove_dir_all(&d);
    fs::create_dir_all(&d).unwrap();
    d
}

fn mode_of(p: &Path) -> u32 {
    fs::metadata(p).unwrap().permissions().mode() & 0o7777
}

// ---------- unit ----------

#[test]
fn mode_compile_octao_and_symbolic() {
    assert!(mode_compile(b"755").is_some());
    assert!(mode_compile(b"u+rwX,go=rX").is_some());
    assert!(mode_compile(b"badmode").is_none());
    assert!(mode_compile(b"").is_none());
}

#[test]
fn mode_create_from_ref_copies_mode() {
    let d = tmpdir("ref");
    let f = d.join("ref");
    fs::write(&f, b"x").unwrap();
    fs::set_permissions(&f, fs::Permissions::from_mode(0o751)).unwrap();
    let ch = mode_create_from_ref(f.as_os_str().as_bytes()).unwrap();
    assert_eq!(ch[0].op, b'=');
    assert_eq!(ch[0].affected, 0o7777);
    assert!(mode_create_from_ref(b"/nonexistent-xyz").is_err());
    let _ = fs::remove_dir_all(&d);
}

// ---------- binary differential ----------

fn run_with(dir: &Path, sig: bool, args: &[&str]) -> (Vec<u8>, Vec<u8>, i32) {
    // argv[0] must be literally "chmod" for both: invoke via PATH.
    let o = Command::new("chmod")
        .args(args)
        .current_dir(dir)
        .env(
            "PATH",
            if sig {
                format!(
                    "{}:{}",
                    Path::new(env!("CARGO_BIN_EXE_chmod"))
                        .parent()
                        .unwrap()
                        .display(),
                    std::env::var("PATH").unwrap_or_default()
                )
            } else {
                format!("/usr/bin:{}", std::env::var("PATH").unwrap_or_default())
            },
        )
        .output()
        .unwrap();
    (o.stdout, o.stderr, o.status.code().unwrap_or(-1))
}

fn snapshot(dir: &Path) -> Vec<(String, u32, String)> {
    fn walk(dir: &Path, prefix: &str, v: &mut Vec<(String, u32, String)>) {
        for e in fs::read_dir(dir).unwrap() {
            let e = e.unwrap();
            let p = e.path();
            let rel = format!("{}/{}", prefix, e.file_name().to_string_lossy());
            let ft = e.file_type().unwrap();
            if ft.is_symlink() {
                v.push((
                    rel,
                    0,
                    fs::read_link(&p).unwrap().to_string_lossy().into_owned(),
                ));
            } else if ft.is_dir() {
                v.push((rel.clone(), mode_of(&p), String::new()));
                walk(&p, &rel, v);
            } else {
                v.push((rel, mode_of(&p), String::new()));
            }
        }
    }
    let mut v = Vec::new();
    walk(dir, "", &mut v);
    v.sort();
    v
}

fn seed(dir: &Path) {
    fs::create_dir_all(dir.join("tree/sub/deep")).unwrap();
    fs::create_dir_all(dir.join("tree/unreadable/sub")).unwrap();
    for f in [
        "tree/f1",
        "tree/sub/f2",
        "tree/sub/deep/f3",
        "tree/unreadable/inner",
    ] {
        fs::write(dir.join(f), b"x").unwrap();
        fs::set_permissions(dir.join(f), fs::Permissions::from_mode(0o644)).unwrap();
    }
    for d in [
        "tree",
        "tree/sub",
        "tree/sub/deep",
        "tree/unreadable",
        "tree/unreadable/sub",
    ] {
        fs::set_permissions(dir.join(d), fs::Permissions::from_mode(0o755)).unwrap();
    }
    std::os::unix::fs::symlink("f1", dir.join("tree/link")).unwrap();
    std::os::unix::fs::symlink("/nonexistent", dir.join("tree/dangle")).unwrap();
    std::os::unix::fs::symlink("sub", dir.join("tree/slinkdir")).unwrap();
}

fn restore_access(dir: &Path) {
    // chmod -R u+rwx equivalent so snapshot can descend.
    let _ = Command::new("/usr/bin/chmod")
        .args(["-R", "u+rwx"])
        .arg(dir)
        .status();
}

fn assert_same(tag: &str, args: &[&str]) {
    let base = tmpdir(tag);
    let g = base.join("g");
    let s = base.join("s");
    fs::create_dir_all(&g).unwrap();
    fs::create_dir_all(&s).unwrap();
    seed(&g);
    seed(&s);
    let (go, ge, grc) = run_with(&g, false, args);
    let (so, se, src) = run_with(&s, true, args);
    assert_eq!(
        (
            String::from_utf8_lossy(&go),
            String::from_utf8_lossy(&ge),
            grc
        ),
        (
            String::from_utf8_lossy(&so),
            String::from_utf8_lossy(&se),
            src
        ),
        "args {:?}",
        args
    );
    restore_access(&g);
    restore_access(&s);
    assert_eq!(snapshot(&g), snapshot(&s), "tree args {:?}", args);
    let _ = fs::remove_dir_all(&base);
}

#[test]
fn differential_matrix() {
    for args in [
        vec!["600", "tree/f1"],
        vec!["u+x", "tree"],
        vec!["-R", "700", "tree"],
        vec!["-Rv", "750", "tree"],
        vec!["-Rc", "o-rx", "tree"],
        vec!["-R", "-v", "u=rwX,go=rX", "tree"],
        vec!["--reference=tree/f1", "tree/sub/f2"],
        vec!["--reference=missing", "tree/f1"],
        vec!["-w", "tree/f1"],
        vec!["-w", "tree"],
        vec!["-R", "--preserve-root", "/"],
        vec!["-R", "tree/link"],
        vec!["-R", "tree/slinkdir"],
        vec!["-v", "000", "tree/link", "tree/dangle", "tree/f1"],
        vec!["-c", "444", "tree/f1", "tree/sub/f2"],
        vec!["-R", "-v", "tree"],
        vec!["-f", "-R", "/nonexistent1", "/nonexistent2"],
        vec!["-cv", "u+rwX", "tree"],
        vec!["-R", "-c", "a-x", "tree"],
        vec!["--", "600", "tree/f1"],
        vec!["-R", "u=rwX,go=", "tree"],
        vec!["-R", "g=u", "tree"],
        vec!["-R", "a+X", "tree"],
        vec!["-R", "--reference=tree/f1", "tree"],
        vec!["4755", "tree/f1"],
        vec!["-644", "tree/f1"],
        vec!["-s", "tree/f1"],
        vec!["badmode", "tree/f1"],
        vec!["-R", "nonexistent", "tree/f1"],
        vec!["755"],
        vec![],
        vec!["--reference=tree/sub", "tree"],
    ] {
        assert_same(&format!("case{}", args.join("_")), &args);
    }
}

#[test]
fn help_version_match() {
    let d = tmpdir("hv");
    let (go, _, grc) = run_with(&d, false, &["--help"]);
    let (so, _, src) = run_with(&d, true, &["--help"]);
    assert_eq!(grc, src);
    assert_eq!(String::from_utf8_lossy(&go), String::from_utf8_lossy(&so));
    let (go, _, _) = run_with(&d, false, &["--version"]);
    let (so, _, _) = run_with(&d, true, &["--version"]);
    assert_eq!(go, so);
    let _ = fs::remove_dir_all(&d);
}
