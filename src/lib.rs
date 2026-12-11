//! chmod — change file mode bits.
#![forbid(unsafe_code)]

use rustix::fs::{chmod, Mode};
use std::fs;
use std::io;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;

/// Parse symbolic or numeric mode spec against `current` mode.
pub fn parse_mode(spec: &str, current: u32) -> io::Result<u32> {
    if !spec.is_empty() && spec.chars().all(|c| c.is_ascii_digit()) {
        return spec
            .parse::<u32>()
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "bad mode"));
    }
    let mut mode = current & 0o7777;
    for clause in spec.split(',') {
        let clause = clause.trim();
        if clause.is_empty() {
            continue;
        }
        // leading who letters
        let mut who = 0u32;
        let mut idx = 0;
        for c in clause.chars() {
            match c {
                'u' => who |= 0o400,
                'g' => who |= 0o200,
                'o' => who |= 0o100,
                'a' => who |= 0o777,
                _ => break,
            }
            idx += c.len_utf8();
        }
        let rest = &clause[idx..];
        let perm_mask = perm_bits(who);
        let op_pos = rest.find(['+', '-', '=']);
        let Some(op_pos) = op_pos else { continue };
        let op = rest.as_bytes()[op_pos] as char;
        let perms = &rest[op_pos + 1..];
        let mut bits = 0u32;
        for c in perms.chars() {
            bits |= match c {
                'r' => 0o444,
                'w' => 0o222,
                'x' | 'X' => 0o111,
                's' => 0o6000,
                't' => 0o1000,
                'u' => mode & 0o7000,
                'g' => mode & 0o0070,
                'o' => mode & 0o0007,
                _ => 0,
            };
        }
        let target = bits & perm_mask;
        match op {
            '+' => mode |= target,
            '-' => mode &= !target,
            '=' => mode = (mode & !perm_mask) | target,
            _ => {}
        }
    }
    Ok(mode & 0o7777)
}

/// Convert who-flags (0o400=user,0o200=group,0o100=other,0o777=all) to perm bits.
fn perm_bits(who: u32) -> u32 {
    let mut p = 0u32;
    if who & 0o400 != 0 || who == 0o777 {
        p |= 0o4700; // rwx for user + suid/sgid handled separately
    }
    if who & 0o200 != 0 || who == 0o777 {
        p |= 0o070;
    }
    if who & 0o100 != 0 || who == 0o777 {
        p |= 0o007;
    }
    // special bits apply globally for s/t
    p
}

/// Change mode of a path (follows symlinks).
pub fn change_mode(path: &str, mode: u32) -> io::Result<()> {
    chmod(Path::new(path), Mode::from_bits_truncate(mode))
        .map_err(|e| io::Error::other(e.to_string()))
}

/// Get current mode bits.
pub fn current_mode(path: &str) -> io::Result<u32> {
    Ok(fs::metadata(path)?.permissions().mode() & 0o7777)
}
