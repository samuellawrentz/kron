pub mod alert;
pub mod daemon;
pub mod import;
pub mod jobs;
pub mod view;

/// Truncate to `max` chars, appending `…` if anything was cut.
pub fn truncate_display(s: &str, max: usize) -> String {
    match s.char_indices().nth(max) {
        None => s.to_string(),
        Some((idx, _)) => format!("{}…", &s[..idx]),
    }
}

/// Print `daemon notified` if a running daemon was told to reload.
pub fn notify_daemon() {
    if daemon::signal_reload() {
        println!("  Daemon notified (config reloaded)");
    }
}
