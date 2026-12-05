//! Parse the user's crontab for `kron import`.

use anyhow::{Context, Result, bail};

#[derive(Debug, Clone)]
pub struct CrontabEntry {
    pub schedule: String,
    pub command: String,
    pub comment: Option<String>,
}

fn expand_special(keyword: &str) -> Option<&'static str> {
    match keyword {
        "@yearly" | "@annually" => Some("0 0 1 1 *"),
        "@monthly" => Some("0 0 1 * *"),
        "@weekly" => Some("0 0 * * 0"),
        "@daily" | "@midnight" => Some("0 0 * * *"),
        "@hourly" => Some("0 * * * *"),
        _ => None,
    }
}

/// Parse crontab text. Skips blanks, comments, `KEY=value` lines, and `@reboot`
/// (no periodic equivalent).
pub fn parse_crontab(contents: &str) -> Vec<CrontabEntry> {
    contents.lines().filter_map(parse_line).collect()
}

fn parse_line(line: &str) -> Option<CrontabEntry> {
    let line = line.trim();
    let first = line.split_whitespace().next()?;
    if first.starts_with('#') || first.contains('=') {
        return None;
    }
    let (schedule, rest) = if first.starts_with('@') {
        (expand_special(first)?.to_string(), &line[first.len()..])
    } else {
        split_cron_fields(line)?
    };
    let (command, comment) = split_inline_comment(rest.trim());
    (!command.is_empty()).then_some(CrontabEntry {
        schedule,
        command,
        comment,
    })
}

/// Split off the 5 schedule fields (any whitespace between them); the command
/// remainder is kept verbatim.
fn split_cron_fields(line: &str) -> Option<(String, &str)> {
    let mut rest = line;
    let mut fields = Vec::with_capacity(5);
    for _ in 0..5 {
        let end = rest.find(char::is_whitespace)?;
        fields.push(&rest[..end]);
        rest = rest[end..].trim_start();
    }
    (!rest.is_empty()).then(|| (fields.join(" "), rest))
}

/// Split on the first ` #` outside quotes into (command, comment).
fn split_inline_comment(s: &str) -> (String, Option<String>) {
    let (mut single, mut double) = (false, false);
    let bytes = s.as_bytes();
    for (i, &b) in bytes.iter().enumerate() {
        match b {
            b'\'' if !double => single = !single,
            b'"' if !single => double = !double,
            b'#' if !single && !double && i > 0 && matches!(bytes[i - 1], b' ' | b'\t') => {
                let comment = s[i + 1..].trim();
                return (
                    s[..i].trim().into(),
                    (!comment.is_empty()).then(|| comment.into()),
                );
            }
            _ => {}
        }
    }
    (s.trim().into(), None)
}

/// `crontab -l` for the current user; empty if they have none.
pub fn read_system_crontab() -> Result<String> {
    let output = std::process::Command::new("crontab")
        .arg("-l")
        .output()
        .context("failed to run 'crontab -l'")?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        if stderr.contains("no crontab for") {
            return Ok(String::new());
        }
        bail!("crontab -l failed: {stderr}");
    }
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn one(line: &str) -> CrontabEntry {
        let mut entries = parse_crontab(line);
        assert_eq!(entries.len(), 1, "{line}");
        entries.remove(0)
    }

    #[test]
    fn standard_entries() {
        let e = one("0 2 * * * /usr/bin/backup.sh");
        assert_eq!(
            (e.schedule.as_str(), e.command.as_str()),
            ("0 2 * * *", "/usr/bin/backup.sh")
        );
        assert!(e.comment.is_none());

        let e = one("0  2 *\t* *   /usr/bin/backup.sh --flag");
        assert_eq!(
            (e.schedule.as_str(), e.command.as_str()),
            ("0 2 * * *", "/usr/bin/backup.sh --flag")
        );

        assert_eq!(
            parse_crontab("0 2 * * * a\n*/5 * * * * b\n30 8 * * 1-5 c\n").len(),
            3
        );
    }

    #[test]
    fn skips_non_entries() {
        let input =
            "# comment\n\nSHELL=/bin/bash\nPATH=/usr/bin\nMAILTO=a@b.c\n@reboot /x\n0 2 * * *\n";
        assert!(parse_crontab(input).is_empty());
    }

    #[test]
    fn special_shortcuts() {
        let input =
            "@hourly a\n@daily b\n@weekly c\n@monthly d\n@yearly e\n@annually f\n@midnight g\n";
        let schedules: Vec<_> = parse_crontab(input)
            .into_iter()
            .map(|e| e.schedule)
            .collect();
        assert_eq!(
            schedules,
            [
                "0 * * * *",
                "0 0 * * *",
                "0 0 * * 0",
                "0 0 1 * *",
                "0 0 1 1 *",
                "0 0 1 1 *",
                "0 0 * * *"
            ]
        );
    }

    #[test]
    fn inline_comments() {
        let e = one("0 2 * * * /usr/bin/backup.sh # nightly backup");
        assert_eq!(e.command, "/usr/bin/backup.sh");
        assert_eq!(e.comment.as_deref(), Some("nightly backup"));

        assert_eq!(
            one(r#"0 * * * * echo "color=#ff0000""#).command,
            r#"echo "color=#ff0000""#
        );
        assert_eq!(one("0 * * * * echo 'a # b'").command, "echo 'a # b'");
        assert_eq!(one("0 * * * * curl x#anchor").command, "curl x#anchor");
    }
}
