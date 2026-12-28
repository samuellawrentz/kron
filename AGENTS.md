# AGENTS.md

## Project Overview

kron is a modern cron replacement written in Blood 0.0.25 — CLI-first, single binary. It solves cron's observability black hole by capturing every run's output, exit code, and duration to a local SQLite database.

## Architecture

One Blood package (`package.blood`), one binary. See `CLAUDE.md` for the module map.

- `commands/` — thin CLI handlers; all user-visible output lives here.
- `config.blood` — job files (`<id>.toml` + `<id>.sh`), alert providers, retention, paths.
- `runner.blood` — job execution (login shell, timeout kills the process group) and run recording, shared by `kron run` and the daemon.
- `scheduler.blood` — daemon loop: sleeps until the next due minute, fires on the first wake in each new minute, reloads/prunes/checks `on_silence` every 60s, handles SIGHUP/SIGTERM.
- `store.blood` — run history only; migrations tracked with `PRAGMA user_version` (never edit existing entries).
- `notify.blood` — alerts sent through the `curl` program (system TLS). `curl` must be on `PATH` for alerts.

## Key Design Decisions

- **TOML is the single source of truth** for job definitions (`~/.config/kron/jobs/*.toml`). The `.sh` next to it is what runs and wins over the TOML `command`. SQLite stores only run history.
- **Own daemon** (not wrapping system crontab) — full control over scheduling, output capture, timeout, overlap prevention.
- **Daemon liveness = PID-file lock.** The daemon holds an exclusive `flock` on `daemon.pid`; callers probe the lock instead of trusting the PID (which may be stale).
- **Job lookup order:** exact id → exact name → unique id prefix.
- **Secrets on disk are owner-only** (0600 files, 0700 dirs): job TOML/scripts, alerts, database.
- **Unix only.** Signals, process groups and flock are used directly.

## Development Commands

```bash
blood check
blood lint
blood test                                # unit tests
BLOOD_CPU=generic blood build --release   # writes ./kron
```

## Testing

- Unit tests live next to the code in `*_tests.blood` and `commands/*_tests.blood`.
- The black-box CLI suite (`tests/cli.rs`) from the Rust era was removed with the Rust sources in v1.0.0; it last passed 28/28 against the Blood release binary.
- Tests must never touch the real `~/.config` or `~/.local/share`.
