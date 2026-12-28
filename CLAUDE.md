# CLAUDE.md — kron

## What is kron?

A modern cron replacement written in [Blood](https://github.com/anomalyco/blood). CLI-first, single binary. Cron but it actually tells you what happened.

**Core thesis:** Cron's problem isn't syntax — it's the observability black hole. kron captures everything, alerts on anything unexpected, zero config to get started.

## Tech Stack

- **Language:** Blood 0.0.25
- **CLI:** `std.cli` (`@derive(cli.Command)`)
- **Storage:** SQLite (embedded, `pkg/bsqlite`) for run history
- **Config:** TOML job definitions (`pkg/toml`)
- **Scheduling:** `pkg/schedule`
- **HTTP:** the `curl` program, used only for Telegram / Slack / webhook alerts

## Architecture Principles

1. Single binary — install the release binary or build with `blood build --release`
2. Zero-config observability — every run logged automatically
3. Cron-compatible — import from crontab
4. Single file per job (TOML)
5. CLI-first, optional web dashboard

## Key Commands

```
kron add "0 2 * * *" ./backup.sh
kron list
kron status
kron history <job>
kron logs <job>
kron run <job>           # force run
kron remove <job>
kron import              # from system crontab (interactive selection)
kron import --all        # import all crontab entries
kron export              # to crontab format (planned)
kron alert add-telegram  # configure alerts
kron daemon start        # run scheduler
kron daemon install      # install as system service
```

## Project Structure

```
main.blood               # CLI entry point and dispatch
cli.blood                # Commands and flags
commands/                # Command handlers: jobs, view, import, alert, daemon
config.blood             # TOML job files, alert providers, settings, paths
scheduler.blood          # Daemon loop
runner.blood             # Job execution + run recording
store.blood              # SQLite run history
notify.blood             # Telegram / Slack / webhook alerts (via curl)
cron.blood, crontab.blood
*_tests.blood            # Unit tests
skills/kron/SKILL.md     # Agent skill: commands, output formats, workflows
```

## Development

```bash
blood check
blood lint
blood test
BLOOD_CPU=generic blood build --release   # writes ./kron
./kron --version                          # kron 1.0.0
```

The version lives in `package.blood` and in the `cli.run_as` version string in `main.blood`; bump both together.

## Research

See `docs/research/` for competitive landscape, pain points analysis, and product spec.
