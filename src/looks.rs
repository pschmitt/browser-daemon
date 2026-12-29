//! How agents look: label, icon and color per agent, the built-in ones and those
//! of `--agents-file` (docs/mcp.md, "Agent looks"). The dashboard, the live view,
//! the CLI and the TUI all draw what the daemon says.

use super::*;
use serde::{Deserializer, Serializer};
use std::sync::OnceLock;

type Rgb = (u8, u8, u8);

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Look {
    pub id: String,
    /// The agent family: `claude` for `claude-team`.
    pub kind: String,
    pub label: String,
    /// A Nerd Font glyph, or empty.
    pub icon: String,
    #[serde(serialize_with = "hex", deserialize_with = "unhex")]
    pub color: Option<Rgb>,
}

/// An entry of the settings file.
#[derive(Deserialize)]
struct Entry {
    id: String,
    kind: Option<String>,
    label: Option<String>,
    icon: Option<String>,
    color: Option<String>,
}

fn hex<S: Serializer>(color: &Option<Rgb>, serializer: S) -> Result<S::Ok, S::Error> {
    match color {
        Some((r, g, b)) => serializer.serialize_str(&format!("#{r:02x}{g:02x}{b:02x}")),
        None => serializer.serialize_none(),
    }
}

fn unhex<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Option<Rgb>, D::Error> {
    let text = Option::<String>::deserialize(deserializer)?;
    Ok(text.as_deref().and_then(parse_color))
}

fn parse_color(text: &str) -> Option<Rgb> {
    let digits = text.strip_prefix('#')?;
    if digits.len() != 6 || !digits.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let part = |at: usize| u8::from_str_radix(&digits[at..at + 2], 16).ok();
    Some((part(0)?, part(2)?, part(4)?))
}

/// A glyph, or its code point as `U+EC82`. Nothing that could move the cursor
/// or take more than two columns.
fn parse_icon(text: &str) -> Option<String> {
    let icon = match text.strip_prefix("U+").or_else(|| text.strip_prefix("u+")) {
        Some(code) => char::from_u32(u32::from_str_radix(code, 16).ok()?)?.to_string(),
        None => text.to_owned(),
    };
    (!icon.contains(|c: char| c.is_control() || c.is_whitespace())
        && icon.chars().count() <= 2
        && (1..=2).contains(&ratatui::text::Span::raw(icon.as_str()).width()))
    .then_some(icon)
}

fn valid_id(id: &str) -> bool {
    (1..=64).contains(&id.len())
        && id
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b"._-".contains(&b))
}

fn valid_label(label: &str) -> bool {
    // Control characters, and those that hide or turn the text
    let hidden = |c: char| {
        c.is_control()
            || matches!(c, '\u{200b}'..='\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2060}'..='\u{206f}' | '\u{feff}')
    };
    !label.trim().is_empty() && label.chars().count() <= 64 && !label.contains(hidden)
}

/// The id in the name an agent reports: `claude-team` for `claude-team 2.1.3`,
/// and for `claude-code 2.1.3 (team)`, as some wrappers say it.
pub fn id_of(agent: &str) -> String {
    let lower = agent.to_lowercase();
    let mut words = lower.split_whitespace();
    let id = match words.next().unwrap_or_default() {
        "claude-code" => "claude",
        "antigravity" => "agy",
        other => other,
    };
    let variant = words
        .last()
        .and_then(|word| word.strip_prefix('(')?.strip_suffix(')'))
        .filter(|variant| valid_id(variant));
    match variant {
        Some(variant) => format!("{id}-{variant}"),
        None => id.to_string(),
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Looks(Vec<Look>);

impl Looks {
    pub fn builtin() -> Looks {
        let look = |id: &str, kind: &str, label: &str, icon: &str, color| Look {
            id: id.into(),
            kind: kind.into(),
            label: label.into(),
            icon: icon.into(),
            color,
        };
        Looks(vec![
            look(
                "claude",
                "claude",
                "Claude",
                "\u{ec82}",
                Some((217, 119, 87)),
            ),
            look("codex", "codex", "Codex", "\u{ec81}", Some((72, 205, 185))),
            look(
                "agy",
                "agy",
                "Antigravity",
                "\u{f02ad}",
                Some((139, 181, 255)),
            ),
            look(
                "opencode",
                "opencode",
                "OpenCode",
                "\u{f06a9}",
                Some((226, 232, 240)),
            ),
            look("gemini", "gemini", "Gemini", "\u{ec10}", None),
            look("copilot", "copilot", "Copilot", "\u{ec1e}", None),
            look("cursor", "cursor", "Cursor", "", None),
            look("hermes", "hermes", "Hermes", "", None),
        ])
    }

    /// The built-in looks with the entries of the settings on top; and what is
    /// wrong with those that were left out.
    pub fn with(text: &str) -> (Looks, Vec<String>) {
        let mut looks = Looks::builtin();
        let mut problems = Vec::new();
        let entries: Vec<serde_json::Value> = match serde_json::from_str(text) {
            Ok(entries) => entries,
            Err(error) => return (looks, vec![error.to_string()]),
        };
        for (at, entry) in entries.into_iter().enumerate() {
            let entry: Entry = match serde_json::from_value(entry) {
                Ok(entry) => entry,
                Err(error) => {
                    problems.push(format!("entry {}: {error}", at + 1));
                    continue;
                }
            };
            if !valid_id(&entry.id) || !entry.kind.as_deref().is_none_or(valid_id) {
                problems.push(format!(
                    "entry {}: id and kind are lower-case letters, digits, dots, dashes and underscores",
                    at + 1
                ));
                continue;
            }
            let base = entry
                .kind
                .as_deref()
                .and_then(|kind| looks.find(kind))
                .or_else(|| looks.find(&entry.id));
            let mut look = Look {
                kind: entry
                    .kind
                    .or_else(|| base.map(|b| b.kind.clone()))
                    .unwrap_or_else(|| entry.id.clone()),
                label: base
                    .filter(|b| b.id == entry.id)
                    .map_or_else(|| entry.id.clone(), |b| b.label.clone()),
                icon: base.map(|b| b.icon.clone()).unwrap_or_default(),
                color: base.and_then(|b| b.color),
                id: entry.id,
            };
            let mut bad = |field: &str, what: &str| {
                problems.push(format!("{}: {field} is not {what}", look.id));
            };
            match entry.label {
                Some(label) if valid_label(&label) => look.label = label,
                Some(_) => bad("label", "a short text"),
                None => {}
            }
            match entry.icon.as_deref().map(parse_icon) {
                Some(Some(icon)) => look.icon = icon,
                Some(None) => bad("icon", "one glyph or U+XXXX"),
                None => {}
            }
            match entry.color.as_deref().map(parse_color) {
                Some(Some(color)) => look.color = Some(color),
                Some(None) => bad("color", "#rrggbb"),
                None => {}
            }
            looks.0.retain(|known| known.id != look.id);
            looks.0.push(look);
        }
        (looks, problems)
    }

    /// The look of an agent by the name it reports: its own, else that of the
    /// agent it is a variant of (`claude` for `claude-team`).
    pub fn find(&self, agent: &str) -> Option<&Look> {
        let name = id_of(agent);
        self.0.iter().find(|look| look.id == name).or_else(|| {
            self.0
                .iter()
                .filter(|look| {
                    name.strip_prefix(look.id.as_str())
                        .is_some_and(|rest| rest.starts_with('-'))
                })
                .max_by_key(|look| look.id.len())
        })
    }

    /// The switch is off: agents are plain names.
    pub fn off() -> Looks {
        Looks(Vec::new())
    }
}

static LOOKS: OnceLock<Looks> = OnceLock::new();

/// Read the settings when the daemon starts. What is wrong in the file is
/// logged and left out: a colour is no reason not to start.
pub fn init(enabled: bool, file: Option<&std::path::Path>) {
    let looks = match file {
        _ if !enabled => Looks::off(),
        None => Looks::builtin(),
        Some(path) => match std::fs::read_to_string(path) {
            Ok(text) => {
                let (looks, problems) = Looks::with(&text);
                for problem in problems {
                    tracing::warn!("Agents file: {problem}");
                }
                looks
            }
            Err(e) => {
                tracing::warn!("Agents file {}: {e}", path.display());
                Looks::builtin()
            }
        },
    };
    let _ = LOOKS.set(looks);
}

/// This node's looks.
pub fn current() -> Looks {
    LOOKS.get_or_init(Looks::builtin).clone()
}

pub(crate) async fn api_agents(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<impl IntoResponse, ApiError> {
    state.check_auth(&headers)?;
    Ok(Json(current()))
}

#[cfg(test)]
mod tests {
    use super::*;

    const TEAM: &str = r##"[
        {"id": "claude-team", "kind": "claude", "label": "Claude Team", "color": "#AF87ff"},
        {"id": "codex", "color": "#010203"},
        {"id": "helper", "label": "Helper", "icon": "U+F0AD"}
    ]"##;

    #[test]
    fn settings_go_on_top_of_the_built_in_looks() {
        let (looks, problems) = Looks::with(TEAM);
        assert!(problems.is_empty(), "{problems:?}");
        let team = looks.find("claude-team").unwrap();
        assert_eq!(team.label, "Claude Team");
        assert_eq!(team.color, Some((175, 135, 255)));
        assert_eq!(team.icon, looks.find("claude").unwrap().icon);
        assert_eq!(looks.find("claude-team 2.1.3"), Some(team));
        assert_eq!(looks.find("claude-code 2.1.3 (team)"), Some(team));
        let codex = looks.find("codex").unwrap();
        assert_eq!(
            (codex.label.as_str(), codex.color),
            ("Codex", Some((1, 2, 3)))
        );
        assert_eq!(looks.find("helper").unwrap().icon, "\u{f0ad}");
        assert_eq!(looks.find("helper").unwrap().kind, "helper");
    }

    #[test]
    fn a_variant_without_settings_looks_like_its_agent() {
        let looks = Looks::builtin();
        assert_eq!(looks.find("claude-team").unwrap().id, "claude");
        assert_eq!(looks.find("claude-code").unwrap().id, "claude");
        assert_eq!(looks.find("antigravity"), looks.find("agy"));
        assert_eq!(looks.find("claude-code 2.1.3").unwrap().id, "claude");
        assert!(looks.find("claudette").is_none());
        assert!(looks.find("something").is_none());
    }

    #[test]
    fn bad_values_are_left_out() {
        let (looks, problems) = Looks::with(
            r##"[
                {"id": "claude", "color": "red", "icon": "\u001b[2J", "label": "a\nb"},
                {"id": "Bad Id"},
                {"id": "x", "kind": "<b>"},
                {"label": "no id"},
                {"id": "codex", "color": "#12345g"}
            ]"##,
        );
        assert_eq!(problems.len(), 7, "{problems:?}");
        assert_eq!(looks.find("claude"), Looks::builtin().find("claude"));
        assert!(looks.find("x").is_none());
        assert_eq!(Looks::with("{").0 .0, Looks::builtin().0);
        for icon in ["\t", " ", "", "abc", "U+0007", "U+D800", "\u{200b}"] {
            assert_eq!(parse_icon(icon), None, "{icon:?}");
        }
    }

    #[test]
    fn the_answer_is_read_back() {
        let (looks, _) = Looks::with(TEAM);
        let json = serde_json::to_string(&looks).unwrap();
        assert!(json.contains(r##""color":"#af87ff""##));
        assert_eq!(serde_json::from_str::<Looks>(&json).unwrap(), looks);
        assert_eq!(serde_json::to_string(&Looks::off()).unwrap(), "[]");
        assert!(Looks::off().find("claude").is_none());
    }
}
