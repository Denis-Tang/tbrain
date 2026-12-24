//! Who wrote a message (docs/MEMORY_RULES.md §5). Claude Code submits some of its own notices
//! through the same hook as the user's prompts and its payload does not tell them apart, so the
//! fixed shape of the text decides. Only a message that is nothing but the notice counts: one
//! word added by the user makes it the user's.

/// Role of a stored block that sits in a user slot but was written by the host.
pub const NOTICE: &str = "notice";

pub fn is_host_notice(host: &str, text: &str) -> bool {
    if !host.eq_ignore_ascii_case("claude") {
        return false;
    }
    let mut rest = text.trim();
    if rest.starts_with("<task-notification>") {
        while let Some(body) = rest.strip_prefix("<task-notification>") {
            let Some((_, after)) = body.split_once("</task-notification>") else { return false };
            rest = after.trim_start();
        }
        return rest.is_empty();
    }
    rest == LIMIT_RESET
}

/// Sent by Claude Code itself when a usage limit resets. Compared whole: a wording not seen yet is
/// kept as the user's, which loses nothing.
const LIMIT_RESET: &str = "Your claude.ai usage limit has reset. Continue the task you were working on when the limit was reached; do not repeat work that is already complete.";

#[cfg(test)]
mod tests {
    use super::*;

    const NOTE: &str = "<task-notification>\n<task-id>b1</task-id>\n<status>completed</status>\n</task-notification>";

    #[test]
    fn only_whole_claude_notices_count() {
        assert!(is_host_notice("claude", NOTE));
        assert!(is_host_notice("Claude", &format!("\n{NOTE}\n{NOTE}\n")));
        assert!(!is_host_notice("claude", &format!("{NOTE}\n这个任务先停掉")));
        assert!(!is_host_notice("claude", &format!("看一下这个 {NOTE}")));
        assert!(!is_host_notice("claude", "<task-notification> 没有闭合"));
        assert!(is_host_notice("claude", LIMIT_RESET));
        assert!(!is_host_notice("claude", &format!("{} 另外先别动数据库", LIMIT_RESET)));
        assert!(!is_host_notice("pi", NOTE), "only Claude Code sends these");
        assert!(!is_host_notice("claude", "<pasted_content id=\"1\">以后都用中文</pasted_content>"));
    }
}
