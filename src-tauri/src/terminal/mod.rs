mod applescript;
mod iterm;
mod terminal_app;
mod tmux;

use applescript::execute_applescript;

/// Read terminal content for a Claude process by PID.
/// Tries tmux, iTerm2, and Terminal.app in order.
/// Returns None if the terminal content cannot be read.
pub fn read_terminal_content_for_pid(pid: u32) -> Option<String> {
    let ttys = get_tty_chain_for_pid(pid);

    for tty in &ttys {
        if let Some(content) = tmux::read_tmux_content_by_tty(tty) {
            return Some(content);
        }
        if let Some(content) = iterm::read_iterm_content_by_tty(tty) {
            return Some(content);
        }
        if let Some(content) = terminal_app::read_terminal_app_content_by_tty(tty) {
            return Some(content);
        }
    }

    None
}

/// Focus the terminal containing the Claude process with the given PID
pub fn focus_terminal_for_pid(pid: u32) -> Result<(), String> {
    // Collect TTYs: the process's own TTY plus any ancestor TTYs that differ
    // (handles PTY wrappers like kiro-cli-term that create new PTYs)
    let ttys = get_tty_chain_for_pid(pid);

    if ttys.is_empty() {
        return Err("Process has no TTY".to_string());
    }

    for tty in &ttys {
        if tmux::focus_tmux_pane_by_tty(tty).is_ok() {
            return Ok(());
        }
        if iterm::focus_iterm_by_tty(tty).is_ok() {
            return Ok(());
        }
        if terminal_app::focus_terminal_app_by_tty(tty).is_ok() {
            return Ok(());
        }
    }

    Err("Could not find terminal session for any TTY in process chain".to_string())
}

/// Fallback: focus terminal by matching path in session name
pub fn focus_terminal_by_path(path: &str) -> Result<(), String> {
    // Fallback: focus by matching session name (which often contains the path) in iTerm2
    let script = format!(r#"
        tell application "System Events"
            if exists process "iTerm2" then
                tell application "iTerm2"
                    activate
                    repeat with w in windows
                        repeat with t in tabs of w
                            repeat with s in sessions of t
                                if name of s contains "{}" then
                                    select s
                                    select t
                                    set index of w to 1
                                    return "found"
                                end if
                            end repeat
                        end repeat
                    end repeat
                end tell
            end if
        end tell
        return "not found"
    "#, path.split('/').last().unwrap_or(path));

    execute_applescript(&script)
}

/// Get the TTY device for a given PID using ps command
fn get_tty_for_pid(pid: u32) -> Option<String> {
    use std::process::Command;

    let output = Command::new("ps")
        .args(["-p", &pid.to_string(), "-o", "tty="])
        .output()
        .ok()?;

    if output.status.success() {
        let tty = String::from_utf8_lossy(&output.stdout).trim().to_string();
        if tty.is_empty() || tty == "??" {
            None
        } else {
            Some(tty)
        }
    } else {
        None
    }
}

/// Get the parent PID for a given PID
fn get_ppid(pid: u32) -> Option<u32> {
    use std::process::Command;

    let output = Command::new("ps")
        .args(["-p", &pid.to_string(), "-o", "ppid="])
        .output()
        .ok()?;

    if output.status.success() {
        String::from_utf8_lossy(&output.stdout)
            .trim()
            .parse::<u32>()
            .ok()
            .filter(|&p| p > 1)
    } else {
        None
    }
}

/// Walk up the parent chain and collect unique TTYs.
/// When a PTY wrapper (e.g., kiro-cli-term) creates a new PTY,
/// the process TTY differs from the terminal emulator's TTY.
/// By collecting ancestor TTYs we can find the real terminal session.
fn get_tty_chain_for_pid(pid: u32) -> Vec<String> {
    use std::collections::HashSet;

    let mut ttys = Vec::new();
    let mut visited = HashSet::new();
    let mut current_pid = pid;

    while visited.insert(current_pid) {
        if let Some(tty) = get_tty_for_pid(current_pid) {
            if !ttys.contains(&tty) {
                ttys.push(tty);
            }
        }
        match get_ppid(current_pid) {
            Some(ppid) => current_pid = ppid,
            None => break,
        }
    }

    ttys
}
