//! The few things a tray menu cannot do itself: ask a question, show a notification, open a
//! terminal or a file. `osascript` on macOS, the usual freedesktop tools on Linux, so the
//! binary links against nothing more than the tray needs.
//!
//! Dialogs block, so callers run them off the event loop thread.

use std::process::{Command, Stdio};

/// `'it'\''s'`: safe to paste into `sh -c`.
pub fn sh_quote(s: &str) -> String {
    if !s.is_empty() && s.chars().all(|c| c.is_ascii_alphanumeric() || "-_./:=@%+,".contains(c)) {
        return s.to_string();
    }
    format!("'{}'", s.replace('\'', r"'\''"))
}

#[cfg(target_os = "macos")]
fn applescript_string(s: &str) -> String {
    format!("\"{}\"", s.replace('\\', "\\\\").replace('"', "\\\""))
}

#[cfg(target_os = "macos")]
fn osascript(script: &str) -> Option<String> {
    let out = Command::new("osascript").arg("-e").arg(script).stderr(Stdio::null()).output().ok()?;
    out.status.success().then(|| String::from_utf8_lossy(&out.stdout).trim_end_matches('\n').to_string())
}

pub fn notify(title: &str, body: &str) {
    #[cfg(target_os = "macos")]
    {
        let script = format!("display notification {} with title {}", applescript_string(body), applescript_string(title));
        let _ = Command::new("osascript").arg("-e").arg(script).spawn();
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = Command::new("notify-send").args(["-a", "Microduck", title, body]).spawn();
    }
}

/// A line of text from the user, `None` if they cancelled.
pub fn prompt(message: &str, default: &str, hidden: bool) -> Option<String> {
    #[cfg(target_os = "macos")]
    {
        let script = format!(
            "text returned of (display dialog {} default answer {} {} with title \"Microduck\")",
            applescript_string(message),
            applescript_string(default),
            if hidden { "with hidden answer" } else { "" }
        );
        osascript(&script)
    }
    #[cfg(not(target_os = "macos"))]
    {
        let mut cmd = Command::new("zenity");
        cmd.args(["--entry", "--title=Microduck", &format!("--text={message}"), &format!("--entry-text={default}")]);
        if hidden {
            cmd.arg("--hide-text");
        }
        let out = cmd.stderr(Stdio::null()).output().ok()?;
        out.status.success().then(|| String::from_utf8_lossy(&out.stdout).trim_end_matches('\n').to_string())
    }
}

/// Yes or no, with the yes button saying what it does.
pub fn confirm(message: &str, action: &str) -> bool {
    #[cfg(target_os = "macos")]
    {
        let script = format!(
            "display dialog {} buttons {{\"Cancel\", {}}} default button \"Cancel\" with icon caution with title \"Microduck\"",
            applescript_string(message),
            applescript_string(action)
        );
        osascript(&script).is_some()
    }
    #[cfg(not(target_os = "macos"))]
    {
        Command::new("zenity")
            .args(["--question", "--title=Microduck", &format!("--text={message}"), &format!("--ok-label={action}")])
            .stderr(Stdio::null())
            .status()
            .map(|s| s.success())
            .unwrap_or(false)
    }
}

/// A file or a URL, in whatever the desktop opens it with.
pub fn open(target: &str) {
    let opener = if cfg!(target_os = "macos") { "open" } else { "xdg-open" };
    let _ = Command::new(opener).arg(target).spawn();
}

/// A new terminal window running `script` and then left open, so its output can be read and
/// the user can keep typing.
pub fn terminal(script: &str) {
    #[cfg(target_os = "macos")]
    {
        let script = format!(
            "tell application \"Terminal\"\n  activate\n  do script {}\nend tell",
            applescript_string(script)
        );
        let _ = Command::new("osascript").arg("-e").arg(script).spawn();
    }
    #[cfg(not(target_os = "macos"))]
    {
        let keep_open = format!("{script}; exec \"${{SHELL:-sh}}\"");
        let mut candidates: Vec<String> = std::env::var("TERMINAL").into_iter().collect();
        candidates.extend(["x-terminal-emulator", "gnome-terminal", "konsole", "xfce4-terminal", "kitty", "alacritty", "xterm"].map(String::from));
        for term in candidates {
            let mut cmd = Command::new(&term);
            if term.ends_with("gnome-terminal") {
                cmd.args(["--", "sh", "-c", &keep_open]);
            } else {
                cmd.args(["-e", "sh", "-c", &keep_open]);
            }
            if cmd.spawn().is_ok() {
                return;
            }
        }
        notify("Microduck", "No terminal found. Set $TERMINAL.");
    }
}
