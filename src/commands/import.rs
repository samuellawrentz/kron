//! `import`: convert crontab entries into kron jobs.

use std::io::{self, BufRead, Write};

use anyhow::{Context, Result, bail};

use super::truncate_display;
use crate::config::{self, Job, generate_short_id};
use crate::crontab::{self, CrontabEntry};

/// Parse "1,3,5", "1-3", "all", or a mix like "1,3-5" into sorted 0-based indices.
fn parse_selection(input: &str, max: usize) -> Result<Vec<usize>> {
    let input = input.trim().to_lowercase();
    if input == "all" || input == "a" {
        return Ok((0..max).collect());
    }
    let num = |s: &str| -> Result<usize> {
        let n: usize = s
            .trim()
            .parse()
            .with_context(|| format!("invalid number: {s}"))?;
        if n == 0 || n > max {
            bail!("selection out of range (1-{max}): {n}");
        }
        Ok(n - 1)
    };
    let mut selected = Vec::new();
    for part in input.split(',').map(str::trim).filter(|p| !p.is_empty()) {
        match part.split_once('-') {
            Some((a, b)) => {
                let (a, b) = (num(a)?, num(b)?);
                selected.extend(a.min(b)..=a.max(b));
            }
            None => selected.push(num(part)?),
        }
    }
    selected.sort_unstable();
    selected.dedup();
    Ok(selected)
}

/// Job name from the inline comment if there is one, else the command's basename.
fn derive_name(entry: &CrontabEntry) -> Option<String> {
    let sanitize = |s: &str| -> Option<String> {
        let clean: String = s
            .chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                    c
                } else {
                    '-'
                }
            })
            .collect();
        let clean = clean.trim_matches('-');
        (!clean.is_empty() && clean.len() <= 64).then(|| clean.to_string())
    };
    entry.comment.as_deref().and_then(sanitize).or_else(|| {
        let first = entry.command.split_whitespace().next()?;
        sanitize(std::path::Path::new(first).file_stem()?.to_str()?)
    })
}

fn make_unique_name(base: &str, existing: &[String]) -> String {
    if !existing.iter().any(|n| n == base) {
        return base.to_string();
    }
    (2..=existing.len() + 1)
        .map(|i| format!("{base}-{i}"))
        .find(|c| !existing.contains(c))
        .unwrap_or_else(|| format!("{base}-{}", existing.len() + 2))
}

pub fn execute(all: bool) -> Result<()> {
    let raw = crontab::read_system_crontab().context("failed to read system crontab")?;
    if raw.is_empty() {
        println!("No crontab found for current user.");
        return Ok(());
    }
    let entries = crontab::parse_crontab(&raw);
    if entries.is_empty() {
        println!("No importable entries found in crontab.");
        println!("(Comments, environment variables, and @reboot entries are skipped.)");
        return Ok(());
    }

    println!("Found {} crontab entries:\n", entries.len());
    println!("  #  Schedule             Command");
    println!("  ── ──────────────────── ──────────────────────────────────");
    for (i, e) in entries.iter().enumerate() {
        let comment = e
            .comment
            .as_ref()
            .map_or(String::new(), |c| format!("  # {c}"));
        println!(
            "  {:<2} {:<20} {}{comment}",
            i + 1,
            truncate_display(&e.schedule, 20),
            truncate_display(&e.command, 50)
        );
    }
    println!();

    let selected = if all {
        (0..entries.len()).collect()
    } else {
        print!("Select entries to import (e.g. 1,3-5 or 'all'): ");
        io::stdout().flush()?;
        let mut input = String::new();
        io::stdin()
            .lock()
            .read_line(&mut input)
            .context("failed to read selection")?;
        if input.trim().is_empty() {
            println!("No selection made. Aborting import.");
            return Ok(());
        }
        parse_selection(&input, entries.len())?
    };

    let mut names: Vec<String> = config::load_all_jobs()
        .unwrap_or_default()
        .into_iter()
        .filter_map(|j| j.name)
        .collect();
    for &i in &selected {
        let entry = &entries[i];
        let name = derive_name(entry).map(|n| {
            let unique = make_unique_name(&n, &names);
            names.push(unique.clone());
            unique
        });
        let job = Job {
            id: generate_short_id(),
            name,
            command: entry.command.clone(),
            schedule: entry.schedule.clone(),
            working_dir: None,
            enabled: true,
            timeout: None,
            env: None,
            alert: None,
            once: false,
        };
        let path = config::save_job(&job)
            .with_context(|| format!("failed to save job for: {}", entry.command))?;
        println!(
            "  Imported: {} ({}) -> {}",
            job.label(),
            entry.schedule,
            path.display()
        );
    }
    println!(
        "\nImported {} job(s). Run 'kron list' to see them.",
        selected.len()
    );
    Ok(())
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn selections() {
        assert_eq!(parse_selection("3", 5).unwrap(), [2]);
        assert_eq!(parse_selection("1,3,5", 5).unwrap(), [0, 2, 4]);
        assert_eq!(parse_selection("2-4", 5).unwrap(), [1, 2, 3]);
        assert_eq!(parse_selection("4-2", 5).unwrap(), [1, 2, 3]);
        assert_eq!(parse_selection("1, 3-5", 5).unwrap(), [0, 2, 3, 4]);
        assert_eq!(parse_selection("1,1,2", 3).unwrap(), [0, 1]);
        assert_eq!(parse_selection("ALL", 3).unwrap(), [0, 1, 2]);
        assert_eq!(parse_selection("a", 2).unwrap(), [0, 1]);
        for bad in ["0", "4", "x", "1-9"] {
            assert!(parse_selection(bad, 3).is_err(), "{bad}");
        }
    }

    #[test]
    fn names() {
        let entry = |cmd: &str, comment: Option<&str>| CrontabEntry {
            schedule: "0 2 * * *".into(),
            command: cmd.into(),
            comment: comment.map(Into::into),
        };
        assert_eq!(
            derive_name(&entry("/usr/bin/backup.sh", Some("nightly backup"))).as_deref(),
            Some("nightly-backup")
        );
        assert_eq!(
            derive_name(&entry("/usr/bin/backup.sh --x", None)).as_deref(),
            Some("backup")
        );
        assert_eq!(
            derive_name(&entry("/usr/bin/backup.sh", Some("!!!"))).as_deref(),
            Some("backup")
        );

        let existing = vec!["backup".to_string(), "backup-2".to_string()];
        assert_eq!(make_unique_name("backup", &existing), "backup-3");
        assert_eq!(make_unique_name("report", &existing), "report");
    }
}
