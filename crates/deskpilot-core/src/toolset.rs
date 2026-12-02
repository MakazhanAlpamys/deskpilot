//! Adapter for Claude's `computer_toolset_20260801`: turns a member tool call
//! (`tool_use.name` + `input`) into a DeskPilot [`Action`]. This makes the
//! engine a drop-in executor for any agent built on the Claude computer-use API.
//! Coordinates in the toolset are screenshot pixels, which is exactly our space.

use anyhow::{Result, anyhow, bail};
use serde_json::Value;

use crate::types::{Action, MouseButton, ScrollDir};

/// What the caller must do for a toolset call.
#[derive(Debug, Clone, PartialEq)]
pub enum ToolsetCall {
    /// Execute this action, reply "OK" (plus our verification note).
    Act(Action),
    /// Reply with a fresh screenshot.
    Screenshot,
    /// Reply with a crop of the screenshot: [x0, y0, x1, y1].
    Zoom([i32; 4]),
    /// Reply with the cursor position in screenshot px.
    CursorPosition,
    /// Hold a key for `secs` seconds.
    HoldKey { combo: String, secs: f64 },
}

fn xy(v: &Value, key: &str) -> Result<[i32; 2]> {
    let a = v
        .get(key)
        .and_then(Value::as_array)
        .ok_or_else(|| anyhow!("missing {key}"))?;
    if a.len() != 2 {
        bail!("{key} must be [x, y]");
    }
    let n = |i: usize| {
        a[i].as_f64()
            .map(|f| f.round() as i32)
            .ok_or_else(|| anyhow!("{key}[{i}] not a number"))
    };
    Ok([n(0)?, n(1)?])
}

fn text(v: &Value) -> Option<String> {
    v.get("text").and_then(Value::as_str).map(str::to_string)
}

pub fn parse(name: &str, input: &Value) -> Result<ToolsetCall> {
    let click = |button: MouseButton, count: u8| -> Result<ToolsetCall> {
        let [x, y] = xy(input, "coordinate")?;
        Ok(ToolsetCall::Act(Action::Click {
            x,
            y,
            button,
            count,
            modifiers: text(input),
        }))
    };
    match name {
        "screenshot" => Ok(ToolsetCall::Screenshot),
        "zoom" => {
            let r = input
                .get("region")
                .and_then(Value::as_array)
                .ok_or_else(|| anyhow!("zoom needs region"))?;
            let v: Vec<i32> = r
                .iter()
                .filter_map(Value::as_f64)
                .map(|f| f.round() as i32)
                .collect();
            if v.len() != 4 || v[2] <= v[0] || v[3] <= v[1] {
                bail!("region must be [x0, y0, x1, y1] with x1>x0, y1>y0");
            }
            Ok(ToolsetCall::Zoom([v[0], v[1], v[2], v[3]]))
        }
        "left_click" => click(MouseButton::Left, 1),
        "right_click" => click(MouseButton::Right, 1),
        "middle_click" => click(MouseButton::Middle, 1),
        "double_click" => click(MouseButton::Left, 2),
        "triple_click" => click(MouseButton::Left, 3),
        "left_click_drag" => Ok(ToolsetCall::Act(Action::Drag {
            from: xy(input, "start_coordinate")?,
            to: xy(input, "coordinate")?,
        })),
        "mouse_move" => {
            let [x, y] = xy(input, "coordinate")?;
            Ok(ToolsetCall::Act(Action::MoveMouse { x, y }))
        }
        "left_mouse_down" => Ok(ToolsetCall::Act(Action::MouseDown)),
        "left_mouse_up" => Ok(ToolsetCall::Act(Action::MouseUp)),
        "cursor_position" => Ok(ToolsetCall::CursorPosition),
        "scroll" => {
            let dir = match input.get("scroll_direction").and_then(Value::as_str) {
                Some("up") => ScrollDir::Up,
                Some("down") => ScrollDir::Down,
                Some("left") => ScrollDir::Left,
                Some("right") => ScrollDir::Right,
                other => bail!("bad scroll_direction {other:?}"),
            };
            let amount = input
                .get("scroll_amount")
                .and_then(Value::as_u64)
                .unwrap_or(3)
                .clamp(1, 50) as u8;
            let [x, y] = xy(input, "coordinate").unwrap_or([-1, -1]);
            Ok(ToolsetCall::Act(Action::Scroll { x, y, dir, amount }))
        }
        "type" => Ok(ToolsetCall::Act(Action::Type {
            text: text(input).ok_or_else(|| anyhow!("type needs text"))?,
        })),
        "key" => {
            let repeat = input
                .get("repeat")
                .and_then(Value::as_u64)
                .unwrap_or(1)
                .clamp(1, 100) as u8;
            Ok(ToolsetCall::Act(Action::Key {
                combo: text(input).ok_or_else(|| anyhow!("key needs text"))?,
                repeat,
            }))
        }
        "hold_key" => Ok(ToolsetCall::HoldKey {
            combo: text(input).ok_or_else(|| anyhow!("hold_key needs text"))?,
            secs: input
                .get("duration")
                .and_then(Value::as_f64)
                .unwrap_or(1.0)
                .clamp(0.0, 300.0),
        }),
        "wait" => {
            let secs = input
                .get("duration")
                .and_then(Value::as_f64)
                .unwrap_or(1.0)
                .clamp(0.0, 300.0);
            Ok(ToolsetCall::Act(Action::Wait {
                ms: (secs * 1000.0) as u64,
            }))
        }
        other => bail!("unknown computer toolset member: {other}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn maps_all_members() {
        let cases = [
            ("screenshot", json!({})),
            ("zoom", json!({"region": [0, 0, 100, 50]})),
            ("left_click", json!({"coordinate": [512, 742]})),
            ("right_click", json!({"coordinate": [1, 2]})),
            ("middle_click", json!({"coordinate": [1, 2]})),
            ("double_click", json!({"coordinate": [1, 2]})),
            ("triple_click", json!({"coordinate": [1, 2]})),
            (
                "left_click_drag",
                json!({"start_coordinate": [1, 2], "coordinate": [3, 4]}),
            ),
            ("mouse_move", json!({"coordinate": [1, 2]})),
            ("left_mouse_down", json!({})),
            ("left_mouse_up", json!({})),
            ("cursor_position", json!({})),
            (
                "scroll",
                json!({"scroll_direction": "down", "scroll_amount": 5, "coordinate": [10, 10]}),
            ),
            ("type", json!({"text": "hello"})),
            ("key", json!({"text": "ctrl+s", "repeat": 2})),
            ("hold_key", json!({"text": "shift", "duration": 1})),
            ("wait", json!({"duration": 0.5})),
        ];
        assert_eq!(cases.len(), 17);
        for (n, i) in cases {
            parse(n, &i).unwrap_or_else(|e| panic!("{n}: {e}"));
        }
    }

    #[test]
    fn click_with_modifiers() {
        let c = parse(
            "left_click",
            &json!({"coordinate": [10.4, 20.6], "text": "ctrl"}),
        )
        .unwrap();
        assert_eq!(
            c,
            ToolsetCall::Act(Action::Click {
                x: 10,
                y: 21,
                button: MouseButton::Left,
                count: 1,
                modifiers: Some("ctrl".into())
            })
        );
        assert_eq!(
            parse("double_click", &json!({"coordinate": [1, 2]})).unwrap(),
            ToolsetCall::Act(Action::Click {
                x: 1,
                y: 2,
                button: MouseButton::Left,
                count: 2,
                modifiers: None
            })
        );
    }

    #[test]
    fn rejects_bad_input() {
        assert!(parse("left_click", &json!({})).is_err());
        assert!(parse("zoom", &json!({"region": [10, 10, 5, 5]})).is_err());
        assert!(parse("scroll", &json!({"scroll_direction": "sideways"})).is_err());
        assert!(parse("teleport", &json!({})).is_err());
    }
}
