use pretty_assertions::assert_eq;
use sigmaos_chmod::{change_mode, current_mode, parse_mode};
use std::fs;

#[test]
fn parses_numeric() {
    assert_eq!(parse_mode("755", 0).unwrap(), 0o755);
    assert_eq!(parse_mode("644", 0).unwrap(), 0o644);
}

#[test]
fn parses_symbolic() {
    assert_eq!(parse_mode("u+x", 0o644).unwrap() & 0o100, 0o100);
    assert_eq!(parse_mode("go-w", 0o666).unwrap() & 0o022, 0);
}

#[test]
fn changes_mode() {
    let p = std::env::temp_dir().join(format!("sigchmod-{}", std::process::id()));
    fs::write(&p, b"x").unwrap();
    change_mode(p.to_str().unwrap(), 0o600).unwrap();
    assert_eq!(current_mode(p.to_str().unwrap()).unwrap(), 0o600);
    let _ = fs::remove_file(&p);
}
