//! Black-box tests: drive the real `kron` binary in an isolated `$HOME`.
//!
//! These pin user-visible behaviour (output, exit codes, files on disk) so the
//! internals can be refactored freely. Set `KRON_BIN` to an absolute path to run them
//! against another build, e.g. the Blood port in `blood/`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

struct Kron {
    home: tempfile::TempDir,
    extra_path: Option<PathBuf>,
}

impl Kron {
    fn new() -> Self {
        Self {
            home: tempfile::tempdir().unwrap(),
            extra_path: None,
        }
    }

    fn cmd(&self, args: &[&str]) -> Command {
        let bin = std::env::var_os("KRON_BIN").unwrap_or_else(|| env!("CARGO_BIN_EXE_kron").into());
        let mut cmd = Command::new(bin);
        cmd.args(args)
            .env("HOME", self.home.path())
            .env_remove("XDG_CONFIG_HOME")
            .env_remove("XDG_DATA_HOME")
            .env_remove("RUST_LOG")
            .env("RUST_BACKTRACE", "0")
            .env("SHELL", "/bin/sh")
            .env("NO_PROXY", "127.0.0.1,localhost")
            .env_remove("HTTP_PROXY")
            .env_remove("HTTPS_PROXY")
            .env_remove("http_proxy")
            .env_remove("https_proxy")
            .env_remove("ALL_PROXY")
            .env_remove("all_proxy");
        if let Some(ref p) = self.extra_path {
            let path = format!("{}:{}", p.display(), std::env::var("PATH").unwrap());
            cmd.env("PATH", path);
        }
        cmd
    }

    fn run(&self, args: &[&str]) -> Output {
        self.cmd(args).output().unwrap()
    }

    /// Run and assert success; return stdout.
    fn ok(&self, args: &[&str]) -> String {
        let out = self.run(args);
        assert!(
            out.status.success(),
            "kron {args:?} failed\nstdout: {}\nstderr: {}",
            stdout(&out),
            stderr(&out)
        );
        stdout(&out)
    }

    /// Run and assert failure; return stderr.
    fn fail(&self, args: &[&str]) -> String {
        let out = self.run(args);
        assert!(
            !out.status.success(),
            "kron {args:?} unexpectedly succeeded\nstdout: {}",
            stdout(&out)
        );
        stderr(&out)
    }

    /// Add a job, return its id.
    fn add(&self, args: &[&str]) -> String {
        let mut full = vec!["add"];
        full.extend_from_slice(args);
        let out = self.ok(&full);
        out.lines()
            .find_map(|l| l.strip_prefix("Added job "))
            .expect("no job id in add output")
            .trim()
            .to_string()
    }

    fn config_dir(&self) -> PathBuf {
        if cfg!(target_os = "macos") {
            self.home.path().join("Library/Application Support/kron")
        } else {
            self.home.path().join(".config/kron")
        }
    }

    fn data_dir(&self) -> PathBuf {
        if cfg!(target_os = "macos") {
            self.home.path().join("Library/Application Support/kron")
        } else {
            self.home.path().join(".local/share/kron")
        }
    }

    fn job_toml(&self, id: &str) -> PathBuf {
        self.config_dir().join("jobs").join(format!("{id}.toml"))
    }

    fn append_to_job(&self, id: &str, extra: &str) {
        let path = self.job_toml(id);
        let mut s = std::fs::read_to_string(&path).unwrap();
        s.push_str(extra);
        std::fs::write(&path, s).unwrap();
    }

    fn pid_file(&self) -> PathBuf {
        self.data_dir().join("daemon.pid")
    }
}

fn stdout(o: &Output) -> String {
    String::from_utf8_lossy(&o.stdout).into_owned()
}
fn stderr(o: &Output) -> String {
    String::from_utf8_lossy(&o.stderr).into_owned()
}

fn wait_until(timeout: Duration, mut f: impl FnMut() -> bool) -> bool {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        if f() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    false
}

fn kill(pid: u32, sig: &str) {
    let _ = Command::new("kill").args([sig, &pid.to_string()]).status();
}

// ---------------------------------------------------------------------------
// add / list / remove
// ---------------------------------------------------------------------------

#[test]
fn add_list_remove_roundtrip() {
    let k = Kron::new();
    assert!(k.ok(&["list"]).contains("No jobs configured"));

    let out = k.ok(&["add", "0 2 * * *", "--name", "backup", "echo hi"]);
    assert!(out.contains("Name: backup"));
    assert!(out.contains("Schedule: 0 2 * * *"));
    assert!(out.contains("Command: echo hi"));

    let list = k.ok(&["list"]);
    assert!(list.contains("backup"));
    assert!(list.contains("0 2 * * *"));
    assert!(list.contains("echo hi"));
    assert!(list.contains("0/0"));

    let out = k.ok(&["remove", "backup"]);
    assert!(out.contains("Removed job"));
    assert!(k.ok(&["list"]).contains("No jobs configured"));
    assert!(k.fail(&["remove", "backup"]).contains("not found"));
}

#[test]
fn add_writes_toml_and_script_files() {
    let k = Kron::new();
    let id = k.add(&["0 2 * * *", "echo hi"]);
    let toml = std::fs::read_to_string(k.job_toml(&id)).unwrap();
    assert!(toml.contains(&format!("id = \"{id}\"")));
    assert!(toml.contains("schedule = \"0 2 * * *\""));
    // PATH is always captured so jobs find the same binaries.
    assert!(toml.contains("PATH"));
    let script = k.config_dir().join("jobs").join(format!("{id}.sh"));
    assert!(std::fs::read_to_string(script).unwrap().contains("echo hi"));

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(k.job_toml(&id))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o600);
    }

    k.ok(&["remove", &id]);
    assert!(!k.job_toml(&id).exists());
    assert!(
        !k.config_dir()
            .join("jobs")
            .join(format!("{id}.sh"))
            .exists()
    );
}

#[test]
fn add_accepts_cron_and_aliases() {
    let k = Kron::new();
    let out = k.ok(&["add", "@daily", "echo hi"]);
    assert!(out.contains("Schedule: @daily"), "{out}");
    let out = k.ok(&["add", "0 2 * * *", "echo hi"]);
    let sched = out
        .lines()
        .find_map(|l| l.trim().strip_prefix("Schedule: "))
        .unwrap();
    let fields: Vec<_> = sched.split_whitespace().collect();
    assert_eq!(fields[0], "0");
    assert_eq!(fields[1], "2");
}

/// Schedules an existing job file may hold: what the Rust kron wrote for English input, and
/// croner's extensions.
#[test]
fn add_accepts_legacy_schedules() {
    let k = Kron::new();
    for schedule in [
        "0 2 */1 * ?",
        "0 0 L * *",
        "0 0 15W * *",
        "0 0 * * 1#2",
        "0 0 * * 5L",
        "0 0 * * fri-sun",
        "0 0 */2 * 1",
    ] {
        let out = k.ok(&["add", schedule, "echo"]);
        assert!(out.contains(&format!("Schedule: {schedule}")), "{out}");
    }
}

/// Absolute XDG directories are enough on their own (macOS does not use them).
#[cfg(not(target_os = "macos"))]
#[test]
fn xdg_directories_work_without_home() {
    let k = Kron::new();
    let run = |args: &[&str]| {
        k.cmd(args)
            .env_remove("HOME")
            .env("XDG_CONFIG_HOME", k.home.path().join("cfg"))
            .env("XDG_DATA_HOME", k.home.path().join("data"))
            .output()
            .unwrap()
    };
    let out = run(&["add", "0 2 * * *", "-n", "x", "echo hi"]);
    assert!(out.status.success(), "{}", stderr(&out));
    assert!(stdout(&run(&["run", "x"])).contains("Completed successfully"));
    assert!(k.home.path().join("cfg/kron/jobs").is_dir());
    assert!(k.home.path().join("data/kron/kron.db").is_file());
}

#[test]
fn add_rejects_invalid_schedule_and_name() {
    let k = Kron::new();
    assert!(
        k.fail(&["add", "not a schedule", "echo"])
            .contains("invalid schedule")
    );
    // A typo'd cron expression must be rejected, never reinterpreted.
    assert!(
        k.fail(&["add", "60 2 * * *", "echo"])
            .contains("invalid schedule")
    );
    assert!(
        k.fail(&["add", "* * * * *", "-n", "bad name", "echo"])
            .contains("invalid job name")
    );
    assert!(
        k.fail(&["add", "* * * * *", "-n", "../etc", "echo"])
            .contains("invalid job name")
    );
    assert!(k.ok(&["list"]).contains("No jobs configured"));
}

#[test]
fn add_multi_arg_command_is_shell_quoted() {
    let k = Kron::new();
    let id = k.add(&["0 2 * * *", "--", "echo", "hello world", "it's"]);
    assert!(k.ok(&["list"]).contains("echo 'hello world' 'it'\\''s'"));
    let out = k.ok(&["run", &id]);
    assert!(out.contains("hello world it's"), "{out}");
}

#[test]
fn single_arg_command_is_raw_shell() {
    let k = Kron::new();
    let id = k.add(&["0 2 * * *", "echo a && echo b | tr b c"]);
    let out = k.ok(&["run", &id]);
    assert!(out.contains("a\nc"), "{out}");
}

#[test]
fn job_lookup_by_id_prefix_and_name() {
    let k = Kron::new();
    let id = k.add(&["0 2 * * *", "-n", "named", "echo found-it"]);
    assert!(k.ok(&["run", &id[..4]]).contains("found-it"));
    assert!(k.ok(&["run", "named"]).contains("found-it"));
    assert!(k.fail(&["run", "nope"]).contains("not found"));
}

#[test]
fn exact_name_beats_id_prefix() {
    // Names made of hex chars (e.g. "a", "beef") used to be shadowed by any job
    // whose random id started with them.
    let k = Kron::new();
    let named = k.add(&["0 2 * * *", "-n", "a", "echo named-a"]);
    for _ in 0..40 {
        k.add(&["0 2 * * *", "echo other"]);
    }
    let out = k.ok(&["run", "a"]);
    assert!(out.contains("named-a"), "{out}");
    assert!(k.ok(&["history", "a"]).contains("success"));
    assert!(k.ok(&["run", &named]).contains("named-a"));
}

// ---------------------------------------------------------------------------
// run / history / logs / status
// ---------------------------------------------------------------------------

#[test]
fn run_success_is_recorded() {
    let k = Kron::new();
    let id = k.add(&["0 2 * * *", "-n", "ok", "echo out; echo err >&2"]);
    assert!(k.ok(&["status"]).contains("never"));

    let out = k.run(&["run", "ok"]);
    assert!(out.status.success());
    assert!(stdout(&out).contains("Running 'ok'"));
    assert!(stdout(&out).contains("Completed successfully (exit code 0)"));
    assert!(stdout(&out).contains("out"));
    assert!(stderr(&out).contains("err"));

    let hist = k.ok(&["history", "ok"]);
    assert!(hist.contains("Run history for 'ok'"));
    assert!(hist.contains("success"));

    let logs = k.ok(&["logs", "ok"]);
    assert!(logs.contains("=== Job: ok | Run #1"));
    assert!(logs.contains("Status: success | Exit code: 0"));
    assert!(logs.contains("--- stdout ---\nout"));
    assert!(logs.contains("--- stderr ---\nerr"));

    let status = k.ok(&["status"]);
    assert!(status.contains(&id));
    assert!(status.contains("success"));

    assert!(k.ok(&["list"]).contains("1/1"));
}

#[test]
fn run_failure_is_recorded_but_exits_zero() {
    let k = Kron::new();
    k.add(&["0 2 * * *", "-n", "bad", "echo oops >&2; exit 3"]);
    let out = k.run(&["run", "bad"]);
    assert!(
        out.status.success(),
        "current behaviour: kron run exits 0 on job failure"
    );
    assert!(stdout(&out).contains("Failed (exit code 3)"));

    assert!(k.ok(&["history", "bad"]).contains("failed"));
    let logs = k.ok(&["logs", "bad"]);
    assert!(logs.contains("Status: failed | Exit code: 3"));
    assert!(logs.contains("oops"));
    assert!(k.ok(&["list"]).contains("0/1"));
}

#[test]
fn run_timeout_fails_and_is_recorded() {
    let k = Kron::new();
    k.add(&["0 2 * * *", "-n", "slow", "sleep 5"]);
    k.ok(&["edit", "slow", "--timeout", "1s"]);
    let start = Instant::now();
    let err = k.fail(&["run", "slow"]);
    assert!(
        start.elapsed() < Duration::from_secs(4),
        "timeout not enforced"
    );
    assert!(err.contains("timed out"), "{err}");
    let logs = k.ok(&["logs", "slow"]);
    assert!(logs.contains("Status: failed | Exit code: -"));
    assert!(logs.contains("timed out"));
}

#[test]
fn run_uses_working_dir_and_env() {
    let k = Kron::new();
    let dir = tempfile::tempdir().unwrap();
    let dir_str = dir.path().to_str().unwrap();
    k.add(&["0 2 * * *", "-n", "wd", "-w", dir_str, "pwd"]);
    assert!(k.ok(&["run", "wd"]).contains(dir_str));

    // --capture-env snapshots the environment at add time.
    let out = k
        .cmd(&[
            "add",
            "0 2 * * *",
            "-n",
            "env",
            "--capture-env",
            "echo v=$KRON_TEST_SNAPSHOT",
        ])
        .env("KRON_TEST_SNAPSHOT", "captured123")
        .output()
        .unwrap();
    assert!(out.status.success());
    assert!(k.ok(&["run", "env"]).contains("v=captured123"));

    // [job.env] in TOML is applied.
    let id = k.add(&["0 2 * * *", "echo e=$MY_VAR"]);
    let path = k.job_toml(&id);
    let toml = std::fs::read_to_string(&path).unwrap();
    std::fs::write(
        &path,
        toml.replace("[job.env]\n", "[job.env]\nMY_VAR = \"from-toml\"\n"),
    )
    .unwrap();
    assert!(k.ok(&["run", &id]).contains("e=from-toml"));
}

#[test]
fn script_file_takes_precedence_over_toml_command() {
    let k = Kron::new();
    let id = k.add(&["0 2 * * *", "echo from-toml"]);
    let script = k.config_dir().join("jobs").join(format!("{id}.sh"));
    std::fs::write(&script, "#!/bin/bash\necho from-script\n").unwrap();
    assert!(k.ok(&["run", &id]).contains("from-script"));
    assert!(k.ok(&["list"]).contains("echo from-script"));
}

#[test]
fn history_and_logs_navigation() {
    let k = Kron::new();
    assert!(k.ok(&["history"]).contains("No runs recorded yet"));
    assert!(k.fail(&["logs"]).contains("no runs recorded yet"));

    k.add(&["0 2 * * *", "-n", "ja", "echo run-a"]);
    k.add(&["0 2 * * *", "-n", "jb", "echo run-b"]);
    assert!(
        k.ok(&["history", "ja"])
            .contains("No runs recorded for 'ja'")
    );
    assert!(
        k.fail(&["logs", "ja"])
            .contains("no runs recorded for 'ja'")
    );

    k.ok(&["run", "ja"]);
    std::thread::sleep(Duration::from_millis(20));
    k.ok(&["run", "jb"]);
    std::thread::sleep(Duration::from_millis(20));
    k.ok(&["run", "ja"]);

    let all = k.ok(&["history"]);
    assert!(all.contains("Run history (all jobs"));
    assert_eq!(all.matches("success").count(), 3);
    assert_eq!(k.ok(&["history", "-n", "1"]).matches("success").count(), 1);
    assert_eq!(k.ok(&["history", "ja"]).matches("success").count(), 2);

    // logs with no job = most recent across all jobs; --run N walks back.
    assert!(k.ok(&["logs"]).contains("Job: ja | Run #1"));
    assert!(k.ok(&["logs", "--run", "2"]).contains("run-b"));
    assert!(
        k.ok(&["logs", "ja", "--run", "2"])
            .contains("Job: ja | Run #2")
    );
    assert!(
        k.fail(&["logs", "ja", "--run", "3"])
            .contains("run #3 not found")
    );
    assert!(k.fail(&["logs", "--run", "0"]).contains("must be >= 1"));
}

#[test]
fn history_survives_job_removal() {
    let k = Kron::new();
    let id = k.add(&["0 2 * * *", "-n", "gone", "echo bye"]);
    k.ok(&["run", "gone"]);
    k.ok(&["remove", "gone"]);
    assert!(k.ok(&["history", &id]).contains("success"));
    assert!(k.ok(&["history", "gone"]).contains("success"));
    assert!(k.ok(&["logs", &id]).contains("bye"));
    // Removed jobs with runs still show in status.
    let k2 = Kron::new();
    let id2 = k2.add(&["0 2 * * *", "echo x"]);
    k2.ok(&["run", &id2]);
    k2.add(&["0 2 * * *", "echo keep"]);
    k2.ok(&["remove", &id2]);
    assert!(k2.ok(&["status"]).contains(&id2));
}

// ---------------------------------------------------------------------------
// edit
// ---------------------------------------------------------------------------

#[test]
fn edit_updates_fields() {
    let k = Kron::new();
    let id = k.add(&["0 2 * * *", "-n", "job", "echo one"]);

    let out = k.ok(&[
        "edit",
        "job",
        "--schedule",
        "0 * * * *",
        "--command",
        "echo two",
        "--name",
        "renamed",
        "--working-dir",
        "/tmp",
        "--timeout",
        "5m",
    ]);
    assert!(out.contains(&format!("Updated job 'renamed' ({id})")));
    assert!(out.contains("command: \"echo one\" -> \"echo two\""));
    assert!(out.contains("name: \"job\" -> \"renamed\""));

    let toml = std::fs::read_to_string(k.job_toml(&id)).unwrap();
    assert!(toml.contains("timeout = \"5m\""));
    assert!(toml.contains("working_dir = \"/tmp\""));
    assert!(k.ok(&["run", "renamed"]).contains("two"));

    k.ok(&["edit", &id, "--timeout", "none"]);
    assert!(
        !std::fs::read_to_string(k.job_toml(&id))
            .unwrap()
            .contains("timeout")
    );

    k.ok(&["edit", &id, "--disable"]);
    assert!(k.ok(&["list"]).contains(" no "));
    k.ok(&["edit", &id, "--enable"]);
    assert!(k.ok(&["list"]).contains(" yes "));
    k.ok(&["edit", &id, "--once"]);
    assert!(k.ok(&["list"]).contains(" once "));
    k.ok(&["edit", &id, "--no-once"]);
    assert!(k.ok(&["list"]).contains(" yes "));

    assert!(k.ok(&["edit", &id, "--enable"]).contains("No changes"));
}

#[test]
fn edit_rejects_bad_input() {
    let k = Kron::new();
    k.add(&["0 2 * * *", "-n", "one", "echo"]);
    k.add(&["0 2 * * *", "-n", "two", "echo"]);
    assert!(k.fail(&["edit", "one"]).contains("nothing to edit"));
    assert!(
        k.fail(&["edit", "one", "--name", "two"])
            .contains("already exists")
    );
    assert!(
        k.fail(&["edit", "one", "--timeout", "5x"])
            .contains("invalid timeout")
    );
    assert!(
        k.fail(&["edit", "one", "--schedule", "garbage"])
            .contains("invalid schedule")
    );
    assert!(
        k.fail(&["edit", "one", "--name", "bad name"])
            .contains("invalid job name")
    );
    assert!(
        k.fail(&["edit", "missing", "--enable"])
            .contains("not found")
    );
}

#[test]
fn invalid_toml_job_is_skipped_not_fatal() {
    let k = Kron::new();
    k.add(&["0 2 * * *", "-n", "good", "echo"]);
    std::fs::write(k.config_dir().join("jobs/broken.toml"), "not = [valid").unwrap();
    let list = k.ok(&["list"]);
    assert!(list.contains("good"));
}

// ---------------------------------------------------------------------------
// alerts
// ---------------------------------------------------------------------------

#[test]
fn alert_provider_management() {
    let k = Kron::new();
    assert!(
        k.ok(&["alert", "list"])
            .contains("No alert providers configured")
    );
    assert!(
        k.ok(&["alert", "test"])
            .contains("No alert providers configured")
    );

    k.ok(&[
        "alert",
        "add-telegram",
        "--token",
        "123:ABC",
        "--chat-id",
        "42",
    ]);
    k.ok(&[
        "alert",
        "add-slack",
        "--webhook-url",
        "https://hooks.slack.com/services/AAAA/BBBB/CCCCCCCC",
    ]);
    k.ok(&["alert", "add-webhook", "--url", "https://example.com/hook"]);

    let list = k.ok(&["alert", "list"]);
    assert!(list.contains("1. Telegram (chat_id: 42)"));
    assert!(list.contains("2. Slack (webhook: https://hooks.slack.com/servic...)"));
    assert!(list.contains("3. Webhook (https://example.com/hook)"));
    assert!(!list.contains("123:ABC"), "token must not be printed");

    let alerts = k.config_dir().join("alerts.toml");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&alerts).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
    }

    assert!(k.ok(&["alert", "remove", "2"]).contains("Removed Slack"));
    assert!(
        k.fail(&["alert", "remove", "5"])
            .contains("invalid provider index")
    );
    assert!(
        k.fail(&["alert", "remove", "0"])
            .contains("invalid provider index")
    );
    let list = k.ok(&["alert", "list"]);
    assert!(list.contains("2. Webhook"));
    assert!(!list.contains("Slack"));
}

/// Minimal HTTP sink: accepts POSTs and forwards each request body over a channel.
fn webhook_sink() -> (String, mpsc::Receiver<String>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/hook", listener.local_addr().unwrap());
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { continue };
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut len = 0usize;
            loop {
                let mut line = String::new();
                if reader.read_line(&mut line).unwrap_or(0) == 0 {
                    break;
                }
                let lower = line.to_ascii_lowercase();
                if let Some(v) = lower.strip_prefix("content-length:") {
                    len = v.trim().parse().unwrap_or(0);
                }
                if line == "\r\n" {
                    break;
                }
            }
            let mut body = vec![0; len];
            let _ = reader.read_exact(&mut body);
            let _ = stream
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
            let _ = tx.send(String::from_utf8_lossy(&body).into_owned());
        }
    });
    (url, rx)
}

#[test]
fn alert_test_sends_webhook() {
    let k = Kron::new();
    let (url, rx) = webhook_sink();
    k.ok(&["alert", "add-webhook", "--url", &url]);
    let out = k.ok(&["alert", "test"]);
    assert!(out.contains("Webhook: sent successfully"), "{out}");
    let body = rx.recv_timeout(Duration::from_secs(5)).unwrap();
    assert!(body.contains("\"subject\":\"kron test alert\""), "{body}");
    assert!(body.contains("timestamp"));
}

// ---------------------------------------------------------------------------
// import
// ---------------------------------------------------------------------------

fn with_fake_crontab(k: &mut Kron, contents: &str) {
    let bin = k.home.path().join("fakebin");
    std::fs::create_dir_all(&bin).unwrap();
    let data = bin.join("crontab.txt");
    std::fs::write(&data, contents).unwrap();
    let script = bin.join("crontab");
    std::fs::write(&script, format!("#!/bin/sh\ncat '{}'\n", data.display())).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    k.extra_path = Some(bin);
}

const CRONTAB: &str = "\
SHELL=/bin/bash
# comment
0 2 * * * /usr/bin/backup.sh # nightly backup
*/5 * * * * /usr/bin/check-health
@reboot /usr/bin/startup
@daily /usr/bin/backup.sh
";

#[test]
fn import_all_from_crontab() {
    let mut k = Kron::new();
    with_fake_crontab(&mut k, CRONTAB);
    let out = k.ok(&["import", "--all"]);
    assert!(out.contains("Found 3 crontab entries"), "{out}");
    assert!(out.contains("Imported 3 job(s)"));
    let list = k.ok(&["list"]);
    assert!(list.contains("nightly-backup"));
    assert!(list.contains("check-health"));
    assert!(list.contains("backup "), "{list}");
    assert!(list.contains("*/5 * * * *"));
    assert!(list.contains("0 0 * * *"));
}

#[test]
fn import_interactive_selection() {
    let mut k = Kron::new();
    with_fake_crontab(&mut k, CRONTAB);
    let mut child = k
        .cmd(&["import"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    child.stdin.take().unwrap().write_all(b"1,3\n").unwrap();
    let out = child.wait_with_output().unwrap();
    assert!(out.status.success());
    assert!(stdout(&out).contains("Imported 2 job(s)"));
    let list = k.ok(&["list"]);
    assert!(list.contains("nightly-backup"));
    assert!(!list.contains("check-health"));

    // Importing the same entry twice gets a unique name.
    k.ok(&["import", "--all"]);
    assert!(k.ok(&["list"]).contains("nightly-backup-2"));

    // Bad selection fails, empty selection aborts.
    let mut child = k
        .cmd(&["import"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child.stdin.take().unwrap().write_all(b"9\n").unwrap();
    assert!(!child.wait_with_output().unwrap().status.success());
    let mut child = k
        .cmd(&["import"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    child.stdin.take().unwrap().write_all(b"\n").unwrap();
    assert!(stdout(&child.wait_with_output().unwrap()).contains("Aborting"));
}

#[test]
fn import_empty_crontab() {
    let mut k = Kron::new();
    with_fake_crontab(&mut k, "# only comments\nFOO=bar\n@reboot x\n");
    assert!(k.ok(&["import", "--all"]).contains("No importable entries"));
}

// ---------------------------------------------------------------------------
// daemon
// ---------------------------------------------------------------------------

/// Daemon tests run one at a time so they cannot observe each other's process.
static DAEMON_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

struct Daemon(Child);
impl Drop for Daemon {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn read_pid(path: &Path) -> Option<u32> {
    std::fs::read_to_string(path).ok()?.trim().parse().ok()
}

#[test]
fn daemon_background_start_stop_restart() {
    let _serial = DAEMON_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let k = Kron::new();
    assert!(
        k.fail(&["daemon", "stop"])
            .contains("is the daemon running")
    );

    assert!(k.ok(&["daemon", "status"]).contains("not running"));
    let out = k.ok(&["daemon", "start"]);
    assert!(out.contains("kron daemon started (pid"), "{out}");
    let pid = read_pid(&k.pid_file()).unwrap();
    assert!(
        k.ok(&["daemon", "status"])
            .contains(&format!("running (pid {pid})"))
    );

    assert!(k.fail(&["daemon", "start"]).contains("already running"));
    assert!(
        k.fail(&["daemon", "start", "--foreground"])
            .contains("already running")
    );

    // Job changes signal the running daemon.
    assert!(
        k.ok(&["add", "0 2 * * *", "echo"])
            .contains("Daemon notified")
    );

    k.ok(&["daemon", "restart"]);
    let new_pid = read_pid(&k.pid_file()).unwrap();
    assert_ne!(pid, new_pid);

    assert!(
        k.ok(&["daemon", "stop"])
            .contains(&format!("stopped (pid {new_pid})"))
    );
    assert!(wait_until(Duration::from_secs(5), || !k
        .pid_file()
        .exists()));
    // Without a daemon nobody is notified.
    assert!(
        !k.ok(&["add", "0 2 * * *", "echo"])
            .contains("Daemon notified")
    );
}

#[test]
fn stale_pid_file_never_signals_a_stranger() {
    // A PID file left by a crashed daemon may name a PID now owned by an
    // unrelated process. stop must not SIGTERM it and add must not SIGHUP it.
    let _serial = DAEMON_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let k = Kron::new();
    let mut stranger = Daemon(Command::new("sleep").arg("30").spawn().unwrap());
    std::fs::create_dir_all(k.data_dir()).unwrap();
    std::fs::write(k.pid_file(), stranger.0.id().to_string()).unwrap();

    assert!(
        k.fail(&["daemon", "stop"])
            .contains("is the daemon running")
    );
    assert!(
        !k.ok(&["add", "0 2 * * *", "echo"])
            .contains("Daemon notified")
    );
    std::thread::sleep(Duration::from_millis(200));
    assert!(
        stranger.0.try_wait().unwrap().is_none(),
        "unrelated process was signalled"
    );

    // And a daemon starts fine over the stale file.
    let out = k.ok(&["daemon", "start"]);
    assert!(out.contains("kron daemon started"), "{out}");
    k.ok(&["daemon", "stop"]);
}

/// The full loop: daemon fires due jobs, records them, alerts on failure,
/// removes `--once` jobs, fires dead-man (`on_silence`) alerts, and shuts
/// down cleanly on SIGTERM. Slow by nature (cron has minute granularity).
#[test]
fn daemon_runs_jobs_alerts_and_shuts_down() {
    let _serial = DAEMON_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let k = Kron::new();
    let (url, rx) = webhook_sink();
    k.ok(&["alert", "add-webhook", "--url", &url]);

    k.add(&["* * * * *", "-n", "tick", "echo tick"]);
    let fail_id = k.add(&["* * * * *", "-n", "boom", "echo kaboom >&2; exit 7"]);
    k.append_to_job(&fail_id, "\n[job.alert]\non_failure = true\n");
    k.add(&["* * * * *", "-n", "oneshot", "--once", "echo once"]);
    // Legacy schedules that are due every day: either day field is enough when both are
    // restricted, even if one starts with `*`, and croner's `L` is accepted.
    k.add(&["* * */31 * 0-6", "-n", "either-day", "echo either"]);
    k.add(&["* * L * 0-6", "-n", "last-day", "echo last"]);
    let off_id = k.add(&["* * * * *", "-n", "off", "echo off"]);
    k.ok(&["edit", &off_id, "--disable"]);
    let silent_id = k.add(&["0 0 1 1 *", "-n", "silent", "echo never"]);
    k.append_to_job(
        &silent_id,
        "\n[job.alert]\non_failure = false\non_silence = \"30s\"\n",
    );

    let child = k
        .cmd(&["daemon", "start", "--foreground"])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let mut daemon = Daemon(child);
    assert!(wait_until(Duration::from_secs(5), || read_pid(
        &k.pid_file()
    )
    .is_some()));

    // SIGHUP reload: a job added after start is picked up too.
    assert!(
        k.ok(&["add", "* * * * *", "-n", "late", "echo late"])
            .contains("Daemon notified")
    );

    // Within ~2 minutes every-minute jobs must have run.
    let ran = wait_until(Duration::from_secs(130), || {
        let h = k.ok(&["history", "-n", "50"]);
        ["tick", "boom", "oneshot", "late", "either-day", "last-day"]
            .iter()
            .all(|j| h.contains(j))
    });
    assert!(ran, "jobs did not run:\n{}", k.ok(&["history", "-n", "50"]));

    let mut bodies = Vec::new();
    let got_alerts = wait_until(Duration::from_secs(130), || {
        while let Ok(b) = rx.try_recv() {
            bodies.push(b);
        }
        bodies.iter().any(|b| b.contains("kron job failed: boom"))
            && bodies.iter().any(|b| b.contains("kron job silent: silent"))
    });
    assert!(got_alerts, "alerts missing: {bodies:?}");
    let failed = bodies
        .iter()
        .find(|b| b.contains("kron job failed: boom"))
        .unwrap();
    assert!(failed.contains("Exit code: 7"));
    assert!(failed.contains("kaboom"));
    assert!(
        !bodies.iter().any(|b| b.contains("tick")),
        "success must not alert by default"
    );

    assert!(k.ok(&["logs", "tick"]).contains("tick"));
    assert!(k.ok(&["logs", "boom"]).contains("Exit code: 7"));
    // --once job ran and removed itself; history is kept.
    assert!(!k.ok(&["list"]).contains("oneshot"));
    assert!(k.ok(&["history", "oneshot"]).contains("success"));
    // disabled job never ran.
    assert!(k.ok(&["history", "off"]).contains("No runs recorded"));

    let pid = daemon.0.id();
    kill(pid, "-TERM");
    let status = daemon.0.wait().unwrap();
    assert!(status.success(), "daemon exit: {status}");
    assert!(!k.pid_file().exists(), "pid file should be cleaned up");
    std::mem::forget(daemon);
}
