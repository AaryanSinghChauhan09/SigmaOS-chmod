# AGENTS.md — SigmaOS-chmod

## Build & Test

```sh
cargo build
cargo test
cargo clippy -- -D warnings
cargo fmt --check
```

## Rules

- No unsafe code (`#![forbid(unsafe_code)]`).
- No hardcoded secrets — env vars or secret manager only.
- GPL-3.0-or-later. SigmaOS identity only; no upstream project references.
- Single `main` branch; feature branches only for work needing tests.
- Tests follow AAA pattern.
- Component manifest: `COMPONENT.toml`. Interconnect: `tools-sigmaos.sh`.
- NO DEMO & NO STUB — real working code only.
- Fidelity target: byte-identical observable behaviour vs the reference
  tool where applicable.

## Component notes

- chmod(1)-compatible permission-mode changer
- Faithful port of GNU coreutils chmod.c + lib/modechange.c +
  lib/filemode.c strmode semantics: getopt_long with mode-character
  short options (each consumes rest-of-element, appends whole argv
  element to mode string), --reference, -R/-c/-f/-v,
  --preserve-root dev+ino failsafe, fts-equivalent traversal
  (stat operands/lstat children, FTS_NS/SLNONE/DNR/DC handling,
  ancestor-cycle warnings), verbose "mode of ... changed/retained"
  diagnostics, diagnose_surprises for -w-style modes.
- Differential contract: stdout/stderr/exit + resulting tree modes
  byte-identical to GNU chmod 9.4.

## Repository Skill

- Read `.agents/skills/sigmaos-chmod-maintenance/SKILL.md` before changing code, tests, manifests, or documentation.
- Also load `~/.agents/skills/sigmaos-universal-component-maintenance/SKILL.md` (universal rules for all SigmaOS repos).
- Also load `~/.agents/skills/sigmaos-engineering-principles-extended/SKILL.md` (domain-specific rules).
- Also load `.agents/skills/sigmaos-debian-mint-parity/SKILL.md`, `.agents/skills/sigmaos-testing-and-verification/SKILL.md`, and `.agents/skills/sigmaos-docs-wiki-and-security/SKILL.md`.
