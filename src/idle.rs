//! Idle tracking: sessions nobody has used for a while are stopped.

use serde::Deserialize;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

fn now_millis() -> u64 {
    u64::try_from(
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis(),
    )
    .unwrap_or(u64::MAX)
}

/// Longest idle timeout that can be asked for: a year. Anything more is a
/// "never" in all but name, and must not overflow when turned into seconds.
pub const MAX_TIMEOUT_MINUTES: u64 = 366 * 24 * 60;

/// An idle timeout given in minutes, as seconds; 0 stays "never".
pub fn minutes_to_secs(minutes: u64) -> u64 {
    minutes.min(MAX_TIMEOUT_MINUTES) * 60
}

pub struct Activity {
    last: AtomicU64,
    /// When an automation client (an AI agent) last acted on a page (Unix
    /// milliseconds, 0: never): see `agent_ms_ago`.
    agent_last: AtomicU64,
    /// 0 disables the idle stop for this session.
    timeout_secs: AtomicU64,
}

impl Activity {
    pub fn new(timeout_secs: u64) -> Self {
        Self {
            last: AtomicU64::new(now_secs()),
            agent_last: AtomicU64::new(0),
            timeout_secs: AtomicU64::new(timeout_secs),
        }
    }

    pub fn touch(&self) {
        self.last.store(now_secs(), Ordering::Relaxed);
    }

    pub fn idle_secs(&self) -> u64 {
        now_secs().saturating_sub(self.last.load(Ordering::Relaxed))
    }

    pub fn timeout_secs(&self) -> u64 {
        self.timeout_secs.load(Ordering::Relaxed)
    }

    pub fn set_timeout_secs(&self, secs: u64) {
        self.timeout_secs.store(secs, Ordering::Relaxed);
        self.touch();
    }

    pub fn expired(&self) -> bool {
        let timeout = self.timeout_secs();
        timeout > 0 && self.idle_secs() >= timeout
    }

    /// Every command from an automation client counts. An observer (the
    /// handoff page) streams screenshots and polls page info all the time,
    /// so only its input and navigation count.
    pub fn note_command(&self, text: &str, observer: bool) {
        if observer {
            if is_interactive(text) {
                self.touch();
            }
            return;
        }
        self.touch();
        if method(text).is_some_and(is_agent_action) {
            self.agent_last.store(now_millis(), Ordering::Relaxed);
        }
    }

    /// How long ago an automation client last acted on a page (input,
    /// navigation, a dialog or file answer), or None if none has. The live view
    /// compares it with its own input to tell who caused what a page asks for
    /// (a passkey, files, a dialog). Reads (snapshots, evaluations) do not count,
    /// or an agent that merely watches would take over what a person started.
    pub fn agent_ms_ago(&self) -> Option<u64> {
        match self.agent_last.load(Ordering::Relaxed) {
            0 => None,
            at => Some(now_millis().saturating_sub(at)),
        }
    }
}

#[derive(Deserialize)]
struct MethodOnly<'a> {
    #[serde(borrow)]
    method: Option<&'a str>,
}

fn method(text: &str) -> Option<&str> {
    serde_json::from_str::<MethodOnly>(text).ok()?.method
}

/// An automation client's command that acts on the page, as a person would.
fn is_agent_action(method: &str) -> bool {
    is_interactive_method(method)
        || matches!(
            method,
            "DOM.setFileInputFiles" | "input.setFiles" | "Page.handleFileChooser"
        )
}

fn is_interactive(text: &str) -> bool {
    method(text).is_some_and(is_interactive_method)
}

fn is_interactive_method(method: &str) -> bool {
    const INTERACTIVE: &[&str] = &[
        "Input.",
        "input.",
        "Page.navigate",
        "Page.reload",
        "Target.createTarget",
        "browsingContext.navigate",
        "browsingContext.reload",
        "browsingContext.traverseHistory",
        "browsingContext.create",
        "browsingContext.handleUserPrompt",
        "Page.handleJavaScriptDialog",
    ];
    INTERACTIVE.iter().any(|p| method.starts_with(p))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn observer_polling_is_not_activity() {
        assert!(!is_interactive(
            r#"{"id":1,"method":"Page.screencastFrameAck","params":{"sessionId":1}}"#
        ));
        assert!(!is_interactive(
            r#"{"id":2,"method":"browsingContext.captureScreenshot","params":{}}"#
        ));
        assert!(!is_interactive(r#"{"id":3,"method":"Runtime.evaluate"}"#));
        assert!(is_interactive(
            r#"{"id":4,"method":"Input.dispatchMouseEvent"}"#
        ));
        assert!(is_interactive(
            r#"{"id":5,"method":"input.performActions"}"#
        ));
        assert!(is_interactive(r#"{"id":6,"method":"Page.navigate"}"#));
        assert!(!is_interactive("not json"));
    }

    #[test]
    fn only_an_automation_clients_actions_are_the_agents() {
        let a = Activity::new(0);
        assert_eq!(a.agent_ms_ago(), None);
        a.note_command(r#"{"id":1,"method":"Input.dispatchMouseEvent"}"#, true);
        assert_eq!(
            a.agent_ms_ago(),
            None,
            "the live view's input is a person's"
        );
        a.note_command(r#"{"id":2,"method":"Runtime.callFunctionOn"}"#, false);
        assert_eq!(
            a.agent_ms_ago(),
            None,
            "reading the page is not acting on it"
        );
        a.note_command(r#"{"id":3,"method":"DOM.setFileInputFiles"}"#, false);
        assert!(a.agent_ms_ago().is_some_and(|ms| ms < 5_000));
    }

    #[test]
    fn huge_timeouts_do_not_wrap() {
        assert_eq!(minutes_to_secs(0), 0);
        assert_eq!(minutes_to_secs(30), 1800);
        assert_eq!(minutes_to_secs(u64::MAX), MAX_TIMEOUT_MINUTES * 60);
        assert!(minutes_to_secs(u64::MAX / 60 + 1) > 0);
    }

    #[test]
    fn zero_timeout_never_expires() {
        let a = Activity::new(0);
        a.last.store(0, Ordering::Relaxed);
        assert!(!a.expired());
        a.set_timeout_secs(60);
        a.last.store(0, Ordering::Relaxed);
        assert!(a.expired());
    }
}
