use super::model::SessionStatus;

/// Check if message content contains a tool_use block
pub fn has_tool_use(content: &serde_json::Value) -> bool {
    if let serde_json::Value::Array(arr) = content {
        arr.iter().any(|item| {
            item.get("type")
                .and_then(|t| t.as_str())
                .map(|t| t == "tool_use")
                .unwrap_or(false)
        })
    } else {
        false
    }
}

/// Check if the only tool_use in content is a user-input tool (e.g., AskUserQuestion).
/// These tools block on user input and should be treated as Waiting, not Processing.
pub fn is_waiting_for_user_input(content: &serde_json::Value) -> bool {
    let user_input_tools = ["AskUserQuestion"];

    if let serde_json::Value::Array(arr) = content {
        let tool_uses: Vec<&str> = arr.iter()
            .filter(|item| {
                item.get("type")
                    .and_then(|t| t.as_str())
                    .map(|t| t == "tool_use")
                    .unwrap_or(false)
            })
            .filter_map(|item| item.get("name").and_then(|n| n.as_str()))
            .collect();

        !tool_uses.is_empty() && tool_uses.iter().all(|name| user_input_tools.contains(name))
    } else {
        false
    }
}

/// Check if message content contains a tool_result block
pub fn has_tool_result(content: &serde_json::Value) -> bool {
    if let serde_json::Value::Array(arr) = content {
        arr.iter().any(|item| {
            item.get("type")
                .and_then(|t| t.as_str())
                .map(|t| t == "tool_result")
                .unwrap_or(false)
        })
    } else {
        false
    }
}

/// Extract text content from a message content value
fn extract_text_content(content: &serde_json::Value) -> &str {
    match content {
        serde_json::Value::String(s) => s.as_str(),
        serde_json::Value::Array(arr) => {
            // Find first text block
            arr.iter().find_map(|v| {
                v.get("text").and_then(|t| t.as_str())
            }).unwrap_or("")
        }
        _ => "",
    }
}

/// Check if message content indicates an interrupted request (user pressed Escape)
pub fn is_interrupted_request(content: &serde_json::Value) -> bool {
    let text = extract_text_content(content);
    text.contains("[Request interrupted by user]")
}

/// Check if message content is a local slash command that doesn't trigger Claude response
/// These commands are handled locally by Claude Code and don't require thinking
pub fn is_local_slash_command(content: &serde_json::Value) -> bool {
    let text = extract_text_content(content);
    let trimmed = text.trim();

    // Local commands that don't trigger Claude to think
    // These are handled by the CLI itself
    let local_commands = [
        "/clear",
        "/compact",
        "/help",
        "/config",
        "/cost",
        "/doctor",
        "/init",
        "/login",
        "/logout",
        "/memory",
        "/model",
        "/permissions",
        "/pr-comments",
        "/review",
        "/status",
        "/terminal-setup",
        "/vim",
    ];

    // Match the command itself or command with arguments
    if local_commands.iter().any(|cmd| {
        trimmed == *cmd || trimmed.starts_with(&format!("{} ", cmd))
    }) {
        return true;
    }

    // Also match local command output/results wrapped in XML tags
    // Claude Code writes these as user messages after executing local commands
    trimmed.contains("<local-command-stdout>") || trimmed.contains("<local-command-stderr>")
        || trimmed.contains("<local-command-caveat>")
        || trimmed.contains("<bash-stdout>") || trimmed.contains("<bash-stderr>")
        || trimmed.contains("<bash-input>")
}

/// Detect session status from Claude Code's terminal spinner line.
/// The spinner appears near the bottom of the terminal during active operations:
///   "✢ Compacting conversation… (8s · ↑ 0 tokens)"
///   "✳ Levitating… (4m 3s · ↓ 10.6k tokens · thinking)"
///   "· 設計レビュー中… (15m 39s · ↓ 27.7k tokens · thought for 13s)"
/// Returns Some(status) if a spinner is found, None if no spinner (session is idle).
pub fn detect_status_from_terminal_content(content: &str) -> Option<SessionStatus> {
    for line in content.lines().rev().take(10) {
        let trimmed = line.trim();
        let first_char = match trimmed.chars().next() {
            Some(c) if !c.is_ascii() => c,
            _ => continue,
        };
        // Spinner lines contain token counts inside parentheses, e.g. "(4m 3s · ↓ 10.6k tokens)"
        // The status bar also shows "tokens" but without parentheses wrapping
        if !(trimmed.contains("tokens)") || trimmed.contains("tokens ·")) {
            continue;
        }
        // Now determine which status based on spinner content
        if trimmed.contains("Compacting conversation") {
            return Some(SessionStatus::Compacting);
        }
        if trimmed.contains("thinking)") {
            return Some(SessionStatus::Thinking);
        }
        if trimmed.contains("thought for") {
            return Some(SessionStatus::Processing);
        }
        // Fallback: spinner with tokens but no specific marker
        return Some(SessionStatus::Processing);
    }
    None
}

/// Returns sort priority for status (lower = higher priority in list)
/// Active sessions (thinking/processing) appear first, then waiting, then idle
pub fn status_sort_priority(status: &SessionStatus) -> u8 {
    match status {
        SessionStatus::Thinking => 0,    // Active - Claude is working - show first
        SessionStatus::Processing => 0,  // Active - tool is running - show first
        SessionStatus::Compacting => 0,  // Active - compressing context - show first
        SessionStatus::Waiting => 1,     // Needs attention - show second
        SessionStatus::Idle => 2,        // Inactive - show last
    }
}

/// Determine session status based on the last message in the conversation
///
/// Status is determined from message content and file activity:
/// - assistant with tool_use + file active -> Processing (tool is executing)
/// - assistant with tool_use + file quiet -> Waiting (likely permission prompt)
/// - assistant with user-input tool -> Waiting (e.g., AskUserQuestion)
/// - assistant text-only -> Waiting (Claude finished, waiting for user input)
/// - user message -> Thinking (Claude is generating a response)
/// - user with tool_result -> Thinking (Claude is processing tool output)
/// - local slash command or interrupted -> Waiting (no Claude response expected)
pub fn determine_status(
    last_msg_type: Option<&str>,
    has_tool_use: bool,
    _has_tool_result: bool,
    is_local_command: bool,
    is_interrupted: bool,
    is_user_input_tool: bool,
    file_recently_modified: bool,
) -> SessionStatus {
    match last_msg_type {
        Some("assistant") => {
            if has_tool_use && is_user_input_tool {
                // Tool like AskUserQuestion - waiting for user input
                SessionStatus::Waiting
            } else if has_tool_use && file_recently_modified {
                // Tool is actively executing - progress entries are being written
                SessionStatus::Processing
            } else if has_tool_use {
                // Tool_use with no recent file activity - likely waiting for permission prompt
                // Note: pre-compaction silence also lands here until compact_boundary is written
                SessionStatus::Waiting
            } else if file_recently_modified {
                // Text response but file is still being written to
                // (streaming, compacting, or about to send tool_use)
                SessionStatus::Processing
            } else {
                // Assistant sent a text response and file is quiet - waiting for user
                SessionStatus::Waiting
            }
        }
        Some("user") => {
            if is_local_command || is_interrupted {
                // Local slash commands and interrupted requests don't trigger Claude
                SessionStatus::Waiting
            } else {
                // User sent a message or tool result - Claude is working
                SessionStatus::Thinking
            }
        }
        _ => {
            // Couldn't determine message type (e.g., only progress entries in lookback)
            if file_recently_modified {
                SessionStatus::Processing
            } else {
                SessionStatus::Waiting
            }
        }
    }
}
