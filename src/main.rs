// SPDX-License-Identifier: GPL-3.0-or-later
//! CLI for the SigmaOS `chmod` port — faithful to GNU coreutils
//! chmod: getopt_long with mode-character short options (r,w,x,X,s,t,
//! u,g,o,a,comma,+,=,0-7 — each consumes the rest of its argv element
//! as an optional arg and appends the whole element to the mode
//! string), --reference, -R/-c/-f/-v, --preserve-root, permuting
//! operand scan, verbatim argv[0] diagnostics, GNU-exact help/version.
#![forbid(unsafe_code)]

use sigmaos_chmod::{
    lc_messages_is_en, mode_compile, mode_create_from_ref, process_files, read_umask, ChmodOpts,
    V_CHANGES_ONLY, V_HIGH, V_OFF,
};
use std::env;
use std::io::{self, Write};
use std::os::unix::ffi::OsStrExt;
use std::process::ExitCode;

fn prog() -> Vec<u8> {
    env::args_os()
        .next()
        .map(|s| s.as_bytes().to_vec())
        .unwrap_or_else(|| b"chmod".to_vec())
}

fn stderr_write(b: &[u8]) {
    let _ = std::io::stderr().write_all(b);
}

const HELP: &str = r#"Usage: %s [OPTION]... MODE[,MODE]... FILE...
  or:  %s [OPTION]... OCTAL-MODE FILE...
  or:  %s [OPTION]... --reference=RFILE FILE...
Change the mode of each FILE to MODE.
With --reference, change the mode of each FILE to that of RFILE.

  -c, --changes          like verbose but report only when a change is made
  -f, --silent, --quiet  suppress most error messages
  -v, --verbose          output a diagnostic for every file processed
      --no-preserve-root  do not treat '/' specially (the default)
      --preserve-root    fail to operate recursively on '/'
      --reference=RFILE  use RFILE's mode instead of specifying MODE values.
                         RFILE is always dereferenced if a symbolic link.
  -R, --recursive        change files and directories recursively
      --help        display this help and exit
      --version     output version information and exit

Each MODE is of the form '[ugoa]*([-+=]([rwxXst]*|[ugo]))+|[-+=][0-7]+'.

GNU coreutils online help: <https://www.gnu.org/software/coreutils/>
Full documentation <https://www.gnu.org/software/coreutils/chmod>
or available locally via: info '(coreutils) chmod invocation'
"#;

const TRANSLATION_BUGS: &str =
    "Report any translation bugs to <https://translationproject.org/team/>\n";

const VERSION: &str = "chmod (GNU coreutils) 9.4\n\
Copyright (C) 2023 Free Software Foundation, Inc.\n\
License GPLv3+: GNU GPL version 3 or later <https://gnu.org/licenses/gpl.html>.\n\
This is free software: you are free to change and redistribute it.\n\
There is NO WARRANTY, to the extent permitted by law.\n\
\n\
Written by David MacKenzie and Jim Meyering.\n";

fn usage_success() -> ! {
    let p = prog();
    let mut out = Vec::new();
    let mut rest = HELP.as_bytes();
    for _ in 0..3 {
        if let Some(i) = rest.windows(2).position(|w| w == b"%s") {
            out.extend_from_slice(&rest[..i]);
            out.extend_from_slice(&p);
            rest = &rest[i + 2..];
        }
    }
    out.extend_from_slice(rest);
    if !lc_messages_is_en() {
        let marker = b"\nFull documentation";
        if let Some(i) = out.windows(marker.len()).position(|w| w == marker) {
            let tail: Vec<u8> = out.split_off(i + 1);
            out.extend_from_slice(TRANSLATION_BUGS.as_bytes());
            out.extend_from_slice(&tail);
        } else {
            out.extend_from_slice(TRANSLATION_BUGS.as_bytes());
        }
    }
    let _ = std::io::stdout().write_all(&out);
    std::process::exit(0);
}

fn try_help() -> ! {
    let mut m = b"Try '".to_vec();
    m.extend_from_slice(&prog());
    m.extend_from_slice(b" --help' for more information.\n");
    stderr_write(&m);
    std::process::exit(1);
}

fn usage_error(msg: &[u8]) -> ! {
    let mut m = prog();
    m.extend_from_slice(b": ");
    m.extend_from_slice(msg);
    m.push(b'\n');
    stderr_write(&m);
    try_help();
}

#[derive(Clone, Copy, PartialEq)]
enum HasArg {
    None,
    Required,
}

struct LongOpt {
    name: &'static [u8],
    code: i32,
    has_arg: HasArg,
}

// Order matches chmod.c long_options[].
const LONGOPTS: &[LongOpt] = &[
    LongOpt {
        name: b"changes",
        code: b'c' as i32,
        has_arg: HasArg::None,
    },
    LongOpt {
        name: b"recursive",
        code: b'R' as i32,
        has_arg: HasArg::None,
    },
    LongOpt {
        name: b"no-preserve-root",
        code: 1000,
        has_arg: HasArg::None,
    },
    LongOpt {
        name: b"preserve-root",
        code: 1001,
        has_arg: HasArg::None,
    },
    LongOpt {
        name: b"quiet",
        code: b'f' as i32,
        has_arg: HasArg::None,
    },
    LongOpt {
        name: b"reference",
        code: 1002,
        has_arg: HasArg::Required,
    },
    LongOpt {
        name: b"silent",
        code: b'f' as i32,
        has_arg: HasArg::None,
    },
    LongOpt {
        name: b"verbose",
        code: b'v' as i32,
        has_arg: HasArg::None,
    },
    LongOpt {
        name: b"help",
        code: -2,
        has_arg: HasArg::None,
    },
    LongOpt {
        name: b"version",
        code: -3,
        has_arg: HasArg::None,
    },
];

/// Mode-character short options: each consumes the rest of its argv
/// element as an (ignored) optional argument; the whole element is then
/// appended to the mode string (chmod.c case 'r'..'7').
fn is_mode_char(c: u8) -> bool {
    matches!(
        c,
        b'r' | b'w'
            | b'x'
            | b'X'
            | b's'
            | b't'
            | b'u'
            | b'g'
            | b'o'
            | b'a'
            | b','
            | b'+'
            | b'='
            | b'0'..=b'7'
    )
}

#[derive(Default)]
struct Parsed {
    recurse: bool,
    verbosity: u8,
    force_silent: bool,
    preserve_root: bool,
    reference_file: Option<Vec<u8>>,
    mode_opts: Option<Vec<u8>>,
    diagnose_surprises: bool,
    operands: Vec<Vec<u8>>,
}

fn append_mode_elem(p: &mut Parsed, elem: &[u8]) {
    let mut mode = p.mode_opts.take().unwrap_or_default();
    if !mode.is_empty() {
        mode.push(b',');
    }
    mode.extend_from_slice(elem);
    p.mode_opts = Some(mode);
    p.diagnose_surprises = true;
}

/// Handle one long-option element "--name[=arg]" at args[i]; may
/// consume args[i+1] for required args. Returns new index.
fn long_opt(args: &[Vec<u8>], i: usize, p: &mut Parsed) -> usize {
    let a = &args[i];
    let body = &a[2..];
    let eq = body.iter().position(|&b| b == b'=');
    let (name, inline_arg) = match eq {
        Some(p) => (&body[..p], Some(&body[p + 1..])),
        None => (body, None),
    };
    if name.is_empty() {
        usage_error(b"unrecognized option '--'");
    }
    let mut found: Option<&LongOpt> = LONGOPTS.iter().find(|o| o.name == name);
    if found.is_none() {
        let matches: Vec<&LongOpt> = LONGOPTS
            .iter()
            .filter(|o| o.name.len() > name.len() && o.name.starts_with(name))
            .collect();
        if !matches.is_empty()
            && matches
                .iter()
                .all(|m| m.has_arg == matches[0].has_arg && m.code == matches[0].code)
        {
            found = Some(matches[0]);
        } else if matches.len() > 1 {
            let mut msg = b"option '--".to_vec();
            msg.extend_from_slice(name);
            msg.extend_from_slice(b"' is ambiguous; possibilities:");
            for m in &matches {
                msg.extend_from_slice(b" '--");
                msg.extend_from_slice(m.name);
                msg.push(b'\'');
            }
            usage_error(&msg);
        }
    }
    let lo = match found {
        Some(lo) => lo,
        None => {
            let mut msg = b"unrecognized option '--".to_vec();
            msg.extend_from_slice(name);
            msg.push(b'\'');
            usage_error(&msg);
        }
    };
    match lo.has_arg {
        HasArg::None => {
            if inline_arg.is_some() {
                let mut msg = b"option '--".to_vec();
                msg.extend_from_slice(lo.name);
                msg.extend_from_slice(b"' doesn't allow an argument");
                usage_error(&msg);
            }
            apply_long(p, lo.code, None);
            i
        }
        HasArg::Required => {
            let arg: Vec<u8> = match inline_arg {
                Some(v) => v.to_vec(),
                None => {
                    if i + 1 >= args.len() {
                        let mut msg = b"option '--".to_vec();
                        msg.extend_from_slice(lo.name);
                        msg.extend_from_slice(b"' requires an argument");
                        usage_error(&msg);
                    }
                    args[i + 1].clone()
                }
            };
            apply_long(p, lo.code, Some(&arg));
            if inline_arg.is_some() {
                i
            } else {
                i + 1
            }
        }
    }
}

/// Handle one short-option element "-xyz" at args[i].
fn short_opt(a: &[u8], p: &mut Parsed) {
    let mut j = 1;
    while j < a.len() {
        let c = a[j];
        if is_mode_char(c) {
            // optarg = rest of element (ignored); append whole element.
            append_mode_elem(p, a);
            return;
        }
        match c {
            b'R' => p.recurse = true,
            b'c' => p.verbosity = V_CHANGES_ONLY,
            b'f' => p.force_silent = true,
            b'v' => p.verbosity = V_HIGH,
            _ => {
                let mut msg = b"invalid option -- '".to_vec();
                msg.push(c);
                msg.push(b'\'');
                usage_error(&msg);
            }
        }
        j += 1;
    }
}

fn apply_long(p: &mut Parsed, code: i32, arg: Option<&[u8]>) {
    match code {
        c if c == b'R' as i32 => p.recurse = true,
        c if c == b'c' as i32 => p.verbosity = V_CHANGES_ONLY,
        c if c == b'f' as i32 => p.force_silent = true,
        c if c == b'v' as i32 => p.verbosity = V_HIGH,
        1000 => p.preserve_root = false,
        1001 => p.preserve_root = true,
        1002 => p.reference_file = arg.map(|a| a.to_vec()),
        -2 => usage_success(),
        -3 => {
            let _ = io::stdout().write_all(VERSION.as_bytes());
            std::process::exit(0);
        }
        _ => unreachable!(),
    }
}

/// Permuting getopt scan: options anywhere until `--` or (POSIX) the
/// first operand; operands collected in order.
fn parse_args(args: &[Vec<u8>]) -> Parsed {
    let mut p = Parsed {
        verbosity: V_OFF,
        ..Default::default()
    };
    let posix = env::var_os("POSIXLY_CORRECT").is_some();
    let mut options = true;
    let mut i = 0;
    while i < args.len() {
        let a = &args[i];
        if options && a.as_slice() == b"--" {
            options = false;
            i += 1;
            continue;
        }
        if options && a.len() > 2 && a[0] == b'-' && a[1] == b'-' {
            i = long_opt(args, i, &mut p) + 1;
            continue;
        }
        if options && a.len() > 1 && a[0] == b'-' {
            short_opt(a, &mut p);
            i += 1;
            continue;
        }
        p.operands.push(a.clone());
        if posix {
            options = false;
        }
        i += 1;
    }
    p
}

fn main() -> ExitCode {
    let args: Vec<Vec<u8>> = env::args_os()
        .skip(1)
        .map(|s| s.as_bytes().to_vec())
        .collect();
    let pr = prog();
    let mut p = parse_args(&args);

    // reference_file / mode resolution (chmod.c order).
    let mut mode_from_operand = false;
    let mode_spec: Option<Vec<u8>>;
    if p.reference_file.is_some() {
        if p.mode_opts.is_some() {
            usage_error(b"cannot combine mode and --reference options");
        }
        mode_spec = None;
    } else if p.mode_opts.is_some() {
        mode_spec = p.mode_opts.take();
    } else {
        if p.operands.is_empty() {
            mode_spec = None;
        } else {
            mode_spec = Some(p.operands.remove(0));
            mode_from_operand = true;
        }
    }

    if p.operands.is_empty() {
        if mode_spec.is_none() || !mode_from_operand {
            usage_error(b"missing operand");
        } else {
            // "missing operand after %s" — quote() locale style; the
            // quoted string is the last (permuted) argv element, which
            // is the mode operand itself here.
            let mut m = pr.clone();
            m.extend_from_slice(b": missing operand after ");
            m.extend_from_slice(&sigmaos_chmod::quote_locale(&mode_spec.clone().unwrap()));
            m.push(b'\n');
            stderr_write(&m);
            try_help();
        }
    }

    // Compile the mode change (or build it from --reference).
    let changes = if let Some(rf) = &p.reference_file {
        match mode_create_from_ref(rf) {
            Ok(c) => c,
            Err(e) => {
                // error(EXIT_FAILURE, errno, "failed to get attributes of %s")
                let mut m = pr.clone();
                m.extend_from_slice(b": failed to get attributes of ");
                m.extend_from_slice(&sigmaos_chmod::quoteaf(rf));
                m.extend_from_slice(b": ");
                m.extend_from_slice(&sigmaos_chmod::errno_str(e));
                m.push(b'\n');
                stderr_write(&m);
                return ExitCode::from(1);
            }
        }
    } else {
        let ms = mode_spec.unwrap();
        match mode_compile(&ms) {
            Some(c) => c,
            None => {
                let mut m = pr.clone();
                m.extend_from_slice(b": invalid mode: ");
                m.extend_from_slice(&sigmaos_chmod::quote_locale(&ms));
                m.push(b'\n');
                stderr_write(&m);
                try_help();
            }
        }
    };

    // --preserve-root: stat "/" for the dev+ino failsafe.
    let root_dev_ino = if p.recurse && p.preserve_root {
        match std::fs::metadata("/") {
            Ok(m) => {
                use std::os::unix::fs::MetadataExt;
                Some((m.dev(), m.ino()))
            }
            Err(e) => {
                let mut m = pr.clone();
                m.extend_from_slice(b": failed to get attributes of ");
                m.extend_from_slice(&sigmaos_chmod::quoteaf(b"/"));
                m.extend_from_slice(b": ");
                m.extend_from_slice(&sigmaos_chmod::errno_str(e.raw_os_error().unwrap_or(0)));
                m.push(b'\n');
                stderr_write(&m);
                return ExitCode::from(1);
            }
        }
    } else {
        None
    };

    let o = ChmodOpts {
        recurse: p.recurse,
        verbosity: p.verbosity,
        force_silent: p.force_silent,
        diagnose_surprises: p.diagnose_surprises,
        root_dev_ino,
        umask_value: read_umask(),
        changes,
    };

    let ok = process_files(&p.operands, &o, &pr);
    let _ = io::stdout().flush();
    ExitCode::from(if ok { 0 } else { 1 })
}
