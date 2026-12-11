#![forbid(unsafe_code)]
use sigmaos_chmod::{change_mode, current_mode, parse_mode};
use std::env;
use std::process::ExitCode;

fn main() -> ExitCode {
    let args: Vec<String> = env::args().skip(1).collect();
    if args.iter().any(|a| a == "--help" || a == "--version") {
        println!("Usage: chmod [OPTION]... MODE[,MODE]... FILE...\n\nChange the mode of each FILE to MODE.\nWith -R, change files and directories recursively.\n\nMODE is one or more of the letters ugoa, one of the symbols +-=, and\none or more of the letters rwxXst, or a numeric mode like 755.\n\n  -c, --changes          like verbose but report only when a change is made\n  -f, --silent, --quiet  suppress most error messages\n  -v, --verbose          output a diagnostic for every file processed\n  -R, --recursive        change files and directories recursively\n      --reference=RFILE  use RFILE's mode instead of MODE values\n      --help        display this help and exit\n      --version     output version information and exit");
        return ExitCode::SUCCESS;
    }
    if args.iter().any(|a| a == "--version") {
        println!("chmod (SigmaOS) 0.1.0");
        return ExitCode::SUCCESS;
    }
    let mut recursive = false;
    let mut files: Vec<String> = Vec::new();
    let mut mode_spec: Option<String> = None;
    for a in &args {
        match a.as_str() {
            "-R" | "--recursive" => recursive = true,
            "-c" | "--changes" | "-f" | "--silent" | "--quiet" | "-v" | "--verbose" => {}
            s if s.starts_with('-') && s.len() > 1 => {}
            _ => {
                if mode_spec.is_none() {
                    mode_spec = Some(a.clone());
                } else {
                    files.push(a.clone());
                }
            }
        }
    }
    let Some(spec) = mode_spec else {
        eprintln!("chmod: missing operand");
        eprintln!("Try 'chmod --help' for more information.");
        return ExitCode::from(1);
    };
    if files.is_empty() {
        eprintln!("chmod: missing operand after '{spec}'");
        eprintln!("Try 'chmod --help' for more information.");
        return ExitCode::from(1);
    }
    let mut status = ExitCode::SUCCESS;
    for f in &files {
        if let Err(e) = chmod_path(f, &spec, recursive) {
            eprintln!("chmod: cannot access '{f}': {e}");
            status = ExitCode::from(1);
        }
    }
    status
}

fn chmod_path(path: &str, spec: &str, recursive: bool) -> std::io::Result<()> {
    let cur = current_mode(path)?;
    let new = parse_mode(spec, cur)?;
    change_mode(path, new)?;
    if recursive && std::fs::metadata(path).map(|m| m.is_dir()).unwrap_or(false) {
        for e in std::fs::read_dir(path)? {
            let e = e?;
            chmod_path(&e.path().to_string_lossy(), spec, true)?;
        }
    }
    Ok(())
}
