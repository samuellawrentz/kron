//! Job definitions (one TOML + one `.sh` per job), alert providers, settings, and paths.

use std::collections::HashMap;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context, Result, bail};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Deserializer, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Job {
    pub id: String,
    #[serde(default)]
    pub name: Option<String>,
    pub command: String,
    pub schedule: String,
    #[serde(default)]
    pub working_dir: Option<String>,
    #[serde(default = "yes")]
    pub enabled: bool,
    #[serde(default, deserialize_with = "duration_opt")]
    pub timeout: Option<String>,
    #[serde(default)]
    pub env: Option<HashMap<String, String>>,
    #[serde(default)]
    pub alert: Option<JobAlert>,
    #[serde(default)]
    pub once: bool,
}

impl Job {
    /// Human-facing identifier: the name if set, otherwise the id.
    pub fn label(&self) -> &str {
        self.name.as_deref().unwrap_or(&self.id)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[allow(clippy::struct_field_names)] // field names are the TOML keys
pub struct JobAlert {
    #[serde(default = "yes")]
    pub on_failure: bool,
    #[serde(default)]
    pub on_success: bool,
    /// Dead-man switch: alert if the job hasn't run within this duration (e.g. "1h").
    #[serde(default, deserialize_with = "duration_opt")]
    pub on_silence: Option<String>,
}

fn yes() -> bool {
    true
}

/// Jobs are stored under a `[job]` table.
#[derive(Deserialize)]
struct JobFile {
    job: Job,
}
#[derive(Serialize)]
struct JobFileRef<'a> {
    job: &'a Job,
}

// ---------------------------------------------------------------------------
// Durations: bare seconds or a number with an s/m/h suffix.
// ---------------------------------------------------------------------------

fn parse_secs(s: &str) -> Option<u64> {
    let (num, mult) = match s.as_bytes().last()? {
        b'h' => (&s[..s.len() - 1], 3600),
        b'm' => (&s[..s.len() - 1], 60),
        b's' => (&s[..s.len() - 1], 1),
        _ => (s, 1),
    };
    num.parse::<u64>().ok().map(|n| n.saturating_mul(mult))
}

/// Parse a duration like "30", "30s", "5m", "1h". Zero is treated as "no duration".
pub fn parse_duration(s: &str) -> Option<Duration> {
    parse_secs(s).filter(|&n| n > 0).map(Duration::from_secs)
}

fn duration_opt<'de, D: Deserializer<'de>>(de: D) -> Result<Option<String>, D::Error> {
    let opt = Option::<String>::deserialize(de)?;
    if let Some(s) = &opt
        && parse_secs(s).is_none()
    {
        return Err(serde::de::Error::custom(format!(
            "invalid duration \"{s}\": expected bare seconds (\"30\"), or a number with suffix s/m/h (\"30s\", \"5m\", \"1h\")"
        )));
    }
    Ok(opt)
}

// ---------------------------------------------------------------------------
// Paths and private file I/O
// ---------------------------------------------------------------------------

fn config_dir() -> PathBuf {
    dirs::config_dir()
        .unwrap_or_else(|| PathBuf::from(".config"))
        .join("kron")
}

pub fn jobs_dir() -> PathBuf {
    config_dir().join("jobs")
}

pub fn data_dir() -> PathBuf {
    dirs::data_dir()
        .unwrap_or_else(|| PathBuf::from(".local/share"))
        .join("kron")
}

pub fn db_path() -> PathBuf {
    data_dir().join("kron.db")
}

pub fn pid_path() -> PathBuf {
    data_dir().join("daemon.pid")
}

/// The `.sh` file a job actually executes.
pub fn script_path(id: &str) -> PathBuf {
    jobs_dir().join(format!("{id}.sh"))
}

fn toml_path(id: &str) -> PathBuf {
    jobs_dir().join(format!("{id}.toml"))
}

/// Create `dir` (and parents) and restrict it to the owner.
pub fn private_dir(dir: &Path) -> Result<()> {
    std::fs::create_dir_all(dir).with_context(|| format!("failed to create {}", dir.display()))?;
    std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))?;
    Ok(())
}

/// Write a file readable only by the owner. Job commands, env snapshots and
/// alert tokens all routinely contain secrets.
fn write_private(path: &Path, contents: &str) -> Result<()> {
    if let Some(dir) = path.parent() {
        private_dir(dir)?;
    }
    std::fs::write(path, contents)
        .with_context(|| format!("failed to write {}", path.display()))?;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
    Ok(())
}

fn load_toml_or_default<T: DeserializeOwned + Default>(path: &Path) -> Result<T> {
    match std::fs::read_to_string(path) {
        Ok(s) => toml::from_str(&s).with_context(|| format!("failed to parse {}", path.display())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(T::default()),
        Err(e) => Err(e.into()),
    }
}

// ---------------------------------------------------------------------------
// Jobs
// ---------------------------------------------------------------------------

/// Job names are used on the command line: alphanumeric, `-` and `_`, max 64 chars.
pub fn validate_job_name(name: &str) -> Result<()> {
    let reason = if name.is_empty() {
        "job name cannot be empty"
    } else if name.len() > 64 {
        "job name too long (max 64 characters)"
    } else if !name
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
    {
        "job name must contain only alphanumeric characters, hyphens, and underscores"
    } else {
        return Ok(());
    };
    bail!("invalid job name '{name}': {reason}")
}

pub fn generate_short_id() -> String {
    uuid::Uuid::new_v4().simple().to_string()[..8].to_string()
}

/// Read a job's `.sh` body (without the shebang), if the file exists and is non-empty.
fn load_script(id: &str) -> Option<String> {
    let content = std::fs::read_to_string(script_path(id)).ok()?;
    let body = match content.strip_prefix("#!") {
        Some(rest) => rest.split_once('\n').map_or("", |(_, body)| body),
        None => &content,
    };
    let body = body.trim();
    (!body.is_empty()).then(|| body.to_string())
}

/// Load a job TOML. The `.sh` script, which is what actually runs, wins over the
/// TOML `command` field so hand edits to the script are reflected everywhere.
pub fn load_job(path: &Path) -> Result<Job> {
    let mut job = toml::from_str::<JobFile>(&std::fs::read_to_string(path)?)?.job;
    if let Some(name) = &job.name {
        validate_job_name(name)?;
    }
    if let Some(command) = load_script(&job.id) {
        job.command = command;
    }
    Ok(job)
}

/// Write `<id>.toml` and `<id>.sh`; returns the TOML path.
pub fn save_job(job: &Job) -> Result<PathBuf> {
    let path = toml_path(&job.id);
    write_private(&path, &toml::to_string(&JobFileRef { job })?)?;
    write_private(
        &script_path(&job.id),
        &format!("#!/bin/bash\n{}\n", job.command),
    )?;
    Ok(path)
}

/// Load every job, skipping (and logging) files that fail to parse.
pub fn load_all_jobs() -> Result<Vec<Job>> {
    let dir = jobs_dir();
    if !dir.exists() {
        return Ok(Vec::new());
    }
    let mut jobs = Vec::new();
    for entry in std::fs::read_dir(&dir)?.flatten() {
        let path = entry.path();
        if path.extension().is_some_and(|e| e == "toml") {
            match load_job(&path) {
                Ok(job) => jobs.push(job),
                Err(e) => tracing::warn!(path = %path.display(), "failed to load job config: {e}"),
            }
        }
    }
    Ok(jobs)
}

pub fn delete_job_file(id: &str) -> Result<()> {
    let _ = std::fs::remove_file(script_path(id));
    match std::fs::remove_file(toml_path(id)) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => bail!("job not found: {id}"),
        other => Ok(other?),
    }
}

/// Resolve a job by exact id, then exact name, then unique id prefix.
pub fn find_job(query: &str) -> Result<Option<Job>> {
    let exact = toml_path(query);
    if exact.exists() {
        return load_job(&exact).map(Some);
    }
    let jobs = load_all_jobs()?;
    if let Some(job) = jobs.iter().find(|j| j.name.as_deref() == Some(query)) {
        return Ok(Some(job.clone()));
    }
    let mut matches: Vec<Job> = jobs
        .into_iter()
        .filter(|j| j.id.starts_with(query))
        .collect();
    if matches.len() > 1 {
        let labels: Vec<_> = matches.iter().map(Job::label).collect();
        bail!("ambiguous job query, matches: {}", labels.join(", "));
    }
    Ok(matches.pop())
}

/// Like [`find_job`], but a missing job is an error.
pub fn require_job(query: &str) -> Result<Job> {
    find_job(query)?.with_context(|| format!("job '{query}' not found"))
}

// ---------------------------------------------------------------------------
// Alert providers and global settings
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct AlertConfig {
    #[serde(default)]
    pub provider: Vec<AlertProvider>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "lowercase")]
pub enum AlertProvider {
    Telegram { token: String, chat_id: String },
    Slack { webhook_url: String },
    Webhook { url: String },
}

impl AlertProvider {
    pub fn kind(&self) -> &'static str {
        match self {
            Self::Telegram { .. } => "Telegram",
            Self::Slack { .. } => "Slack",
            Self::Webhook { .. } => "Webhook",
        }
    }
}

fn alerts_path() -> PathBuf {
    config_dir().join("alerts.toml")
}

pub fn load_alerts() -> Result<AlertConfig> {
    load_toml_or_default(&alerts_path())
}

pub fn save_alerts(config: &AlertConfig) -> Result<()> {
    write_private(&alerts_path(), &toml::to_string(config)?)
}

#[derive(Default, Deserialize)]
struct GlobalConfig {
    #[serde(default)]
    retention: Retention,
}

/// Run-history retention, from `config.toml`'s `[retention]` table.
#[derive(Debug, Deserialize)]
#[serde(default)]
pub struct Retention {
    pub max_runs_per_job: usize,
    pub max_age_days: u32,
}

impl Default for Retention {
    fn default() -> Self {
        Self {
            max_runs_per_job: 100,
            max_age_days: 30,
        }
    }
}

pub fn load_retention() -> Result<Retention> {
    Ok(load_toml_or_default::<GlobalConfig>(&config_dir().join("config.toml"))?.retention)
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    fn parse(toml: &str) -> Result<Job, toml::de::Error> {
        toml::from_str::<JobFile>(toml).map(|f| f.job)
    }

    const MINIMAL: &str =
        "[job]\nid = \"abc12345\"\ncommand = \"echo hi\"\nschedule = \"* * * * *\"\n";

    #[test]
    fn defaults() {
        let job = parse(MINIMAL).unwrap();
        assert!(job.enabled);
        assert!(!job.once);
        assert!(job.name.is_none() && job.alert.is_none() && job.env.is_none());
        assert!(
            parse("[job]\ncommand = \"x\"\nschedule = \"x\"\n").is_err(),
            "id is required"
        );

        let alert = parse(&format!("{MINIMAL}[job.alert]\n"))
            .unwrap()
            .alert
            .unwrap();
        assert!(alert.on_failure && !alert.on_success && alert.on_silence.is_none());
    }

    #[test]
    fn roundtrip_preserves_fields() {
        let mut job = parse(MINIMAL).unwrap();
        job.name = Some("n".into());
        job.once = true;
        job.timeout = Some("5m".into());
        job.env = Some(HashMap::from([("K".into(), "V".into())]));
        let back = parse(&toml::to_string(&JobFileRef { job: &job }).unwrap()).unwrap();
        assert_eq!(back.name.as_deref(), Some("n"));
        assert!(back.once);
        assert_eq!(back.timeout.as_deref(), Some("5m"));
        assert_eq!(back.env.unwrap()["K"], "V");
    }

    #[test]
    fn durations() {
        for s in ["30", "30s", "5m", "1h", "0", "0s"] {
            assert!(parse_secs(s).is_some(), "{s} should be valid");
        }
        for s in ["", "abc", "1x", "5 m", "1H", "1.5h", "-1s", "h"] {
            assert!(parse_secs(s).is_none(), "{s} should be invalid");
        }
        assert_eq!(parse_duration("90"), Some(Duration::from_secs(90)));
        assert_eq!(parse_duration("5m"), Some(Duration::from_mins(5)));
        assert_eq!(parse_duration("2h"), Some(Duration::from_hours(2)));
        assert_eq!(parse_duration("0m"), None);

        assert!(parse(&format!("{MINIMAL}timeout = \"bad\"\n")).is_err());
        assert!(parse(&format!("{MINIMAL}[job.alert]\non_silence = \"2d\"\n")).is_err());
        assert!(parse(&format!("{MINIMAL}[job.alert]\non_silence = \"1h\"\n")).is_ok());
    }

    #[test]
    fn job_names() {
        for ok in ["backup", "my-job", "test_123", &"a".repeat(64)] {
            assert!(validate_job_name(ok).is_ok(), "{ok}");
        }
        for bad in [
            "",
            "..",
            "../etc/passwd",
            "a/b",
            "my job",
            "my.job",
            "a@b",
            &"a".repeat(65),
        ] {
            assert!(validate_job_name(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn short_ids_are_8_hex_chars() {
        let id = generate_short_id();
        assert_eq!(id.len(), 8);
        assert!(id.chars().all(|c| c.is_ascii_hexdigit()));
    }

    #[test]
    fn alert_config_format() {
        let toml = r#"
[[provider]]
type = "telegram"
token = "t"
chat_id = "c"

[[provider]]
type = "slack"
webhook_url = "s"

[[provider]]
type = "webhook"
url = "w"
"#;
        let cfg: AlertConfig = toml::from_str(toml).unwrap();
        let kinds: Vec<_> = cfg.provider.iter().map(AlertProvider::kind).collect();
        assert_eq!(kinds, ["Telegram", "Slack", "Webhook"]);
        let back: AlertConfig = toml::from_str(&toml::to_string(&cfg).unwrap()).unwrap();
        assert_eq!(back.provider.len(), 3);
    }

    #[test]
    fn retention_defaults_and_partial_override() {
        let r: GlobalConfig = toml::from_str("[retention]\nmax_age_days = 7\n").unwrap();
        assert_eq!(r.retention.max_age_days, 7);
        assert_eq!(r.retention.max_runs_per_job, 100);
    }
}
