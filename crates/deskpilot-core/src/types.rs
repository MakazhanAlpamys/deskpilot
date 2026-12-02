//! Public data types shared by the engine, the MCP server and the agent loop.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// Options for one observation of the desktop.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct ObserveOpts {
    /// Include a downscaled screenshot (PNG, base64).
    #[serde(default = "yes")]
    pub screenshot: bool,
    /// Draw numbered boxes (set-of-marks) for UI elements on the screenshot.
    #[serde(default)]
    pub marks: bool,
    /// Maximum number of UI elements to return.
    #[serde(default = "default_max")]
    pub max_elements: usize,
    /// Return only elements that appeared, disappeared or changed since the
    /// previous observe (ids are stable across observes). Saves tokens.
    #[serde(default)]
    pub delta: bool,
}

fn yes() -> bool {
    true
}
fn default_max() -> usize {
    150
}

impl Default for ObserveOpts {
    fn default() -> Self {
        Self {
            screenshot: true,
            marks: false,
            max_elements: default_max(),
            delta: false,
        }
    }
}

/// One interactive UI element of the foreground window (from Windows UI Automation).
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, PartialEq)]
pub struct Element {
    /// Stable only until the next observe.
    pub id: u32,
    pub name: String,
    /// UIA control type, e.g. Button, Edit, CheckBox.
    pub role: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub value: Option<String>,
    #[serde(skip_serializing_if = "String::is_empty", default)]
    pub automation_id: String,
    /// x, y, width, height in screenshot pixels.
    pub rect: [i32; 4],
    pub enabled: bool,
    #[serde(skip_serializing_if = "std::ops::Not::not", default)]
    pub is_password: bool,
}

impl Element {
    pub fn center(&self) -> (i32, i32) {
        (
            self.rect[0] + self.rect[2] / 2,
            self.rect[1] + self.rect[3] / 2,
        )
    }

    /// Compact one-line form used in prompts: `[12] Button "Save" @(100,200 80x24)`.
    pub fn line(&self) -> String {
        let flat = |t: &str, max: usize| -> String {
            let one: String = t.split_whitespace().collect::<Vec<_>>().join(" ");
            let mut out: String = one.chars().take(max).collect();
            if one.chars().count() > max {
                out.push('…');
            }
            out
        };
        let mut s = format!("[{}] {} \"{}\"", self.id, self.role, flat(&self.name, 80));
        if let Some(v) = &self.value
            && !v.is_empty()
        {
            s.push_str(&format!(" value=\"{}\"", flat(v, 160)));
        }
        if !self.enabled {
            s.push_str(" disabled");
        }
        if self.is_password {
            s.push_str(" password");
        }
        s.push_str(&format!(
            " @({},{} {}x{})",
            self.rect[0], self.rect[1], self.rect[2], self.rect[3]
        ));
        s
    }
}

/// Result of an observation.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Observation {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub png_b64: Option<String>,
    /// Screenshot size (the coordinate space for every action).
    pub width: u32,
    pub height: u32,
    /// screenshot px = physical px * scale.
    pub scale: f64,
    pub window_title: String,
    pub elements: Vec<Element>,
    /// Set when `delta` was requested: ids of elements that disappeared.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub removed: Vec<u32>,
    /// True when `elements` is a delta (only new/changed elements).
    #[serde(default)]
    pub is_delta: bool,
    /// Total elements on screen (also when only a delta is returned).
    #[serde(default)]
    pub total_elements: usize,
    pub capture_ms: u64,
    pub uia_ms: u64,
    pub elapsed_ms: u64,
}

impl Observation {
    /// Text form of the element list, for a model prompt.
    pub fn elements_text(&self) -> String {
        let mut out = format!(
            "Window: \"{}\" | screen {}x{} | {} elements",
            self.window_title, self.width, self.height, self.total_elements
        );
        if self.is_delta {
            out.push_str(&format!(
                " | DELTA: {} new/changed, {} removed",
                self.elements.len(),
                self.removed.len()
            ));
            if !self.removed.is_empty() {
                let ids: Vec<String> = self.removed.iter().map(u32::to_string).collect();
                out.push_str(&format!(" (removed ids: {})", ids.join(",")));
            }
        }
        out.push('\n');
        for e in &self.elements {
            out.push_str(&e.line());
            out.push('\n');
        }
        out
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, JsonSchema, PartialEq, Eq, Default)]
#[serde(rename_all = "lowercase")]
pub enum MouseButton {
    #[default]
    Left,
    Right,
    Middle,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, JsonSchema, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum ScrollDir {
    Up,
    Down,
    Left,
    Right,
}

/// Every action the engine can perform. Coordinates are screenshot pixels.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, PartialEq)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum Action {
    Click {
        x: i32,
        y: i32,
        #[serde(default)]
        button: MouseButton,
        #[serde(default = "one")]
        count: u8,
        /// Modifier keys held during the click, e.g. "ctrl" or "ctrl+shift".
        #[serde(default, skip_serializing_if = "Option::is_none")]
        modifiers: Option<String>,
    },
    /// Click an element from the last observation (uses UIA Invoke when available).
    ClickElement {
        id: u32,
    },
    /// Replace the text of an editable element (UIA ValuePattern, falls back to click+select+type).
    SetValue {
        id: u32,
        text: String,
    },
    Type {
        text: String,
    },
    /// Key or combination: "Return", "ctrl+s", "alt+Tab".
    Key {
        combo: String,
        #[serde(default = "one")]
        repeat: u8,
    },
    Scroll {
        x: i32,
        y: i32,
        dir: ScrollDir,
        #[serde(default = "three")]
        amount: u8,
    },
    Drag {
        from: [i32; 2],
        to: [i32; 2],
    },
    MoveMouse {
        x: i32,
        y: i32,
    },
    MouseDown,
    MouseUp,
    Wait {
        ms: u64,
    },
    /// Bring a top-level window whose title contains this text to the front.
    FocusWindow {
        title_contains: String,
    },
    /// Press an element found by selector, no observe needed.
    /// Selector: "Role:Name" (e.g. "Button:Save"), "Name", or "#automation_id".
    Invoke {
        selector: String,
    },
    /// Set the text of an element found by selector (verified by read-back).
    Fill {
        selector: String,
        text: String,
    },
    /// Wait until an element matching the selector appears (or disappears with gone=true).
    WaitFor {
        selector: String,
        #[serde(default = "default_timeout")]
        timeout_ms: u64,
        #[serde(default)]
        gone: bool,
    },
}

fn default_timeout() -> u64 {
    5000
}

/// UIA roles accepted as a selector prefix ("Button:Save").
pub const ROLES: [&str; 18] = [
    "Button",
    "Edit",
    "CheckBox",
    "RadioButton",
    "ComboBox",
    "ListItem",
    "MenuItem",
    "TabItem",
    "Hyperlink",
    "TreeItem",
    "Slider",
    "Spinner",
    "SplitButton",
    "DataItem",
    "Text",
    "Document",
    "MenuBar",
    "Menu",
];

/// A parsed element selector.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Selector {
    pub role: Option<String>,
    pub name: Option<String>,
    pub automation_id: Option<String>,
}

impl Selector {
    pub fn parse(s: &str) -> Self {
        let s = s.trim();
        if let Some(id) = s.strip_prefix('#') {
            return Self {
                role: None,
                name: None,
                automation_id: Some(id.to_string()),
            };
        }
        match s.split_once(':') {
            Some((r, n)) if ROLES.iter().any(|k| k.eq_ignore_ascii_case(r.trim())) => Self {
                role: Some(r.trim().to_string()),
                name: (!n.trim().is_empty()).then(|| n.trim().to_string()),
                automation_id: None,
            },
            _ => Self {
                role: None,
                name: Some(s.to_string()),
                automation_id: None,
            },
        }
    }

    /// Match score: 0 = no match, 2 = exact name, 1 = name contains.
    pub fn score(&self, e: &Element) -> u8 {
        if let Some(r) = &self.role
            && !e.role.eq_ignore_ascii_case(r)
        {
            return 0;
        }
        if let Some(id) = &self.automation_id {
            return if !id.is_empty() && &e.automation_id == id {
                2
            } else {
                0
            };
        }
        match &self.name {
            None => 0,
            Some(n) => {
                let en = e.name.trim().to_lowercase();
                let en = en.trim_end_matches(':');
                let nl = n.trim().to_lowercase();
                let nl = nl.trim_end_matches(':');
                if nl.is_empty() {
                    0
                } else if en == nl {
                    2
                } else if !nl.is_empty() && en.contains(nl) {
                    1
                } else {
                    0
                }
            }
        }
    }

    /// Best match among elements (exact beats contains; first wins ties).
    pub fn find<'a>(&self, elements: &'a [Element]) -> Option<&'a Element> {
        let mut best: Option<(&Element, u8)> = None;
        for e in elements {
            let sc = self.score(e);
            if sc > best.map_or(0, |b| b.1) {
                best = Some((e, sc));
            }
        }
        best.map(|b| b.0)
    }
}

/// Result of one step of a batch.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StepResult {
    pub index: usize,
    pub action: Action,
    pub ok: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub result: Option<ActResult>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// Result of a batch of actions run in one call.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BatchResult {
    pub completed: usize,
    pub total: usize,
    pub ok: bool,
    pub steps: Vec<StepResult>,
    pub elapsed_ms: u64,
}

fn one() -> u8 {
    1
}
fn three() -> u8 {
    3
}

/// Outcome of an action, with a cheap visual verification.
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct ActResult {
    pub ok: bool,
    /// True when the screen visibly changed after the action.
    pub screen_changed: bool,
    /// Share of sampled pixels that changed (0..1).
    pub diff_ratio: f32,
    /// Bounding box of the change, screenshot px.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub changed_rect: Option<[i32; 4]>,
    pub note: String,
    pub elapsed_ms: u64,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn el(id: u32, role: &str, name: &str, aid: &str) -> Element {
        Element {
            id,
            name: name.into(),
            role: role.into(),
            value: None,
            automation_id: aid.into(),
            rect: [0, 0, 10, 10],
            enabled: true,
            is_password: false,
        }
    }

    #[test]
    fn selector_parsing_and_matching() {
        let els = vec![
            el(1, "Text", "Amount:", ""),
            el(2, "Edit", "Amount", "amt"),
            el(3, "Button", "Save draft", ""),
            el(4, "Button", "Save", "save"),
        ];
        assert_eq!(Selector::parse("Button:Save").find(&els).unwrap().id, 4);
        assert_eq!(
            Selector::parse("button:save draft").find(&els).unwrap().id,
            3
        );
        assert_eq!(Selector::parse("Edit:Amount").find(&els).unwrap().id, 2);
        assert_eq!(Selector::parse("#amt").find(&els).unwrap().id, 2);
        assert_eq!(Selector::parse("Amount").find(&els).unwrap().id, 1);
        for empty in ["", "#", "Button:"] {
            assert!(Selector::parse(empty).find(&els).is_none());
        }
        assert!(Selector::parse("CheckBox:Approved").find(&els).is_none());
        assert_eq!(
            Selector::parse("Note: see PO").name.as_deref(),
            Some("Note: see PO")
        );
    }
}
