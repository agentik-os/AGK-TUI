//! One identity model for every surface (STEP4-SPEC §2): the provider
//! family says what runs in a session (a fixed 6-column uppercase tag and a
//! full label), the source says where it lives when that is not AGK
//! itself. The row, the pane header, the Archive, the palette, the window
//! title and the typing pane's width floor all read from here, so the tag
//! and the floor never disagree.

use crate::{data::RuntimeRecord, layout::PaneKind};

/// Width of the tag slot on a row: every tag fits in it.
pub const TAG_WIDTH: usize = 6;

/// What runs in a session.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ProviderFamily {
    Claude,
    Codex,
    Hermes,
    /// Hermes on the local `unlock-agent` profile.
    Unlock,
    OpenCode,
    OpenRouter,
    Pi,
    Shell,
    /// A registry agent or workflow, or a probable agent found running
    /// (Claude Code's version-number process name under a shell).
    Agent,
    /// Any other program found running in an external session.
    Other(String),
}

impl ProviderFamily {
    /// From the registry kind (or the kind inferred from the pane) and the
    /// Hermes profile.
    pub fn of(kind: &str, hermes_profile: Option<&str>) -> Self {
        let kind = kind.trim().to_ascii_lowercase();
        if hermes_profile == Some("unlock-agent") || kind == "unlock" {
            return Self::Unlock;
        }
        match kind.as_str() {
            "claude" => Self::Claude,
            "codex" => Self::Codex,
            "hermes" => Self::Hermes,
            "opencode" => Self::OpenCode,
            "openrouter" => Self::OpenRouter,
            "pi" => Self::Pi,
            "shell" | "terminal" | "unmanaged" | "" => Self::Shell,
            "agent" | "workflow" | "monitor" => Self::Agent,
            _ => Self::Other(kind),
        }
    }

    pub fn of_runtime(runtime: &RuntimeRecord) -> Self {
        Self::of(&runtime.kind, runtime.hermes_profile.as_deref())
    }

    /// Uppercase ASCII, at most `TAG_WIDTH` characters.
    pub fn tag(&self) -> String {
        match self {
            Self::Claude => "CLAUDE".into(),
            Self::Codex => "CODEX".into(),
            Self::Hermes => "HERMES".into(),
            Self::Unlock => "UNLOCK".into(),
            Self::OpenCode => "OPENCD".into(),
            Self::OpenRouter => "ROUTER".into(),
            Self::Pi => "PI".into(),
            Self::Shell => "SHELL".into(),
            Self::Agent => "AGENT".into(),
            Self::Other(command) => {
                let tag = command
                    .chars()
                    .filter(char::is_ascii_alphanumeric)
                    .take(TAG_WIDTH)
                    .collect::<String>()
                    .to_ascii_uppercase();
                if tag.is_empty() { "SHELL".into() } else { tag }
            }
        }
    }

    /// The full name, for roomy places (Archive detail, typing hint).
    pub fn label(&self) -> String {
        match self {
            Self::Claude => "Claude".into(),
            Self::Codex => "Codex".into(),
            Self::Hermes => "Hermes".into(),
            Self::Unlock => "Unlock Agent".into(),
            Self::OpenCode => "OpenCode".into(),
            Self::OpenRouter => "OpenRouter".into(),
            Self::Pi => "Pi".into(),
            Self::Shell => "Terminal".into(),
            Self::Agent => "Agent".into(),
            Self::Other(command) => command.clone(),
        }
    }

    /// The typing pane's width floor follows the family.
    pub fn pane_kind(&self) -> PaneKind {
        match self {
            Self::Shell | Self::Other(_) => PaneKind::Shell,
            _ => PaneKind::Agent,
        }
    }
}

pub fn provider_tag(runtime: &RuntimeRecord) -> String {
    ProviderFamily::of_runtime(runtime).tag()
}

pub fn provider_label(runtime: &RuntimeRecord) -> String {
    ProviderFamily::of_runtime(runtime).label()
}

/// `via discord`, `external`, or `None` for a session AGK started.
pub fn source_word(runtime: &RuntimeRecord) -> Option<String> {
    runtime.source.word()
}

/// The tag padded to the fixed slot.
pub fn padded_tag(runtime: &RuntimeRecord) -> String {
    format!("{:<width$}", provider_tag(runtime), width = TAG_WIDTH)
}

/// The text the palette and the list filter match on, beside the stored
/// fields: what the row shows (tag, label, source).
pub fn identity_terms(runtime: &RuntimeRecord) -> String {
    let family = ProviderFamily::of_runtime(runtime);
    let mut terms = format!("{} {}", family.tag(), family.label());
    if let Some(source) = source_word(runtime) {
        terms.push(' ');
        terms.push_str(&source);
    }
    terms
}

/// The terminal window title: `AGK · TAG[ source] · name`, or `AGK` with
/// nothing selected.
pub fn window_title(runtime: Option<&RuntimeRecord>) -> String {
    let Some(runtime) = runtime else {
        return "AGK".into();
    };
    let source = source_word(runtime)
        .map(|source| format!(" {source}"))
        .unwrap_or_default();
    format!(
        "AGK · {}{source} · {}",
        provider_tag(runtime),
        runtime.display_name()
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::data::Source;

    fn runtime(kind: &str) -> RuntimeRecord {
        serde_json::from_value(serde_json::json!({
            "id": "id", "name": "claude-x-154030", "kind": kind, "environment": "x",
            "client": null, "project": null, "mission": null, "native_session": null,
            "rmux_session": "claude-x-154030", "cwd": "/", "status": "idle",
            "created_at": 0.0, "last_activity": 0.0, "tokens": 0, "managed": true,
            "live": true
        }))
        .unwrap()
    }

    #[test]
    fn provider_tag_six_cols() {
        let kinds = [
            "hermes",
            "claude",
            "codex",
            "openrouter",
            "opencode",
            "shell",
            "agent",
            "workflow",
            "monitor",
            "unmanaged",
            "",
            "node",
            "pi",
            "terminal",
            "unlock",
            "a-very-long-command-name",
        ];
        for kind in kinds {
            let tag = provider_tag(&runtime(kind));
            assert!(!tag.is_empty() && tag.len() <= TAG_WIDTH, "{kind}: {tag}");
            assert!(
                tag.chars()
                    .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit()),
                "{kind}: {tag}"
            );
        }
        let tag = |kind| provider_tag(&runtime(kind));
        assert_eq!(tag("terminal"), "SHELL");
        assert_eq!(tag("shell"), "SHELL");
        assert_eq!(tag("opencode"), "OPENCD");
        assert_eq!(tag("openrouter"), "ROUTER");
        assert_eq!(tag("workflow"), "AGENT");
        assert_eq!(tag("node"), "NODE");
        let mut unlock = runtime("hermes");
        unlock.hermes_profile = Some("unlock-agent".into());
        assert_eq!(provider_tag(&unlock), "UNLOCK");
        assert_eq!(provider_label(&unlock), "Unlock Agent");
        // The floor follows the same family.
        for kind in [
            "claude",
            "codex",
            "hermes",
            "opencode",
            "openrouter",
            "pi",
            "agent",
        ] {
            assert_eq!(
                ProviderFamily::of(kind, None).pane_kind(),
                PaneKind::Agent,
                "{kind}"
            );
        }
        for kind in ["shell", "terminal", "unmanaged", "node", "vim"] {
            assert_eq!(
                ProviderFamily::of(kind, None).pane_kind(),
                PaneKind::Shell,
                "{kind}"
            );
        }
        assert_eq!(padded_tag(&runtime("pi")), "PI    ");
    }

    #[test]
    fn window_title_cases() {
        let mut titled = runtime("claude");
        titled.title = Some("Fix Stripe retries".into());
        assert_eq!(
            window_title(Some(&titled)),
            "AGK · CLAUDE · Fix Stripe retries"
        );
        let mut synced = runtime("hermes");
        synced.name = "x-chat-launch-1a2b".into();
        synced.source = Source::HermesChat("discord".into());
        assert_eq!(
            window_title(Some(&synced)),
            "AGK · HERMES via discord · x-chat-launch-1a2b"
        );
        let mut external = runtime("shell");
        external.name = "zz-probe".into();
        external.source = Source::External;
        assert_eq!(
            window_title(Some(&external)),
            "AGK · SHELL external · zz-probe"
        );
        assert_eq!(window_title(None), "AGK");
    }

    #[test]
    fn identity_terms_name_what_the_row_shows() {
        let mut unlock = runtime("hermes");
        unlock.hermes_profile = Some("unlock-agent".into());
        let terms = identity_terms(&unlock).to_ascii_lowercase();
        assert!(terms.contains("unlock"), "{terms}");
        let mut synced = runtime("hermes");
        synced.source = Source::HermesChat("discord".into());
        assert!(identity_terms(&synced).contains("via discord"));
        let mut external = runtime("shell");
        external.source = Source::External;
        let terms = identity_terms(&external).to_ascii_lowercase();
        assert!(
            terms.contains("external") && terms.contains("shell"),
            "{terms}"
        );
    }
}
