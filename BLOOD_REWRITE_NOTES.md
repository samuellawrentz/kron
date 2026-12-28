# kron in Blood: rewrite notes

Issue: samuellawrentz/kron#12, "Rewrite kron in Blood". The Rust v0.6.2 sources stay in `src/`; the Blood
port lives in `blood/`. Built and tested with Blood 0.0.25 on Linux x86-64.

**Status:** all commands and the daemon work, and all 28 integration tests pass against the Blood release
binary. **Sending alerts needs the `curl` program** ([why](#alerts)). macOS code paths are
written but were never run.

## Build and test

```sh
export PATH="$HOME/.blood/bin:$PATH"
cd blood
blood build kron.main -o ./kron     # release build; add --dev for a quick one
blood check && blood lint && blood test
cd .. && KRON_BIN=$PWD/blood/kron cargo test --test cli   # the integration suite against the Blood binary
```

## Slim-down

The first version copied the Rust binary's output byte for byte, which meant porting parts of several Rust
crates by hand. On review Samuel asked for a lean, idiomatic version. Hand-ported code gave way to Blood's
own libraries:

| Removed | Replaced by |
|---|---|
| `clap.blood`, a `clap` lookalike | `std`'s `cli`: `cli.blood` is now `@derive(cli.Command)` types |
| `cron.blood`, a port of `croner` | `pkg/schedule`, plus a small layer for existing jobs (see [Codex review](#codex-review)) |
| `english.blood` and the `regex` dependency | nothing (scope trim, below) |
| `document.blood`, typed TOML reading and quoting | `pkg/toml` and `@derive(std.Json)`: the TOML document is decoded as JSON |
| `log.blood`, `tracing`-style output | `std.Log` with `pkg/log` |
| `clock.blood`, `output.blood` | `std.time`, `std.text` tables |
| `anyhow`-style error chains | one message: `failed to start job: No such file or directory` |
| Retry loop, proxy rules, URL credentials, and later the HTTP client itself | `pkg/schedule` retry and the `curl` program |

| Lines | First version | Slimmed | After the Codex review |
|---|---|---|---|
| Code | 4,675 | 2,423 | 2,519 |
| Tests | 597 | 416 | 510 |
| Total | 5,272 | 2,839 | 3,029 (-43%) |

### Intentional scope trim: no English schedules

`kron add "every day at 2am"` is no longer accepted. A schedule is five cron fields or an alias: `@hourly`,
`@daily`, `@midnight`, `@weekly`, `@monthly`, `@yearly`, `@annually`. Anything else fails with a reason, such
as `minute is out of range`. `@reboot` is refused: neither `pkg/schedule` nor the Rust kron supports it.

**Existing jobs keep working.** The Rust kron saved English schedules as cron with a `?` in it
(`0 2 */1 * ?`), which `pkg/schedule` rejects, so `cron.blood` reads `?` as `*`. Without that, those jobs
would silently stop.

In `tests/cli.rs`, the two tests that used English now use cron. `add_human_readable_schedule` became
`add_accepts_cron_and_aliases`: its field checks stay, and its check for the English echo became one for
`@daily`. Every other assertion is unchanged, and the Rust binary passes the edited suite too. `README.md`,
`CLAUDE.md` and `kron/SKILL.md` now show cron only.

## Codex review

Codex reviewed the slimmed port and found five problems. All five were real and are fixed.

1. **Day fields combined differently (major).** With both day fields restricted and one starting with `*`
   (`* * */2 * 1`), `pkg/schedule` needs both to match; Rust fires when either does. `cron.blood` now keeps the
   two day fields as separate `pkg/schedule` schedules and combines them Rust's way.
2. **`L`, `W` and `#` jobs were silently skipped (major).** They are supported again. I chose support over a
   warning because an existing job should not stop on upgrade, and it was cheap: `pkg/schedule` still parses
   every plain part, and about 30 lines handle the rest.
3. **`curl` followed HTTPS-to-HTTP redirects (major).** These notes had claimed otherwise. A request that starts
   on HTTPS is now only redirected to HTTPS (`proto-redir`).
4. **Alerts used unaudited TLS by default (major).** `curl` is now the only transport, with certificate checks
   always on. I removed Blood's HTTP and TLS packages rather than keep an opt-in: that leaves no unaudited TLS
   in the binary, and made it smaller and quicker to build. Without `curl`, `alert add-*` warns, and `alert test`
   and the daemon's log say `curl is not installed; kron needs it to send alerts`.
5. **Absolute XDG directories still needed `HOME` (minor).** `HOME` is now only needed for a missing default.

Testing the first two against `croner` itself showed two more silent differences, also fixed: `fri-sun` was
refused, and `1/2` in the weekday field left out Sunday. Two smaller `curl` problems were fixed as well: brackets
and braces in a URL were expanded as patterns, and a URL without `http://` or `https://` was guessed at.

Tests added:

- 30 schedules over 60 fixed days, with the expected days computed by `croner` 2.2.0. A larger one-off run (not
  in the repo) compared 3,510 schedules over 900 days each; the only two differences were dates that never
  exist, which kron refuses and `croner` accepts but never fires.
- Integration, on both binaries: legacy schedules are accepted; XDG directories work without `HOME`; and the
  daemon fires a `*/31` + weekday job and an `L` + weekday job.
- Redirect policy, `curl` option injection and refused URLs, as unit tests on the `curl` configuration.

Checked by hand against a local HTTPS server: 301, 302, 303, 307 and 308 to HTTP are refused and to HTTPS are
followed, including Codex's proxy-variable case; untrusted and wrong-host certificates are refused; a token does
not appear in output or process arguments. These need a TLS server, so they are not in the automated suite.

## Layout

| Blood (`blood/`) | Role | Rust |
|---|---|---|
| `main`, `cli` | entry point, commands and flags | `main.rs` |
| `config` | job files, alert providers, settings, paths | `config.rs` |
| `cron`, `crontab` | schedules, with the rules existing jobs rely on; crontab parsing for `import` | `crontab.rs`, `croner` |
| `store` | run history in SQLite (`pkg/bsqlite`) | `store.rs` |
| `runner`, `scheduler` | running jobs; the daemon loop | `runner.rs`, `scheduler.rs` |
| `notify` | Telegram, Slack, webhook (through `curl`) | `notify.rs` |
| `native` | `sd_notify`, the only C calls | in `scheduler.rs` |
| `error` | the error type and printing | `anyhow` |
| `commands/{jobs,view,daemon,alert,import}` | command handlers | `commands/*.rs` |

All commands are done: `add`, `edit` (with `--enable`/`--disable`, `--once`/`--no-once`), `run`, `list`, `remove`,
`status`, `history`, `logs`, `import`, `alert add-telegram|add-slack|add-webhook|list|test|remove` and
`daemon start|stop|restart|status|install|uninstall`.

The daemon's main thread owns all state. Each running job and each alert delivery gets its own OS thread;
jobs report back over a channel and wake the main loop.

## Results

| Suite | Rust | Blood |
|---|---|---|
| Integration tests (`tests/cli.rs`) | 28/28 | 28/28 (release binary) |
| Unit tests | 24/24 | 36/36 |
| `blood check`, `blood lint`, `blood lint --dead` | | clean, 0 findings |

Also checked by hand on the slimmed binary: jobs and history written by Rust, read and edited by Blood, and read
back by Rust; both binaries running 150 jobs in one database at once; each CLI controlling the other's daemon;
overlap skip; stopping the daemon mid-job; `READY=1` and `WATCHDOG=1` reaching a notify socket; `import`; time
zones. (These ran before the Codex fixes, which did not touch that code.)
`daemon install`/`uninstall` ran against a fake `systemctl`. No real Telegram or Slack message was sent.

| Measure | Rust | Blood, first version | Slimmed | After the Codex review |
|---|---|---|---|---|
| Release build, cold | 59.7 s (given baseline) | 26-29 s | 26-30 s | 18-19 s |
| Release build after a one-line edit | not measured | 4.8 s | 3.0 s | 2.3 s |
| Binary size (bytes) | 6,801,368 | 8,448,416 | 8,145,312 | 6,965,664 |
| Idle daemon memory (RSS) | 7.5 MB | 9.2 MB | 8.9 MB | 8.2 MB |

Median command time in ms, with 20 jobs and 2,001 recorded runs, both measured in the same session:

| Command | Rust | Blood |
|---|---|---|
| `--version` | 1.0 | 0.6 |
| `list` | 6.0 | 8.3 |
| `status` | 5.6 | 8.8 |
| `history` | 3.9 | 7.6 |
| `logs j0` | 4.9 | 9.8 |
| `run j0` | 8.3 | 8.1 |
| `add` | 1.6 | 0.8 |
| `daemon status` | 1.2 | 0.6 |

## Alerts

Alerts carry Telegram bot tokens, webhook secrets and job output, so they go out through the `curl` program: its
TLS is fit for production, and it brings the system's certificates and proxy settings. Blood's own TLS is, in its
authors' words, unaudited and not for production. The cost is that kron is no longer dependency-free: **alerts,
and only alerts, need `curl` on the `PATH`** of whoever runs the daemon. The Rust kron needs nothing.

The URL and body are passed on stdin, so tokens don't show up in the process list, and error messages never
include the URL.

## Behaviour that differs from the Rust kron

Schedules:

- No English schedules.
- Dates that never occur, like `0 0 30 2 *`, are refused. Rust accepts them and never fires.
- Slightly more is accepted: `@midnight`, and `*` inside a list. `7L` means the last Sunday; in Rust it never fires.

Command line and output:

- Help, usage errors and table spacing are `std.cli`'s and `std.text`'s own. Exit codes are the same: 0, 1 for
  failures, 2 for usage errors.
- There is no `kron help <command>`; use `kron <command> --help`.
- Warnings and `-v` events go to stderr, not stdout, in `pkg/log`'s format. `RUST_LOG` takes a level (`info`).
- Errors are one line, without a `Caused by:` list. A run that can't start now records the reason too.
- Jobs are listed in file-name order; Rust uses whatever order the directory returns.

Files and network:

- Job files are written with plain quoted strings. Rust's quoting styles are still read, and Rust reads Blood's files.
- Without `HOME`, a default directory is an error; Rust falls back to the password file.
- Alerts need `curl`. For `http://` webhooks it only honours lowercase `http_proxy`.
- An alert redirected from HTTPS to plain HTTP fails. Rust follows it.
- The default build needs a CPU with AVX2 (`x86-64-v3`). `BLOOD_CPU=generic` builds for older ones; that was
  tested on the first version only.

## Blood gaps and workarounds

| Gap in 0.0.25 | Workaround |
|---|---|
| `bsqlite` has no correlated subquery in `DELETE` | history pruning uses a window function with the same result |
| `bsqlite` can report "locked" on open, before a busy timeout can be set | `store.blood` retries for 5 s |
| `std.cli` has no "one or more" positional | `main.blood` checks that `add` got a command |
| No Unix datagram sockets | two C calls in `native.blood` |
| Layers with state can't cross threads | an alert's thread makes its own log layer |
| A channel closes when its last `Sink` is released (documented) | the daemon holds one; found when quick jobs lost their results, now a regression test |

Database migrations use the same SQL and numbering as Rust, but take the write lock first. That avoids a race the
Rust binary has: several Rust processes creating a new database at once can fail with "index
idx_runs_job_started already exists".

## Blood references read

These were read before writing Blood code, except where marked. This file was written at the end of the first version,
not at the start as the task asked.

- `skills/blood/SKILL.md`, and the installed `~/.blood/toolchains/v0.0.25/share/skill/SKILL.md` (diffed against it)
- `references/{language,errors,traps}.md` (installed copies, diffed against the repo's), `skills/blood/references/packages.md`
- `skills/blood/examples/`: `io`, `idioms`, `filter`, `defer`, `cli/main`; after the port: `hello`, `top3`, `tour`,
  `concurrency`, `bytes`, `byte_keys`, `ints`, `memfs`, and most of `smoke`. Not read: `par_bytes_tests`, `kqueue_server`
- `share/skill/{std.sig,pkg.sig}`: only searched (2 MB); live signatures came from `blood map` and `blood show`
- `AGENTS.md`, `CLAUDE.md`, `README.md` (the last part), `docs/style.md`
- `docs/guide/`: `README`, `language`, `style`, `naming`, `packages`, `ffi`, `testing`, `traps`, `effects`, `ownership`,
  `concurrency`, `upgrading`, `bytes`; after the port, most of `perf`. Not read: `ui`
- `std/README.md`; in `std/`, parts of: `sys/{thread,signals,fs/lock,unix}.blood`, `sys/process/{capture,spawn}.blood`
- Package READMEs: `bsqlite`, `toml`, `tls`, `http/tls`, `schedule`, `time`, and the first part of `sql` and `http`.
  Source, in parts: `bsqlite/{database,error}`, `toml/cst`, `http/client/{live,error,redirect,request}`, `http/h1/response`
- `examples/README.md`; after the port, `examples/c-library/`. Not read: the other three examples
- kron: `kron/SKILL.md`, `AGENTS.md`, `CLAUDE.md`, `README.md`, all of `src/` and `tests/cli.rs`
- For exact behaviour of the first version: the sources of `croner`, `english-to-cron`, `toml_write` and `clap_builder`
- For the slim-down and the review fixes, in parts: `std/cli/{lib,parse,derive_tests}`, `std/{log,json}`, `std/sys/host/dirs`,
  `pkg/schedule/{cron,schedule,run}`, `pkg/log/{README,filter,stderr,format}`, `pkg/config/README`
