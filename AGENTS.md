# AGENTS.md

## Project Overview

kron is a modern cron replacement in Rust — CLI-first, single binary. It solves cron's observability black hole by capturing every run's output, exit code, and duration to a local SQLite database.

## Architecture

One crate (`kron`), one binary. See `CLAUDE.md` for the module map.

- `commands/` — thin CLI handlers; all user-visible output lives here.
- `config.rs` — job files (`<id>.toml` + `<id>.sh`), alert providers, retention, paths.
- `runner.rs` — `execute` (login shell, timeout kills the process group) and `run_and_record`, shared by `kron run` and the daemon.
- `scheduler.rs` — daemon loop: sleeps until the next due minute, fires on the first wake in each new minute, reloads/prunes/checks `on_silence` every 60s, handles SIGHUP/SIGTERM.
- `store.rs` — run history only; migrations tracked with `PRAGMA user_version` (never edit existing entries).

## Key Design Decisions

- **TOML is the single source of truth** for job definitions (`~/.config/kron/jobs/*.toml`). The `.sh` next to it is what runs and wins over the TOML `command`. SQLite stores only run history.
- **Own daemon** (not wrapping system crontab) — full control over scheduling, output capture, timeout, overlap prevention.
- **Daemon liveness = PID-file lock.** The daemon holds an exclusive `flock` on `daemon.pid`; callers probe the lock instead of trusting the PID (which may be stale).
- **Job lookup order:** exact id → exact name → unique id prefix.
- **Secrets on disk are owner-only** (0600 files, 0700 dirs): job TOML/scripts, alerts, database.
- **Unix only.** Signals, process groups and flock are used directly.
- **No unsafe code** — `unsafe_code = "forbid"`.

## Development Commands

```bash
cargo build
cargo test                  # unit tests + tests/cli.rs (~60s: one test waits for real cron minutes)
cargo test -- --skip daemon_runs   # fast loop (~2s)
cargo clippy --all-targets  # pedantic, zero warnings
cargo fmt --check
```

## Testing

- `tests/cli.rs` is the safety net: it drives the real binary with `$HOME` pointed at a temp dir, covering every command, alerts (local webhook sink), crontab import (fake `crontab` on `PATH`) and the daemon end to end. Prefer adding behaviour tests there.
- Unit tests cover pure logic only: parsers, schedule resolution, quoting, store queries, sleep computation.
- Tests must never touch the real `~/.config` or `~/.local/share`.

## Error Handling

- `anyhow` throughout, with `.context()` for user-facing messages.
- No `.unwrap()` / `.expect()` in production code (clippy enforced).
