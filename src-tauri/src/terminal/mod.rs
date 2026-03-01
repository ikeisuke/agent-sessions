mod applescript;
mod iterm;
mod terminal_app;
mod tmux;

use applescript::execute_applescript;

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

/// Get TTY and parent PID for a given PID in a single ps call.
/// Returns None if the process does not exist or ps fails.
fn get_tty_and_ppid(pid: u32) -> Option<(Option<String>, Option<u32>)> {
    use std::process::Command;

    let output = Command::new("ps")
        .args(["-p", &pid.to_string(), "-o", "tty=,ppid="])
        .output()
        .ok()?;

    if !output.status.success() {
        return None;
    }

    let text = String::from_utf8_lossy(&output.stdout).trim().to_string();
    let parts: Vec<&str> = text.split_whitespace().collect();

    let tty = parts.first()
        .filter(|t| !t.is_empty() && **t != "??")
        .map(|t| t.to_string());

    let ppid = parts.get(1)
        .and_then(|p| p.parse::<u32>().ok())
        .filter(|&p| p > 1);

    Some((tty, ppid))
}

/// Walk up the parent chain and collect unique TTYs.
/// When a PTY wrapper (e.g., kiro-cli-term, figterm) creates a new PTY,
/// the process TTY differs from the terminal emulator's TTY.
/// By collecting ancestor TTYs we can find the real terminal session.
fn get_tty_chain_for_pid(pid: u32) -> Vec<String> {
    use std::collections::HashSet;
    use log::debug;

    let mut ttys = Vec::new();
    let mut visited = HashSet::new();
    let mut current_pid = pid;

    while visited.insert(current_pid) {
        match get_tty_and_ppid(current_pid) {
            Some((tty, ppid)) => {
                if let Some(t) = tty {
                    if !ttys.contains(&t) {
                        ttys.push(t);
                    }
                }
                match ppid {
                    Some(p) => current_pid = p,
                    None => break,
                }
            }
            None => {
                debug!("ps lookup failed for pid={}, stopping chain walk", current_pid);
                break;
            }
        }
    }

    ttys
}
