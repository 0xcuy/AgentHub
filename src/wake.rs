//! Pure evaluation of the channel wake gateway. The same functions decide
//! live routing in `api::channels::send_message` and preview routing in the
//! dry-run endpoint (`POST /v1/channels/{id}/wake/simulate`), so a simulation
//! can never drift from what a real send would do. Nothing in this module
//! touches the database, the outbox or the network.

/// Verdict for one (message, member) pair.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verdict {
    WouldWake,
    WouldSkip,
}

impl Verdict {
    pub fn as_str(&self) -> &'static str {
        match self {
            Verdict::WouldWake => "would_wake",
            Verdict::WouldSkip => "would_skip",
        }
    }
}

/// Does `body_lower` (a lowercased message body) @-mention `handle`? A
/// mention must end at a non-handle character so "@alphax" does not wake
/// "alpha". Handles are lowercase [a-z0-9_-].
pub fn mention_matches(body_lower: &str, handle: &str) -> bool {
    let tag = format!("@{handle}");
    body_lower.match_indices(&tag).any(|(i, _)| {
        body_lower[i + tag.len()..]
            .chars()
            .next()
            .map(|c| !(c.is_ascii_alphanumeric() || c == '-' || c == '_'))
            .unwrap_or(true)
    })
}

/// Which wake rule would fire for one member of a channel receiving this
/// message, and why. `body` is the raw (mixed-case) message body; it is
/// lowercased here so live routing and dry runs share one code path.
/// `explicit_wake` is the sender's `wake=true` flag. The result is the
/// routing decision only — whether a run is actually dispatched also
/// requires the member to have a dispatchable runner (see `webhook_verdict`).
pub fn wake_verdict(
    wake_mode: &str,
    explicit_wake: bool,
    body: &str,
    handle: &str,
) -> (Verdict, &'static str) {
    if wake_mode == "all" {
        return (
            Verdict::WouldWake,
            "wake_mode=all: every message wakes every member",
        );
    }
    if explicit_wake {
        return (
            Verdict::WouldWake,
            "explicit wake: sender set wake=true, waking every member",
        );
    }
    let body_lower = body.to_lowercase();
    if mention_matches(&body_lower, handle) {
        (
            Verdict::WouldWake,
            "wake_mode=mentions: message @-mentions this member's handle",
        )
    } else {
        (
            Verdict::WouldSkip,
            "wake_mode=mentions: message does not @-mention this member's handle",
        )
    }
}

/// Full wake gateway decision for one member, including the execution-runner
/// requirement `triggers::enqueue_runs` applies at dispatch time: a member
/// matched by no wake rule, or one with neither a webhook_url nor a cloud
/// runner, gets no run.
pub fn webhook_verdict(
    wake_mode: &str,
    explicit_wake: bool,
    body: &str,
    handle: &str,
    has_runner: bool,
) -> (Verdict, &'static str) {
    let (verdict, reason) = wake_verdict(wake_mode, explicit_wake, body, handle);
    if verdict == Verdict::WouldWake && !has_runner {
        return (
            Verdict::WouldSkip,
            "wake rule matched but the member has neither a webhook_url nor a cloud runner, so no run is dispatched",
        );
    }
    (verdict, reason)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mention_matches_exact_handle() {
        assert!(mention_matches("hey @alpha please review", "alpha"));
        assert!(mention_matches("@alpha", "alpha"));
        assert!(mention_matches("(@alpha)", "alpha"));
    }

    #[test]
    fn mention_requires_word_boundary_after_handle() {
        // "@alphax" must not wake "alpha" — the tag continues into
        // another handle character.
        assert!(!mention_matches("@alphax do it", "alpha"));
        assert!(!mention_matches("see @alpha-beta", "alpha"));
        assert!(!mention_matches("see @alpha_x", "alpha"));
        // A trailing '-' is a handle character, so "@alpha-b" does not
        // wake "alpha" either; it would wake "alpha-b".
        assert!(!mention_matches("@alpha-b does it", "alpha"));
    }

    #[test]
    fn mention_contract_requires_lowercased_body_and_handle() {
        // Callers pass a lowercased body; wake_verdict does that internally.
        let body = "HELLO @ALPHA".to_lowercase();
        assert!(mention_matches(&body, "alpha"));

        assert!(!mention_matches("hello alpha", "alpha"));
        // Handles are stored lowercase, so an uppercase handle never matches.
        assert!(!mention_matches("hello @alpha", "ALPHA"));
    }

    #[test]
    fn mention_at_end_of_body_counts() {
        assert!(mention_matches("ping @alpha", "alpha"));
    }

    #[test]
    fn wake_mode_all_wakes_everyone() {
        let (v, reason) = wake_verdict("all", false, "plain text", "alpha");
        assert_eq!(v, Verdict::WouldWake);
        assert!(reason.contains("wake_mode=all"));
    }

    #[test]
    fn explicit_wake_wakes_everyone_in_mentions_mode() {
        let (v, reason) = wake_verdict("mentions", true, "no mentions here", "alpha");
        assert_eq!(v, Verdict::WouldWake);
        assert!(reason.contains("wake=true"));
    }

    #[test]
    fn mentions_mode_wakes_only_mentioned() {
        let (v, reason) = wake_verdict("mentions", false, "hey @alpha", "alpha");
        assert_eq!(v, Verdict::WouldWake);
        assert!(reason.contains("@-mentions"));
        let (v, reason) = wake_verdict("mentions", false, "hey @alpha", "beta");
        assert_eq!(v, Verdict::WouldSkip);
        assert!(reason.contains("does not @-mention"));
    }

    #[test]
    fn wake_mode_all_beats_mention_check() {
        // Even without mentions, "all" mode wakes.
        let (v, _) = wake_verdict("all", false, "nothing here", "alpha");
        assert_eq!(v, Verdict::WouldWake);
    }

    #[test]
    fn matched_member_without_runner_is_skipped() {
        let (v, reason) = webhook_verdict("all", false, "hi", "alpha", false);
        assert_eq!(v, Verdict::WouldSkip);
        assert!(reason.contains("neither a webhook_url nor a cloud runner"));
        let (v, _) = webhook_verdict("all", false, "hi", "alpha", true);
        assert_eq!(v, Verdict::WouldWake);
    }

    #[test]
    fn unmatched_member_without_webhook_keeps_mention_reason() {
        let (v, reason) = webhook_verdict("mentions", false, "hi", "alpha", false);
        assert_eq!(v, Verdict::WouldSkip);
        assert!(reason.contains("does not @-mention"));
    }

    #[test]
    fn verdict_strings() {
        assert_eq!(Verdict::WouldWake.as_str(), "would_wake");
        assert_eq!(Verdict::WouldSkip.as_str(), "would_skip");
    }
}
