// SPDX-License-Identifier: GPL-3.0-or-later
//! Faithful port of the GNU coreutils chmod(1) support core:
//! quotearg locale/shell quoting for diagnostics, lib/modechange.c
//! (mode_compile/mode_adjust — octal + [ugoa][+-=][rwxXstugo]
//! symbolic modes, COPY_EXISTING/X_IF_ANY_X), mode_create_from_ref,
//! strmode-style permission strings, and the chmod.c engine: an
//! fts()-equivalent walk (FTS_COMFOLLOW|FTS_PHYSICAL|FTS_DEFER_STAT
//! semantics — stat for operands, lstat for children, FTS_NS retry,
//! FTS_SLNONE dangling-symlink operands, FTS_DNR unreadable dirs,
//! FTS_DC ancestor-cycle warnings, --preserve-root dev+ino failsafe),
//! change_status machine with -v/-c describe_change output,
//! mode_changed() unusual-bit re-stat, and diagnose_surprises for
//! -rwx-style mode options.
#![allow(missing_docs)]

use std::sync::OnceLock;

// ------------------------------------------------------------------
// Locale detection (gnulib gettext_quote / MB_CUR_MAX)
// ------------------------------------------------------------------

/// Whether the locale codeset is UTF-8 (single-byte locales get ''
/// quotes and per-byte isprint checks, like MB_CUR_MAX == 1).
pub fn is_utf8_locale() -> bool {
    static UTF8: OnceLock<bool> = OnceLock::new();
    *UTF8.get_or_init(|| {
        // SAFETY: one-time locale probe at first use.
        unsafe {
            libc::setlocale(libc::LC_ALL, c"".as_ptr());
            let cs = libc::nl_langinfo(libc::CODESET);
            if cs.is_null() {
                return false;
            }
            let v = std::ffi::CStr::from_ptr(cs).to_string_lossy();
            let u = v.to_ascii_uppercase();
            u.contains("UTF-8") || u.contains("UTF8")
        }
    })
}

fn unibyte_locale() -> bool {
    !is_utf8_locale()
}

// ------------------------------------------------------------------
// quotearg: faithful port of quotearg_buffer_restyled for the styles
// pathchk needs (shell_escape+colon, shell_escape_always, locale).
// ------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq)]
enum QStyle {
    /// Resolved shell_always_quoting_style (all shell styles resolve
    /// to this inside quotearg_buffer_restyled).
    ShellAlways,
    /// c_quoting_style (single-quote restyle).
    CQuote,
    /// locale_quoting_style.
    Locale,
}

struct QState {
    out: Vec<u8>,
    elide: bool,
    style: QStyle,
    escaping: bool,
    pending_shell_escape_end: bool,
    encountered_single_quote: bool,
    all_compat: bool,
    unibyte: bool,
    qtt_colon: bool,
}

impl QState {
    #[inline]
    fn store(&mut self, c: u8) {
        self.out.push(c);
    }

    /// START_ESC — Err means C `goto force_outer_quoting_style`.
    fn start_esc(&mut self) -> Result<(), ()> {
        if self.elide {
            return Err(());
        }
        self.escaping = true;
        if self.style == QStyle::ShellAlways && !self.pending_shell_escape_end {
            self.store(b'\'');
            self.store(b'$');
            self.store(b'\'');
            self.pending_shell_escape_end = true;
        }
        self.store(b'\\');
        Ok(())
    }

    /// END_ESC — runs before every store_c.
    fn end_esc(&mut self) {
        if self.pending_shell_escape_end && !self.escaping {
            self.store(b'\'');
            self.store(b'\'');
            self.pending_shell_escape_end = false;
        }
    }
}

/// UTF-8 quote marks for locale_quoting_style (gettext_quote fallback).
fn locale_quotes() -> (&'static [u8], &'static [u8]) {
    if is_utf8_locale() {
        ("\u{2018}".as_bytes(), "\u{2019}".as_bytes())
    } else {
        (b"'", b"'")
    }
}

/// scan one char / multibyte sequence: (length, printable)
fn scan_mb(arg: &[u8], i: usize, unibyte: bool) -> (usize, bool) {
    if unibyte {
        let c = arg[i];
        return (1, (0x20..=0x7e).contains(&c));
    }
    let rest = &arg[i..];
    match std::str::from_utf8(rest) {
        Ok(s) => {
            let ch = s.chars().next().unwrap();
            (ch.len_utf8(), is_c32print(ch))
        }
        Err(e) => {
            let v = e.valid_up_to();
            if v > 0 {
                let ch = std::str::from_utf8(&rest[..v])
                    .unwrap()
                    .chars()
                    .next()
                    .unwrap();
                (ch.len_utf8(), is_c32print(ch))
            } else {
                (1, false)
            }
        }
    }
}

extern "C" {
    /// POSIX iswprint(3); wint_t is u32 on Linux.
    fn iswprint(wc: u32) -> i32;
}

/// gnulib c32isprint on glibc/Linux resolves to the system iswprint(3)
/// under the (already set) locale.
fn is_c32print(ch: char) -> bool {
    // SAFETY: iswprint is always safe to call; the locale was set by
    // is_utf8_locale() before any multibyte scan.
    unsafe { iswprint(ch as u32) != 0 }
}

/// Result of one quotearg_buffer_restyled pass: output bytes plus the
/// state variables that persist across C's `goto process_input`
/// re-run (pending_shell_escape_end, encountered_single_quote,
/// all_c_and_shell_quote_compat are declared before the label in
/// coreutils 9.4's quotearg.c and therefore carry over).
#[derive(Default)]
pub struct QResult {
    out: Vec<u8>,
    pending_end: bool,
    all_compat: bool,
    encountered_sq: bool,
}

/// One pass of quotearg_buffer_restyled.
/// `pending0` seeds pending_shell_escape_end (nonzero only on the
/// C-faithful re-run after the single-quote scan pass).
/// Err(()) == C `goto force_outer_quoting_style`.
fn quotearg_pass(
    arg: &[u8],
    elide: bool,
    style: QStyle,
    qtt_colon: bool,
    pending0: bool,
) -> Result<QResult, ()> {
    let n = arg.len();
    let (left_quote, right_quote) = if style == QStyle::Locale {
        locale_quotes()
    } else {
        (&b"'"[..], &b"'"[..])
    };
    // quote_string: c/shell styles use "'" (shell) or "\"" (c);
    // locale uses right_quote.
    let quote_string: &[u8] = match style {
        QStyle::CQuote => b"\"",
        QStyle::Locale => right_quote,
        _ => b"'",
    };
    // is_shell: C `quoting_style == shell_always_quoting_style` after
    // style resolution — true for both ShellAlways and CQuote? No:
    // CQuote is the literal c_quoting_style, not shell_always.
    let is_shell = style == QStyle::ShellAlways;

    let mut q = QState {
        out: Vec::new(),
        elide,
        style,
        escaping: false,
        pending_shell_escape_end: pending0,
        encountered_single_quote: false,
        all_compat: true,
        unibyte: unibyte_locale(),
        qtt_colon,
    };

    // ---- style-resolution switch ----
    match style {
        QStyle::CQuote => {
            if !elide {
                q.store(b'"');
            }
        }
        QStyle::Locale => {
            if !elide {
                for &b in left_quote {
                    q.store(b);
                }
            }
        }
        QStyle::ShellAlways => {
            if !elide {
                q.store(b'\'');
            }
        }
    }

    let mut i = 0usize;
    while i < n {
        q.escaping = false;
        let mut is_right_quote = false;
        // backslash_escapes && style != shell_always && quote_string_len
        // && memeq(arg+i, quote_string)
        if style != QStyle::ShellAlways
            && !quote_string.is_empty()
            && arg[i..].starts_with(quote_string)
        {
            if elide {
                return Err(());
            }
            is_right_quote = true;
        }

        let c = arg[i];
        let mut compat = false;
        let mut esc: Option<u8> = None;
        let mut mb: Option<(usize, bool)> = None;
        let mut pre: Option<&'static [u8]> = None;

        match c {
            0 => {
                q.start_esc()?;
                if style != QStyle::ShellAlways && i + 1 < n && arg[i + 1].is_ascii_digit() {
                    q.store(b'0');
                    q.store(b'0');
                }
                // c = '0' → store_c stores '0' after the escape prefix
                q.end_esc();
                q.store(b'0');
                if !compat {
                    q.all_compat = false;
                }
                i += 1;
                continue;
            }
            b'?' => {
                // trigraph split only for c_quoting_style with
                // QA_SPLIT_TRIGRAPHS — never set for our callers.
                if is_shell && elide {
                    return Err(());
                }
            }
            0x07 => esc = Some(b'a'),
            0x08 => esc = Some(b'b'),
            0x0c => esc = Some(b'f'),
            b'\n' => {
                if is_shell && elide {
                    return Err(());
                }
                esc = Some(b'n');
            }
            b'\r' => {
                if is_shell && elide {
                    return Err(());
                }
                esc = Some(b'r');
            }
            b'\t' => {
                if is_shell && elide {
                    return Err(());
                }
                esc = Some(b't');
            }
            0x0b => esc = Some(b'v'),
            b'\\' => {
                if is_shell {
                    if elide {
                        return Err(());
                    }
                    // goto store_c: raw backslash
                } else {
                    esc = Some(b'\\');
                }
            }
            b'{' | b'}' => {
                if n == 1 {
                    // isolated → falls into #/~ group → i==0 →
                    // space/special group
                    compat = true;
                    if is_shell && elide {
                        return Err(());
                    }
                }
            }
            b'#' | b'~' => {
                if i == 0 {
                    compat = true;
                    if is_shell && elide {
                        return Err(());
                    }
                }
            }
            b' ' => {
                compat = true;
                if is_shell && elide {
                    return Err(());
                }
            }
            b'!' | b'"' | b'$' | b'&' | b'(' | b')' | b'*' | b';' | b'<' | b'=' | b'>' | b'['
            | b'^' | b'`' | b'|' => {
                if is_shell && elide {
                    return Err(());
                }
            }
            b'\'' => {
                q.encountered_single_quote = true;
                compat = true;
                if is_shell {
                    if elide {
                        return Err(());
                    }
                    pre = Some(b"'\\'");
                    q.pending_shell_escape_end = false;
                }
            }
            b'%'
            | b'+'
            | b','
            | b'-'
            | b'.'
            | b'/'
            | b'0'..=b'9'
            | b'A'..=b'Z'
            | b']'
            | b'_'
            | b'a'..=b'z'
            | b':' => {
                compat = true;
            }
            _ => {
                mb = Some(scan_mb(arg, i, q.unibyte));
            }
        }

        if let Some((m, printable)) = mb {
            compat = printable;
            if 1 < m || (!printable) {
                // multibyte sequence or unprintable unibyte char
                let ilim = i + m;
                let mut j = i;
                let mut cc = arg[j];
                loop {
                    if !printable {
                        q.start_esc()?;
                        q.store(b'0' + (cc >> 6));
                        q.store(b'0' + ((cc >> 3) & 7));
                        cc = b'0' + (cc & 7);
                    } else if is_right_quote {
                        q.store(b'\\');
                        is_right_quote = false;
                    }
                    if ilim <= j + 1 {
                        break;
                    }
                    q.end_esc();
                    q.store(cc);
                    j += 1;
                    cc = arg[j];
                }
                q.end_esc();
                q.store(cc);
                if !compat {
                    q.all_compat = false;
                }
                i = j + 1;
                continue;
            }
        }

        // quote_these_too escape: consulted when
        // ((backslash_escapes && style != shell_always) || elide)
        // && quote_these_too && bit(c).  backslash_escapes and
        // quote_string_len are always true for our styles; only ':'
        // is ever flagged.
        if !is_right_quote && (!is_shell || elide) && q.qtt_colon && c == b':' {
            q.start_esc()?;
            q.end_esc();
            q.store(b':');
            if !compat {
                q.all_compat = false;
            }
            i += 1;
            continue;
        }

        if let Some(p) = pre {
            for &b in p {
                q.store(b);
            }
        }
        if esc.is_some() {
            q.start_esc()?;
        }
        q.end_esc();
        q.store(esc.unwrap_or(c));
        if !compat {
            q.all_compat = false;
        }
        i += 1;
    }

    if q.out.is_empty() && is_shell && elide {
        return Err(());
    }

    // closing quote_string
    if !elide {
        for &b in quote_string {
            q.store(b);
        }
    }
    Ok(QResult {
        out: q.out,
        pending_end: q.pending_shell_escape_end,
        all_compat: q.all_compat,
        encountered_sq: q.encountered_single_quote,
    })
}

/// Non-elide shell_always pass with the C-faithful single-quote
/// handling: a scan pass detects whether every character is compatible
/// with both C and shell quoting; if so the result is restyled to
/// c_quoting_style, otherwise the pass re-runs with
/// pending_shell_escape_end carried over from the scan.
fn quotearg_shell_full(arg: &[u8], qtt_colon: bool) -> Vec<u8> {
    let r = quotearg_pass(arg, false, QStyle::ShellAlways, qtt_colon, false).unwrap_or_default();
    if !r.encountered_sq {
        return r.out;
    }
    if r.all_compat {
        return quotearg_pass(arg, false, QStyle::CQuote, qtt_colon, false)
            .map(|x| x.out)
            .unwrap_or_default();
    }
    quotearg_pass(arg, false, QStyle::ShellAlways, qtt_colon, r.pending_end)
        .map(|x| x.out)
        .unwrap_or_default()
}

/// quotef(): shell-escape quoting with ':' in quote_these_too.
/// Used for file-name diagnostics (coreutils quotef).
pub fn quotef(name: &[u8]) -> Vec<u8> {
    match quotearg_pass(name, true, QStyle::ShellAlways, true, false) {
        Ok(v) => v.out,
        Err(()) => quotearg_shell_full(name, false),
    }
}

/// quoteaf(): shell_escape_always_quoting_style — always '…' quoted,
/// restyled to "…" when a single quote is the only problem.
pub fn quoteaf(name: &[u8]) -> Vec<u8> {
    quotearg_shell_full(name, false)
}

/// quote(): locale_quoting_style — always quoted, C-style escapes.
pub fn quote_locale(name: &[u8]) -> Vec<u8> {
    quotearg_pass(name, false, QStyle::Locale, false, false)
        .map(|x| x.out)
        .unwrap_or_default()
}
/// Mirrors gnulib `emit_ancillary_info`: returns true when the
/// effective LC_MESSAGES locale name starts with "en_" (English
/// locales suppress the --help translation-bugs line). Applies
/// `setlocale(LC_ALL, "")` first, like `initialize_main`.
pub fn lc_messages_is_en() -> bool {
    // SAFETY: setlocale with valid category and ""/NULL pointers is
    // always safe; the returned pointer is a static C string.
    unsafe {
        libc::setlocale(libc::LC_ALL, c"".as_ptr());
        let p = libc::setlocale(libc::LC_MESSAGES, std::ptr::null());
        if p.is_null() {
            return false;
        }
        std::ffi::CStr::from_ptr(p).to_bytes().starts_with(b"en_")
    }
}

use std::ffi::CStr;

#[allow(dead_code)]
fn errno() -> i32 {
    // SAFETY: __errno_location is always available on Linux/glibc.
    unsafe { *libc::__errno_location() }
}

/// strerror(3) text for `errno`, matching error(3) output.
pub fn errno_str(e: i32) -> Vec<u8> {
    // SAFETY: strerror returns a pointer to a static C string.
    unsafe {
        let p = libc::strerror(e);
        if p.is_null() {
            Vec::new()
        } else {
            CStr::from_ptr(p).to_bytes().to_vec()
        }
    }
}

#[allow(dead_code)]
fn c_str(bytes: &[u8]) -> std::ffi::CString {
    std::ffi::CString::new(bytes).expect("argv strings cannot contain NUL")
}

/// Copy a possibly-null C string into owned bytes.
#[allow(dead_code)]
unsafe fn cstr_bytes(p: *const libc::c_char) -> Option<Vec<u8>> {
    if p.is_null() {
        None
    } else {
        Some(CStr::from_ptr(p).to_bytes().to_vec())
    }
}

// ==================================================================
// modechange.c — symbolic/octal mode parser (shared with chmod)
// ==================================================================

pub const S_ISUID: u32 = 0o4000;
pub const S_ISGID: u32 = 0o2000;
pub const S_ISVTX: u32 = 0o1000;
pub const S_IRWXU: u32 = 0o700;
pub const S_IRWXG: u32 = 0o070;
pub const S_IRWXO: u32 = 0o007;
pub const S_IRWXUGO: u32 = 0o777;
pub const CHMOD_MODE_BITS: u32 = S_ISUID | S_ISGID | S_ISVTX | S_IRWXUGO;
const ALLM: u32 = 0o7777;

pub const MODE_ORDINARY_CHANGE: u8 = 0;
pub const MODE_X_IF_ANY_X: u8 = 1;
pub const MODE_COPY_EXISTING: u8 = 2;
pub const MODE_DONE: u8 = 3;

/// One mode-change directive (struct mode_change).
#[derive(Clone, Copy)]
pub struct ModeChange {
    pub op: u8,
    pub flag: u8,
    pub affected: u32,
    pub value: u32,
    pub mentioned: u32,
}

/// Parse a MODE string like mode_compile(3): octal absolute mode or
/// `[ugoa...][[+-=][rwxXstugo...]...][,...]`. Returns None on invalid.
pub fn mode_compile(mode_string: &[u8]) -> Option<Vec<ModeChange>> {
    if mode_string
        .first()
        .is_some_and(|c| (b'0'..b'8').contains(c))
    {
        let mut octal_mode: u32 = 0;
        let mut i = 0;
        loop {
            octal_mode = 8 * octal_mode + (mode_string[i] - b'0') as u32;
            i += 1;
            if octal_mode > ALLM {
                return None;
            }
            if i >= mode_string.len() || !(b'0'..b'8').contains(&mode_string[i]) {
                break;
            }
        }
        if i < mode_string.len() {
            return None;
        }
        // On Linux the S_* constants equal the traditional octal bits.
        let mode = octal_mode;
        let mentioned = if i < 5 {
            (mode & (S_ISUID | S_ISGID)) | S_ISVTX | S_IRWXUGO
        } else {
            CHMOD_MODE_BITS
        };
        return Some(vec![
            ModeChange {
                op: b'=',
                flag: MODE_ORDINARY_CHANGE,
                affected: CHMOD_MODE_BITS,
                value: mode,
                mentioned,
            },
            ModeChange {
                op: 0,
                flag: MODE_DONE,
                affected: 0,
                value: 0,
                mentioned: 0,
            },
        ]);
    }

    let mut mc: Vec<ModeChange> = Vec::new();
    let n = mode_string.len();
    let mut p = 0usize;
    loop {
        // Who bits.
        let mut affected: u32 = 0;
        loop {
            match mode_string.get(p).copied() {
                Some(b'u') => {
                    affected |= S_ISUID | S_IRWXU;
                    p += 1;
                }
                Some(b'g') => {
                    affected |= S_ISGID | S_IRWXG;
                    p += 1;
                }
                Some(b'o') => {
                    affected |= S_ISVTX | S_IRWXO;
                    p += 1;
                }
                Some(b'a') => {
                    affected |= CHMOD_MODE_BITS;
                    p += 1;
                }
                Some(b'=') | Some(b'+') | Some(b'-') => break,
                _ => return None,
            }
        }

        // One or more op clauses.
        loop {
            let op = mode_string[p];
            p += 1;
            let (value, mentioned, flag);
            match mode_string.get(p).copied() {
                Some(c) if (b'0'..b'8').contains(&c) => {
                    let mut octal_mode: u32 = 0;
                    while let Some(&d) = mode_string.get(p) {
                        if !(b'0'..b'8').contains(&d) {
                            break;
                        }
                        octal_mode = 8 * octal_mode + (d - b'0') as u32;
                        if octal_mode > ALLM {
                            return None;
                        }
                        p += 1;
                    }
                    if affected != 0 || (p < n && mode_string[p] != b',') {
                        return None;
                    }
                    affected = CHMOD_MODE_BITS;
                    mentioned = CHMOD_MODE_BITS;
                    value = octal_mode;
                    flag = MODE_ORDINARY_CHANGE;
                }
                Some(b'u') => {
                    value = S_IRWXU;
                    mentioned = 0;
                    flag = MODE_COPY_EXISTING;
                    p += 1;
                }
                Some(b'g') => {
                    value = S_IRWXG;
                    mentioned = 0;
                    flag = MODE_COPY_EXISTING;
                    p += 1;
                }
                Some(b'o') => {
                    value = S_IRWXO;
                    mentioned = 0;
                    flag = MODE_COPY_EXISTING;
                    p += 1;
                }
                _ => {
                    let mut v: u32 = 0;
                    let mut fl = MODE_ORDINARY_CHANGE;
                    loop {
                        match mode_string.get(p).copied() {
                            Some(b'r') => v |= 0o444,
                            Some(b'w') => v |= 0o222,
                            Some(b'x') => v |= 0o111,
                            Some(b'X') => fl = MODE_X_IF_ANY_X,
                            Some(b's') => v |= S_ISUID | S_ISGID,
                            Some(b't') => v |= S_ISVTX,
                            _ => break,
                        }
                        p += 1;
                    }
                    value = v;
                    mentioned = 0;
                    flag = fl;
                }
            }
            let mentioned_final = if mentioned != 0 {
                mentioned
            } else if affected != 0 {
                affected & value
            } else {
                value
            };
            mc.push(ModeChange {
                op,
                flag,
                affected,
                value,
                mentioned: mentioned_final,
            });
            match mode_string.get(p) {
                Some(b'=') | Some(b'+') | Some(b'-') => continue,
                _ => break,
            }
        }
        match mode_string.get(p) {
            None => {
                mc.push(ModeChange {
                    op: 0,
                    flag: MODE_DONE,
                    affected: 0,
                    value: 0,
                    mentioned: 0,
                });
                return Some(mc);
            }
            Some(b',') => p += 1,
            _ => return None,
        }
    }
}

/// mode_adjust(3): apply CHANGES to OLDMODE (a directory iff DIR) under
/// UMASK_VALUE. Returns (new_mode, mode_bits).
pub fn mode_adjust(
    oldmode: u32,
    dir: bool,
    umask_value: u32,
    changes: &[ModeChange],
) -> (u32, u32) {
    let mut newmode = oldmode & CHMOD_MODE_BITS;
    let mut mode_bits: u32 = 0;
    for change in changes {
        if change.flag == MODE_DONE {
            break;
        }
        let affected = change.affected;
        let omit_change = (if dir { S_ISUID | S_ISGID } else { 0 }) & !change.mentioned;
        let mut value = change.value;
        match change.flag {
            MODE_ORDINARY_CHANGE => {}
            MODE_COPY_EXISTING => {
                value &= newmode;
                value |= (if value & 0o444 != 0 { 0o444 } else { 0 })
                    | (if value & 0o222 != 0 { 0o222 } else { 0 })
                    | (if value & 0o111 != 0 { 0o111 } else { 0 });
            }
            MODE_X_IF_ANY_X if (newmode & 0o111) != 0 || dir => {
                value |= 0o111;
            }
            _ => {}
        }
        value &= (if affected != 0 {
            affected
        } else {
            !umask_value
        }) & !omit_change;
        match change.op {
            b'=' => {
                let preserved = (if affected != 0 { !affected } else { 0 }) | omit_change;
                mode_bits |= CHMOD_MODE_BITS & !preserved;
                newmode = (newmode & preserved) | value;
            }
            b'+' => {
                mode_bits |= value;
                newmode |= value;
            }
            b'-' => {
                mode_bits |= value;
                newmode &= !value;
            }
            _ => {}
        }
    }
    (newmode & CHMOD_MODE_BITS, mode_bits)
}

// ==================================================================
// chmod.c — permission-mode changes over an fts()-equivalent walk
// (FTS_COMFOLLOW | FTS_PHYSICAL | FTS_DEFER_STAT)
// ==================================================================

use rustix::fs::{chmodat, AtFlags, Mode, CWD};
use std::ffi::{CString, OsStr};
use std::io::{self, Write};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::MetadataExt;
use std::path::Path;

const S_ISUID_B: u32 = S_ISUID;
const S_ISGID_B: u32 = S_ISGID;
const S_ISVTX_B: u32 = S_ISVTX;

/// Verbosity levels (enum Verbosity).
pub const V_OFF: u8 = 0;
pub const V_CHANGES_ONLY: u8 = 1;
pub const V_HIGH: u8 = 2;

/// change_status ordering (enum in process_file).
const CH_NO_STAT: u8 = 0;
const CH_FAILED: u8 = 1;
const CH_NOT_APPLIED: u8 = 2;
const CH_NO_CHANGE_REQUESTED: u8 = 3;
const CH_SUCCEEDED: u8 = 4;

/// Effective options for the chmod run (globals in chmod.c).
pub struct ChmodOpts {
    pub recurse: bool,
    pub verbosity: u8,
    pub force_silent: bool,
    pub diagnose_surprises: bool,
    /// (st_dev, st_ino) of "/" when --preserve-root && -R, else None.
    pub root_dev_ino: Option<(u64, u64)>,
    pub umask_value: u32,
    pub changes: Vec<ModeChange>,
}

/// ls-style 9 permission chars for MODE (strmode()[1..10]).
fn perms9(mode: u32) -> [u8; 9] {
    let m = mode & CHMOD_MODE_BITS;
    let c = |on: u32, off: u8| if m & on != 0 { off } else { b'-' };
    [
        c(0o400, b'r'),
        c(0o200, b'w'),
        if m & S_ISUID_B != 0 {
            if m & 0o100 != 0 {
                b's'
            } else {
                b'S'
            }
        } else {
            c(0o100, b'x')
        },
        c(0o040, b'r'),
        c(0o020, b'w'),
        if m & S_ISGID_B != 0 {
            if m & 0o010 != 0 {
                b's'
            } else {
                b'S'
            }
        } else {
            c(0o010, b'x')
        },
        c(0o004, b'r'),
        c(0o002, b'w'),
        if m & S_ISVTX_B != 0 {
            if m & 0o001 != 0 {
                b't'
            } else {
                b'T'
            }
        } else {
            c(0o001, b'x')
        },
    ]
}

fn oct4(mode: u32) -> Vec<u8> {
    format!("{:04o}", mode & CHMOD_MODE_BITS).into_bytes()
}

fn err_with_errno(prog: &[u8], msg: &[u8], name_quoted: &[u8], err: i32) {
    let mut m = prog.to_vec();
    m.extend_from_slice(b": ");
    m.extend_from_slice(msg);
    m.push(b' ');
    m.extend_from_slice(name_quoted);
    m.extend_from_slice(b": ");
    m.extend_from_slice(&errno_str(err));
    m.push(b'\n');
    let _ = std::io::stderr().write_all(&m);
}

/// describe_change(): print the -v/-c diagnostic for one entry.
fn describe_change(path: &[u8], status: u8, old_mode: u32, new_mode: u32) {
    let quoted = quoteaf(path);
    let old_m = old_mode & CHMOD_MODE_BITS;
    let m = new_mode & CHMOD_MODE_BITS;
    let old_p = perms9(old_mode);
    let new_p = perms9(new_mode);
    let mut out = Vec::new();
    match status {
        CH_NOT_APPLIED => {
            out.extend_from_slice(b"neither symbolic link ");
            out.extend_from_slice(&quoted);
            out.extend_from_slice(b" nor referent has been changed\n");
            let _ = io::stdout().write_all(&out);
            return;
        }
        CH_NO_STAT => {
            out.extend_from_slice(&quoted);
            out.extend_from_slice(b" could not be accessed\n");
            let _ = io::stdout().write_all(&out);
            return;
        }
        _ => {}
    }
    let op = match status {
        CH_SUCCEEDED => "mode of ",
        CH_FAILED => "failed to change mode of ",
        _ => "mode of ",
    };
    out.extend_from_slice(op.as_bytes());
    out.extend_from_slice(&quoted);
    if status == CH_NO_CHANGE_REQUESTED {
        out.extend_from_slice(b" retained as ");
        out.extend_from_slice(&oct4(m));
        out.push(b' ');
        out.push(b'(');
        out.extend_from_slice(&new_p);
        out.extend_from_slice(b")\n");
        let _ = io::stdout().write_all(&out);
        return;
    }
    out.extend_from_slice(b" changed from ");
    out.extend_from_slice(&oct4(old_m));
    out.extend_from_slice(b" (");
    out.extend_from_slice(&old_p);
    out.extend_from_slice(b") to ");
    out.extend_from_slice(&oct4(m));
    out.extend_from_slice(b" (");
    out.extend_from_slice(&new_p);
    out.extend_from_slice(b")\n");
    let _ = io::stdout().write_all(&out);
}

/// emit_cycle_warning() text.
fn cycle_warning(path: &[u8]) {
    let mut m = b"WARNING: Circular directory structure.\n\
This almost certainly means that you have a corrupted file system.\n\
NOTIFY YOUR SYSTEM MANAGER.\n\
The following directory is part of the cycle:\n  "
        .to_vec();
    m.extend_from_slice(&quotef(path));
    m.push(b'\n');
    let _ = std::io::stderr().write_all(&m);
}

/// preserve-root warnings (ROOT_DEV_INO_WARN).
fn preserve_root_warn(path: &[u8]) {
    let mut m = Vec::new();
    if path == b"/" {
        m.extend_from_slice(b"it is dangerous to operate recursively on ");
        m.extend_from_slice(&quoteaf(path));
        m.push(b'\n');
    } else {
        m.extend_from_slice(b"it is dangerous to operate recursively on ");
        m.extend_from_slice(&quoteaf(path));
        m.extend_from_slice(b" (same as ");
        m.extend_from_slice(&quoteaf(b"/"));
        m.extend_from_slice(b")\n");
    }
    m.extend_from_slice(b"use --no-preserve-root to override this failsafe\n");
    let _ = std::io::stderr().write_all(&m);
}

struct Walker<'a> {
    o: &'a ChmodOpts,
    prog: &'a [u8],
    ok: bool,
}

impl<'a> Walker<'a> {
    /// lstat/chmod on a raw byte path.
    fn lstat_mode(path: &[u8]) -> Option<std::fs::Metadata> {
        let p = Path::new(OsStr::from_bytes(path));
        std::fs::symlink_metadata(p).ok()
    }

    fn stat_mode(path: &[u8]) -> Option<std::fs::Metadata> {
        let p = Path::new(OsStr::from_bytes(path));
        std::fs::metadata(p).ok()
    }

    fn chmod_path(path: &[u8], mode: u32) -> Result<(), i32> {
        let c = CString::new(path).map_err(|_| 22)?;
        chmodat(CWD, &c, Mode::from_raw_mode(mode), AtFlags::empty()).map_err(|e| e.raw_os_error())
    }

    /// process_file() for one visited entry. `st` is the stat info fts
    /// would have (stat for top-level, lstat for children).
    /// `is_dir_pre` indicates an FTS_D preorder directory visit that
    /// should be descended into afterwards.
    /// `level` is the fts level (0 = command-line operand).
    /// Returns (ok_contribution, descend).
    fn process(
        &mut self,
        path: &[u8],
        st: &std::fs::Metadata,
        level: usize,
        ancestors: &mut Vec<(u64, u64)>,
    ) -> (bool, bool) {
        let mut status = CH_NOT_APPLIED;
        let old_mode = st.mode();
        let is_dir = st.is_dir();

        // FTS_NS-equivalent entries are handled by callers; here st is valid.

        // ROOT_DEV_INO_CHECK: preserve-root failsafe.
        if let Some((rd, ri)) = self.o.root_dev_ino {
            if st.dev() == rd && st.ino() == ri {
                preserve_root_warn(path);
                return (false, false); // FTS_SKIP + consumed DP + return false
            }
        }

        // FTS_DC cycle check happens at descent time in the caller; here
        // a directory whose (dev,ino) is already an ancestor would have
        // been reported as FTS_DC — handled in descend().

        if !st.file_type().is_symlink() {
            let new_mode = mode_adjust(old_mode, is_dir, self.o.umask_value, &self.o.changes).0;
            match Self::chmod_path(path, new_mode) {
                Ok(()) => status = CH_SUCCEEDED,
                Err(e) => {
                    if !self.o.force_silent {
                        err_with_errno(self.prog, b"changing permissions of", &quoteaf(path), e);
                    }
                    status = CH_FAILED;
                }
            }
        }
        let new_mode = mode_adjust(old_mode, is_dir, self.o.umask_value, &self.o.changes).0;
        if self.o.verbosity != V_OFF && status == CH_SUCCEEDED {
            // mode_changed(): unusual bits may be silently cleared by
            // chmod(2), so re-stat in that case; otherwise compare the
            // requested new_mode against old_mode directly.
            let effective = if new_mode & (S_ISUID_B | S_ISGID_B | S_ISVTX_B) != 0 {
                match Self::stat_mode(path) {
                    Some(ns) => ns.mode(),
                    None => {
                        if !self.o.force_silent {
                            err_with_errno(
                                self.prog,
                                b"getting new attributes of",
                                &quoteaf(path),
                                std::io::Error::last_os_error().raw_os_error().unwrap_or(0),
                            );
                        }
                        // mode_changed() returns false → NO_CHANGE_REQUESTED.
                        status = CH_NO_CHANGE_REQUESTED;
                        new_mode
                    }
                }
            } else {
                new_mode
            };
            if status == CH_SUCCEEDED && ((old_mode ^ effective) & CHMOD_MODE_BITS) == 0 {
                status = CH_NO_CHANGE_REQUESTED;
            }
        }
        // Symlinks keep CH_NOT_APPLIED (no chmod attempted).

        if self.o.verbosity != V_OFF && (status == CH_SUCCEEDED || self.o.verbosity == V_HIGH) {
            // Recompute new_mode for the message (C keeps ch.new_mode).
            let new_mode = mode_adjust(old_mode, is_dir, self.o.umask_value, &self.o.changes).0;
            describe_change(path, status, old_mode, new_mode);
        }

        if status >= CH_NO_CHANGE_REQUESTED && self.o.diagnose_surprises {
            let new_mode = mode_adjust(old_mode, is_dir, self.o.umask_value, &self.o.changes).0;
            let naive = mode_adjust(old_mode, is_dir, 0, &self.o.changes).0;
            if new_mode & !naive != 0 {
                let np = perms9(new_mode);
                let xp = perms9(naive);
                let mut m = self.prog.to_vec();
                m.extend_from_slice(b": ");
                m.extend_from_slice(&quotef(path));
                m.extend_from_slice(b": new permissions are ");
                m.extend_from_slice(&np);
                m.extend_from_slice(b", not ");
                m.extend_from_slice(&xp);
                m.push(b'\n');
                let _ = std::io::stderr().write_all(&m);
                status = CH_FAILED;
            }
        }

        let ok = status >= CH_NOT_APPLIED;
        let _ = level;
        let _ = ancestors;
        (ok, is_dir && self.o.recurse)
    }

    /// Visit one operand or child. `follow` selects stat (top) vs
    /// lstat (children). Returns ok contribution.
    fn visit(
        &mut self,
        path: &[u8],
        follow: bool,
        level: usize,
        ancestors: &mut Vec<(u64, u64)>,
    ) -> bool {
        // stat with the FTS_NS retry semantics for top-level entries.
        let st = if follow {
            match Self::stat_mode(path) {
                Some(m) => Some(m),
                None => {
                    // FTS_AGAIN: fts retries the stat once.
                    Self::stat_mode(path)
                }
            }
        } else {
            Self::lstat_mode(path)
        };
        let st = match st {
            Some(m) => m,
            None => {
                // Determine FTS_NS vs FTS_SLNONE vs FTS_ERR.
                if follow {
                    if let Some(lm) = Self::lstat_mode(path) {
                        if lm.file_type().is_symlink() {
                            // FTS_SLNONE: dangling symlink operand.
                            if !self.o.force_silent {
                                let mut m = self.prog.to_vec();
                                m.extend_from_slice(b": cannot operate on dangling symlink ");
                                m.extend_from_slice(&quoteaf(path));
                                m.push(b'\n');
                                let _ = std::io::stderr().write_all(&m);
                            }
                            if self.o.verbosity == V_HIGH {
                                describe_change(path, CH_NO_STAT, 0, 0);
                            }
                            return false;
                        }
                    }
                    // FTS_NS after retry.
                    if !self.o.force_silent {
                        let e = std::io::Error::last_os_error().raw_os_error().unwrap_or(0);
                        err_with_errno(self.prog, b"cannot access", &quoteaf(path), e);
                    }
                    if self.o.verbosity == V_HIGH {
                        describe_change(path, CH_NO_STAT, 0, 0);
                    }
                    return false;
                }
                // Child stat failure → FTS_NS (no retry at level>0? fts
                // does retry FTS_AGAIN only at level 0).
                if !self.o.force_silent {
                    let e = std::io::Error::last_os_error().raw_os_error().unwrap_or(0);
                    err_with_errno(self.prog, b"cannot access", &quoteaf(path), e);
                }
                if self.o.verbosity == V_HIGH {
                    describe_change(path, CH_NO_STAT, 0, 0);
                }
                return false;
            }
        };

        // Directory cycle check (FTS_DC): only when descending.
        let is_dir = st.is_dir();
        if is_dir
            && self.o.recurse
            && ancestors
                .iter()
                .any(|&(d, i)| d == st.dev() && i == st.ino())
        {
            // cycle_warning_required: PHYSICAL+COMFOLLOW → level != 0.
            if level != 0 {
                cycle_warning(path);
                return false;
            }
            // Root-level: fall through to normal processing (chmodded,
            // but fts would still FTS_SKIP? — DC at root: warn skipped,
            // default case → chmod applied; descent still happens? For
            // chmod the operand can't be its own ancestor anyway.)
        }

        let (ok, descend) = self.process(path, &st, level, ancestors);
        if !ok {
            self.ok = false;
        }
        if descend {
            // Descend: push ancestor marker, enumerate children.
            let key = (st.dev(), st.ino());
            ancestors.push(key);
            match self.read_children(path) {
                Ok(children) => {
                    for child in children {
                        let cpath = join_path(path, &child);
                        if !self.visit(&cpath, false, level + 1, ancestors) {
                            self.ok = false;
                        }
                    }
                }
                Err(e) => {
                    // FTS_DNR (EACCES) or FTS_ERR.
                    if !self.o.force_silent {
                        if e == 13 {
                            err_with_errno(self.prog, b"cannot read directory", &quoteaf(path), e);
                        } else {
                            // FTS_ERR: quotef + bare errno text.
                            let mut m = self.prog.to_vec();
                            m.extend_from_slice(b": ");
                            m.extend_from_slice(&quotef(path));
                            m.extend_from_slice(b": ");
                            m.extend_from_slice(&errno_str(e));
                            m.push(b'\n');
                            let _ = std::io::stderr().write_all(&m);
                        }
                    }
                    self.ok = false;
                }
            }
            ancestors.pop();
        }
        ok
    }

    fn read_children(&self, path: &[u8]) -> Result<Vec<Vec<u8>>, i32> {
        let p = Path::new(OsStr::from_bytes(path));
        let rd = std::fs::read_dir(p).map_err(|e| e.raw_os_error().unwrap_or(0))?;
        let mut v = Vec::new();
        for e in rd {
            match e {
                Ok(e) => v.push(e.file_name().as_bytes().to_vec()),
                Err(e) => return Err(e.raw_os_error().unwrap_or(0)),
            }
        }
        Ok(v)
    }
}

/// fts child path: parent + '/' + name, but a trailing '/' on the
/// parent is not doubled (fts strips it for children? — verified
/// against GNU: children of "a/" appear as "a/b").
fn join_path(parent: &[u8], name: &[u8]) -> Vec<u8> {
    let mut v = parent.to_vec();
    if !v.ends_with(b"/") {
        v.push(b'/');
    }
    v.extend_from_slice(name);
    v
}

/// mode_create_from_ref(): '= mode' op copying RFILE's permission bits.
/// Err carries the errno of the failed stat (mode_create_from_ref sets
/// errno via stat(2)).
pub fn mode_create_from_ref(path: &[u8]) -> Result<Vec<ModeChange>, i32> {
    let st = std::fs::metadata(Path::new(OsStr::from_bytes(path)))
        .map_err(|e| e.raw_os_error().unwrap_or(0))?;
    Ok(vec![
        ModeChange {
            op: b'=',
            flag: MODE_ORDINARY_CHANGE,
            affected: CHMOD_MODE_BITS,
            value: st.mode(),
            mentioned: CHMOD_MODE_BITS,
        },
        ModeChange {
            op: 0,
            flag: MODE_DONE,
            affected: 0,
            value: 0,
            mentioned: 0,
        },
    ])
}

/// process_files(): walk FILES with the configured options.
/// Returns true on success (all entries CH_NOT_APPLIED or better).
pub fn process_files(files: &[Vec<u8>], o: &ChmodOpts, prog: &[u8]) -> bool {
    let mut w = Walker { o, prog, ok: true };
    let mut ancestors: Vec<(u64, u64)> = Vec::new();
    for f in files {
        if !w.visit(f, true, 0, &mut ancestors) {
            w.ok = false;
        }
    }
    w.ok
}

/// chmod.c reads `umask_value = umask(0)` (leaving umask 0; harmless
/// since chmod creates nothing). We read-and-restore for cleanliness —
/// observably identical.
pub fn read_umask() -> u32 {
    // SAFETY: umask is always safe to call.
    let old = unsafe { libc::umask(0) };
    unsafe { libc::umask(old) };
    old
}
