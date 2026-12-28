<p align="center">
  <img src="assets/kron-mascot.png" width="320" alt="kron mascot — the Clockwork Owl" />
</p>

<h1 align="center">kron</h1>

<p align="center"><strong>Cron, but it tells you what happened.</strong></p>

<p align="center">Written in <a href="https://github.com/anomalyco/blood">Blood</a> · v1.0.0</p>

---

## ⚡ TL;DR

- **Cron runs your job. Then cron forgets.** You do not know if the job worked.
- **kron records every run.** It keeps the output, the exit code and the duration.
- **kron tells you about failures.** It sends alerts to Telegram, Slack or a webhook.
- **kron is one binary.** Scheduling, history and logs need nothing else. Alerts need `curl`.

---

## 🧭 Walkthrough (5 minutes)

### Step 1 — Install kron

```bash
curl -sSf https://raw.githubusercontent.com/samuellawrentz/kron/main/install.sh | sh
```

- The script puts kron in `~/.local/bin` and checks the download's SHA-256.
- Make sure that `~/.local/bin` is in your `PATH`.
- Prebuilt binaries: Linux x86_64, Linux arm64, macOS Apple Silicon.

> **Other option:** Build from source. You must have [Blood](https://github.com/anomalyco/blood) 0.0.25.
>
> ```bash
> git clone https://github.com/samuellawrentz/kron.git && cd kron
> BLOOD_CPU=generic blood build --release
> install -m 755 kron ~/.local/bin/kron
> ```

### Step 2 — Add a job

```bash
kron add --name backup "0 2 * * *" ./backup.sh
kron add --name cleanup @daily ./cleanup.sh
```

- Write the schedule in cron syntax, or use `@hourly`, `@daily`, `@weekly`, `@monthly` or `@yearly`.
- kron gives each job an 8-character ID. You can use the ID or the name.
- kron rejects a cron expression that is not correct. Example: `60 2 * * *`.

### Step 3 — Run the job now

Do not wait until 2 AM. Run the job now:

```bash
kron run backup
```

kron runs the job and records the result.

### Step 4 — Start the scheduler

```bash
kron daemon start
```

- The scheduler runs in the background.
- It runs each job at the scheduled time.
- To start it at login, use `kron daemon install`.

### Step 5 — See what happened

```bash
kron status
```

```
ID         NAME                 STATUS     EXIT CODE    LAST RUN
---------------------------------------------------------------------------
d5599aa2   backup               success    0            2026-12-05 16:47:55 (1s)
d17c52a8   flaky                failed     1            2026-12-05 16:47:56 (<1s)
```

A job failed. Read its output:

```bash
kron logs flaky
```

```
=== Job: flaky | Run #1 | 2026-12-05 16:47:56 ===
Status: failed | Exit code: 1
Duration: 0s

--- stderr ---
connection refused
```

### Step 6 — Get alerts

> Alerts are sent with `curl`. Make sure `curl` is installed (`curl --version`).

1. Add a provider:
   ```bash
   kron alert add-telegram --token "<BOT_TOKEN>" --chat-id "<CHAT_ID>"
   # or: kron alert add-slack --webhook-url "<SLACK_WEBHOOK_URL>"
   # or: kron alert add-webhook --url "<URL>"
   ```
2. Send a test message:
   ```bash
   kron alert test
   ```
3. Turn on alerts for the job. Add this to the job file (see [Job files](#-job-files)):
   ```toml
   [job.alert]
   on_failure = true
   ```

✅ **Done.** kron now records every run and tells you when a job fails.

---

## 📋 Commands

| Task | Command |
|---|---|
| Add a job | `kron add <schedule> <command>` |
| Change a job | `kron edit <job> --schedule … --command … --disable …` |
| Remove a job | `kron remove <job>` |
| Show all jobs | `kron list` |
| Show the last result of each job | `kron status` |
| Show past runs | `kron history [<job>]` |
| Show the output of a run | `kron logs [<job>] [--run N]` |
| Run a job now | `kron run <job>` |
| Import jobs from crontab | `kron import` (or `--all`) |
| Start / stop the scheduler | `kron daemon start` / `kron daemon stop` |
| Start the scheduler at login | `kron daemon install` |
| Check the scheduler | `kron daemon status` |
| Manage alerts | `kron alert add-telegram` / `add-slack` / `add-webhook` / `list` / `test` / `remove` |

> **Tip:** Run `kron <command> --help` to see all the options.

---

## 🆚 Why not cron?

| | cron | kron |
|---|---|---|
| Output | Lost, unless you redirect it | Recorded for each run |
| History | None | Exit code and duration for each run |
| Failures | You must configure email | Telegram, Slack or webhook |
| Schedule | `0 2 * * *` | The same, checked when you add the job |
| Overlap | Jobs can pile up | kron skips a run if the last run continues |
| Timeout | None | One timeout for each job |
| Environment | Almost empty | Your `PATH` and login shell |
| Missing job | No signal | Alert if a job does not run (`on_silence`) |

---

## 📄 Job files

kron keeps each job in `~/.config/kron/jobs/`:

- `<id>.toml` — the job settings.
- `<id>.sh` — the script that kron runs.

```toml
[job]
id = "7a3f2bc1"
name = "backup"
command = "pg_dump mydb > /backups/mydb.sql"
schedule = "0 2 * * *"
working_dir = "/app"
timeout = "30m"          # 30, 30s, 5m or 1h

[job.env]
DATABASE_URL = "postgres://localhost/mydb"

[job.alert]
on_failure = true        # default: true
on_success = false       # default: false
on_silence = "25h"       # alert if the job does not run for 25 hours
```

- **Use `kron edit` to change a job.** The scheduler then reloads at once.
- **You can also edit a file by hand.** The scheduler reads the change in 60 seconds or less.

<details>
<summary><b>Other files</b></summary>

| Path | Contents |
|---|---|
| `~/.config/kron/alerts.toml` | Alert providers |
| `~/.config/kron/config.toml` | History retention (default: 100 runs per job, 30 days) |
| `~/.local/share/kron/kron.db` | Run history (SQLite) |
| `~/.local/share/kron/daemon.log` | Scheduler log |

</details>

---

## 🤖 For AI agents

- **Read [`skills/kron/SKILL.md`](skills/kron/SKILL.md).** It has all the commands, the output formats and the workflows.
- Each command accepts a job ID, a job name or a unique ID prefix.
- The job files are plain TOML. You can create and edit them.

---

## 🛠️ Development

kron is written in [Blood](https://github.com/anomalyco/blood) 0.0.25.

```bash
blood check                          # typecheck
blood lint                           # lints
blood test                           # unit tests
BLOOD_CPU=generic blood build --release   # builds ./kron (runs on older CPUs too)
```

<details>
<summary><b>Code map</b></summary>

```
main.blood        CLI entry point and command dispatch
cli.blood         Commands and flags
commands/         Command handlers: jobs, view, import, alert, daemon
config.blood      Job files, alert providers, settings, paths
scheduler.blood   Daemon loop
runner.blood      Runs a job and records the result
store.blood       Run history (SQLite)
notify.blood      Telegram, Slack and webhook alerts (via curl)
cron.blood        Cron expression parsing
crontab.blood     Crontab parser for `kron import`
*_tests.blood     Unit tests
```

</details>

---

## 🗺️ Roadmap

- [ ] Export to crontab format
- [ ] Web dashboard

---

## License

MIT
