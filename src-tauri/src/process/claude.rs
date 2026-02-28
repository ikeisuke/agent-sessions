use log::{debug, trace, warn};
use serde::{Deserialize, Serialize};
use sysinfo::{ProcessRefreshKind, RefreshKind, System};
use std::path::PathBuf;
use std::sync::Mutex;

/// Represents a running Claude Code process
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ClaudeProcess {
    pub pid: u32,
    pub cwd: Option<PathBuf>,
    pub cpu_usage: f32,
    pub memory: u64,
    pub is_stopped: bool,
}

// Reuse System instance to avoid expensive re-initialization
static SYSTEM: Mutex<Option<System>> = Mutex::new(None);

/// Query stopped/suspended state for multiple PIDs in a single `ps` call.
/// Returns a set of PIDs that are in stopped state (e.g., via Ctrl+Z).
/// sysinfo's process.status() is not updated on refresh, so we query `ps` directly.
fn get_stopped_pids(pids: &[u32]) -> std::collections::HashSet<u32> {
    use std::process::Command;
    if pids.is_empty() {
        return std::collections::HashSet::new();
    }
    let pid_args: Vec<String> = pids.iter().map(|p| p.to_string()).collect();
    let output = match Command::new("ps")
        .args(["-o", "pid=,stat=", "-p", &pid_args.join(",")])
        .output()
    {
        Ok(o) if o.status.success() => o,
        _ => return std::collections::HashSet::new(),
    };
    String::from_utf8_lossy(&output.stdout)
        .lines()
        .filter_map(|line| {
            let parts: Vec<&str> = line.split_whitespace().collect();
            match parts.as_slice() {
                [pid_str, stat] if stat.starts_with('T') => pid_str.parse().ok(),
                _ => None,
            }
        })
        .collect()
}

/// Check if a process is orphaned by examining its parent chain.
/// A process is considered orphaned if its parent shell has been reparented
/// to launchd/init (PID 1), indicating the original terminal was closed.
///
/// Parent chain for healthy sessions: claude → shell → terminal_emulator
/// Parent chain for orphaned sessions: claude → shell (PPID=1) → launchd
pub fn is_orphaned_process(system: &System, process: &sysinfo::Process) -> bool {
    let parent_pid = match process.parent() {
        Some(pid) => pid,
        None => return true, // No parent at all - definitely orphaned
    };

    // If parent is PID 1 directly, process is orphaned
    if parent_pid.as_u32() == 1 {
        return true;
    }

    // Check grandparent - if parent's parent is PID 1, terminal was closed
    // and the parent shell was reparented to launchd/init
    if let Some(parent_process) = system.process(parent_pid) {
        if let Some(grandparent_pid) = parent_process.parent() {
            if grandparent_pid.as_u32() == 1 {
                return true;
            }
        }
    } else {
        // Parent process doesn't exist in the system - orphaned
        return true;
    }

    false
}

/// Find all running Claude Code processes on the system
/// Filters out sub-agent processes (whose parent is also a Claude process)
/// and orphaned processes (whose terminal has been closed)
pub fn find_claude_processes() -> Vec<ClaudeProcess> {
    use std::collections::HashSet;
    use sysinfo::Pid;

    debug!("=== Starting process discovery ===");

    let mut system_guard = SYSTEM.lock().unwrap();

    // Initialize system if not already done
    let system = system_guard.get_or_insert_with(|| {
        debug!("Initializing new System instance");
        System::new_with_specifics(
            RefreshKind::new().with_processes(
                ProcessRefreshKind::new()
                    .with_cmd(sysinfo::UpdateKind::Always)
                    .with_cwd(sysinfo::UpdateKind::Always)
                    .with_cpu()
                    .with_memory()
            )
        )
    });

    // Refresh process list with full details for new processes
    system.refresh_processes_specifics(
        sysinfo::ProcessesToUpdate::All,
        ProcessRefreshKind::new()
            .with_cmd(sysinfo::UpdateKind::Always)
            .with_cwd(sysinfo::UpdateKind::Always)
            .with_cpu()
            .with_memory()
    );

    let total_processes = system.processes().len();
    trace!("Total system processes: {}", total_processes);

    // First pass: collect all Claude process PIDs
    let mut claude_pids: HashSet<Pid> = HashSet::new();
    for (pid, process) in system.processes() {
        let cmd = process.cmd();
        let is_claude = if let Some(first_arg) = cmd.first() {
            let first_arg_str = first_arg.to_string_lossy().to_lowercase();
            first_arg_str == "claude" || first_arg_str.ends_with("/claude")
        } else {
            false
        };
        if is_claude {
            claude_pids.insert(*pid);
        }
    }

    // Query stopped state for all Claude PIDs in a single ps call
    let claude_pid_list: Vec<u32> = claude_pids.iter().map(|p| p.as_u32()).collect();
    let stopped_pids = get_stopped_pids(&claude_pid_list);

    let mut processes = Vec::new();

    // Second pass: collect Claude processes, excluding sub-agents and orphans
    for (pid, process) in system.processes() {
        let cmd = process.cmd();
        let process_name = process.name().to_string_lossy();

        let is_claude = if let Some(first_arg) = cmd.first() {
            let first_arg_str = first_arg.to_string_lossy().to_lowercase();
            first_arg_str == "claude" || first_arg_str.ends_with("/claude")
        } else {
            false
        };

        // Exclude our own app
        let is_our_app = process_name.contains("claude-sessions")
            || process_name.contains("tauri-temp")
            || process_name.contains("agent-sessions");

        if is_claude {
            let cwd = process.cwd().map(|p| p.to_path_buf());

            if is_our_app {
                trace!("Skipping our own app: pid={}, name={}", pid.as_u32(), process_name);
                continue;
            }

            // Check if parent is also a Claude process (indicates sub-agent)
            if let Some(parent_pid) = process.parent() {
                if claude_pids.contains(&parent_pid) {
                    debug!(
                        "Skipping sub-agent process: pid={}, parent_pid={}, cwd={:?}",
                        pid.as_u32(),
                        parent_pid.as_u32(),
                        cwd
                    );
                    continue;
                }

                // Check if parent is Zed's external agent (claude-code-acp)
                // These are auto-spawned by Zed and not user-initiated terminal sessions
                if let Some(parent_process) = system.process(parent_pid) {
                    let parent_cmd: String = parent_process.cmd()
                        .iter()
                        .map(|s| s.to_string_lossy())
                        .collect::<Vec<_>>()
                        .join(" ");
                    if parent_cmd.contains("claude-code-acp") {
                        debug!(
                            "Skipping Zed external agent: pid={}, parent_pid={}, cwd={:?}",
                            pid.as_u32(),
                            parent_pid.as_u32(),
                            cwd
                        );
                        continue;
                    }
                }
            }

            // Check if process is orphaned (terminal was closed)
            if is_orphaned_process(system, process) {
                warn!(
                    "Skipping orphaned process: pid={}, cwd={:?}, cpu={:.1}% (parent shell reparented to launchd)",
                    pid.as_u32(),
                    cwd,
                    process.cpu_usage()
                );
                continue;
            }

            // Check if process is stopped/suspended (e.g., via Ctrl+Z)
            let is_stopped = stopped_pids.contains(&pid.as_u32());
            if is_stopped {
                debug!(
                    "Found stopped/suspended process: pid={}, cwd={:?} (likely Ctrl+Z'd)",
                    pid.as_u32(),
                    cwd,
                );
            } else {
                debug!(
                    "Found Claude process: pid={}, cwd={:?}, cpu={:.1}%, mem={}MB",
                    pid.as_u32(),
                    cwd,
                    process.cpu_usage(),
                    process.memory() / 1024 / 1024
                );
            }

            processes.push(ClaudeProcess {
                pid: pid.as_u32(),
                cwd,
                cpu_usage: process.cpu_usage(),
                memory: process.memory(),
                is_stopped,
            });
        }
    }

    let stopped_count = processes.iter().filter(|p| p.is_stopped).count();
    debug!(
        "Process discovery complete: found {} Claude processes ({} active, {} stopped, excluding sub-agents and orphans)",
        processes.len(), processes.len() - stopped_count, stopped_count
    );
    processes
}
