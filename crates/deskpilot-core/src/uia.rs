//! Windows UI Automation snapshot of the foreground window.
//!
//! Speed trick: one UIA cache request fetches name, role, rect, value and flags
//! for every descendant in a single cross-process call, instead of 5-6 COM
//! round-trips per element.

use anyhow::{Result, anyhow};
use uiautomation::core::{UIAutomation, UICacheRequest, UIElement};
use uiautomation::patterns::{UIInvokePattern, UIValuePattern};
use uiautomation::types::{ControlType, Handle, TreeScope, UIProperty};
use uiautomation::variants::Variant;

use crate::types::Element;

/// Roles an agent can act on or needs to read.
fn wanted(role: ControlType) -> bool {
    use ControlType::*;
    matches!(
        role,
        Button
            | Edit
            | CheckBox
            | RadioButton
            | ComboBox
            | ListItem
            | MenuItem
            | TabItem
            | Hyperlink
            | TreeItem
            | Slider
            | Spinner
            | SplitButton
            | DataItem
            | Text
            | Document
            | MenuBar
            | Menu
    )
}

pub struct Uia {
    auto: UIAutomation,
    cache: UICacheRequest,
    /// on-screen AND role in WANTED: filtered inside UIA, so fewer elements cross processes.
    cond: uiautomation::core::UICondition,
}

const WANTED: [ControlType; 18] = [
    ControlType::Button,
    ControlType::Edit,
    ControlType::CheckBox,
    ControlType::RadioButton,
    ControlType::ComboBox,
    ControlType::ListItem,
    ControlType::MenuItem,
    ControlType::TabItem,
    ControlType::Hyperlink,
    ControlType::TreeItem,
    ControlType::Slider,
    ControlType::Spinner,
    ControlType::SplitButton,
    ControlType::DataItem,
    ControlType::Text,
    ControlType::Document,
    ControlType::MenuBar,
    ControlType::Menu,
];

/// A snapshot keeps live element handles so actions can target them by id.
pub struct Snapshot {
    pub title: String,
    /// (element in physical px, live UIA handle)
    pub items: Vec<(Element, UIElement)>,
}

fn rect_of(r: &uiautomation::types::Rect) -> [i32; 4] {
    [r.get_left(), r.get_top(), r.get_width(), r.get_height()]
}

impl Uia {
    pub fn new() -> Result<Self> {
        let auto = UIAutomation::new().map_err(|e| anyhow!("UIA init: {e}"))?;
        let cache = auto
            .create_cache_request()
            .map_err(|e| anyhow!("UIA cache: {e}"))?;
        for p in [
            UIProperty::RuntimeId,
            UIProperty::Name,
            UIProperty::ControlType,
            UIProperty::BoundingRectangle,
            UIProperty::IsEnabled,
            UIProperty::IsOffscreen,
            UIProperty::IsPassword,
            UIProperty::AutomationId,
            UIProperty::ValueValue,
        ] {
            cache
                .add_property(p)
                .map_err(|e| anyhow!("UIA cache prop: {e}"))?;
        }
        if std::env::var("DESKPILOT_UIA_CACHED_ONLY").is_ok_and(|v| v == "1") {
            cache
                .set_element_mode(uiautomation::types::ElementMode::None)
                .map_err(|e| anyhow!("UIA mode: {e}"))?;
        }
        let e = |e: uiautomation::errors::Error| anyhow!("UIA cond: {e}");
        let mut roles = auto
            .create_property_condition(
                UIProperty::ControlType,
                Variant::from(WANTED[0] as i32),
                None,
            )
            .map_err(e)?;
        for r in &WANTED[1..] {
            let c = auto
                .create_property_condition(UIProperty::ControlType, Variant::from(*r as i32), None)
                .map_err(e)?;
            roles = auto.create_or_condition(roles, c).map_err(e)?;
        }
        let onscreen = auto
            .create_property_condition(UIProperty::IsOffscreen, Variant::from(false), None)
            .map_err(e)?;
        // Measured: an OR of 18 ControlType conditions makes providers 10x slower than
        // one IsOffscreen condition, so roles are filtered client-side (see `wanted`).
        // DESKPILOT_UIA_ROLE_FILTER=1 re-enables the provider-side filter for A/B tests.
        let cond = if std::env::var("DESKPILOT_UIA_ROLE_FILTER").is_ok_and(|v| v == "1") {
            auto.create_and_condition(onscreen, roles).map_err(e)?
        } else {
            onscreen
        };
        Ok(Self { auto, cache, cond })
    }

    fn foreground(&self, target: Option<isize>) -> Result<UIElement> {
        if let Some(h) = target {
            return self
                .auto
                .element_from_handle(Handle::from(h))
                .map_err(|e| anyhow!("UIA target window: {e}"));
        }
        #[cfg(windows)]
        {
            let hwnd = unsafe { windows::Win32::UI::WindowsAndMessaging::GetForegroundWindow() };
            if !hwnd.0.is_null()
                && let Ok(el) = self.auto.element_from_handle(Handle::from(hwnd))
            {
                return Ok(el);
            }
        }
        self.auto
            .get_root_element()
            .map_err(|e| anyhow!("UIA root: {e}"))
    }

    /// Snapshot the foreground window. Rects are physical screen pixels.
    /// `target` = HWND of the only window to read (None = foreground window).
    pub fn snapshot(&self, max: usize, target: Option<isize>) -> Result<Snapshot> {
        let root = self.foreground(target)?;
        let title = root
            .get_cached_name()
            .or_else(|_| root.get_name())
            .unwrap_or_default();
        let cond = self.cond.clone();
        let all = root
            .find_all_build_cache(TreeScope::Descendants, &cond, &self.cache)
            .map_err(|e| anyhow!("UIA find_all: {e}"))?;

        let mut items = Vec::new();
        for el in all {
            let Ok(role) = el.get_cached_control_type() else {
                continue;
            };
            if !wanted(role) {
                continue;
            }
            let Ok(r) = el.get_cached_bounding_rectangle() else {
                continue;
            };
            let rect = rect_of(&r);
            if rect[2] <= 1 || rect[3] <= 1 {
                continue;
            }
            let name = el.get_cached_name().unwrap_or_default();
            let value = el
                .get_cached_property_value(UIProperty::ValueValue)
                .ok()
                .and_then(|v| v.get_string().ok())
                .filter(|s| !s.is_empty());
            // Text labels without content are noise.
            if matches!(role, ControlType::Text) && name.trim().is_empty() {
                continue;
            }
            let is_password = el.is_cached_password().unwrap_or(false);
            let e = Element {
                id: 0,
                name: name.chars().take(120).collect(),
                role: format!("{role:?}"),
                // Never leak password field contents to the model.
                value: if is_password { None } else { value },
                automation_id: el.get_cached_automation_id().unwrap_or_default(),
                rect,
                enabled: el.is_cached_enabled().unwrap_or(true),
                is_password,
            };
            items.push((e, el));
            if items.len() >= max {
                break;
            }
        }
        for (i, (e, _)) in items.iter_mut().enumerate() {
            e.id = (i + 1) as u32;
        }
        Ok(Snapshot { title, items })
    }

    /// Invoke (press) an element; returns false if it has no Invoke pattern.
    pub fn invoke(el: &UIElement) -> bool {
        el.get_pattern::<UIInvokePattern>()
            .and_then(|p| p.invoke())
            .is_ok()
    }

    /// Set the value of an editable element; returns false if unsupported.
    pub fn set_value(el: &UIElement, text: &str) -> bool {
        match el.get_pattern::<UIValuePattern>() {
            Ok(p) if !p.is_readonly().unwrap_or(true) => p.set_value(text).is_ok(),
            _ => false,
        }
    }

    pub fn focus(el: &UIElement) {
        let _ = el.set_focus();
    }

    /// Current value of an element (fresh read, not cached).
    pub fn read_value(el: &UIElement) -> Option<String> {
        el.get_pattern::<UIValuePattern>()
            .ok()
            .and_then(|p| p.get_value().ok())
    }

    /// Bring a top-level window whose title contains `needle` to the front.
    pub fn focus_window(&self, needle: &str) -> Result<String> {
        let needle_l = needle.to_lowercase();
        let root = self
            .auto
            .get_root_element()
            .map_err(|e| anyhow!("UIA root: {e}"))?;
        let cond = self
            .auto
            .create_true_condition()
            .map_err(|e| anyhow!("{e}"))?;
        let wins = root
            .find_all(TreeScope::Children, &cond)
            .map_err(|e| anyhow!("{e}"))?;
        for w in wins {
            let name = w.get_name().unwrap_or_default();
            if name.to_lowercase().contains(&needle_l) {
                #[cfg(windows)]
                if let Ok(h) = w.get_native_window_handle() {
                    let hwnd: windows::Win32::Foundation::HWND = h.into();
                    unsafe {
                        use windows::Win32::UI::WindowsAndMessaging::*;
                        if IsIconic(hwnd).as_bool() {
                            let _ = ShowWindow(hwnd, SW_RESTORE);
                        }
                        let _ = SetForegroundWindow(hwnd);
                    }
                }
                let _ = w.set_focus();
                return Ok(name);
            }
        }
        Err(anyhow!("no window title contains \"{needle}\""))
    }
}
