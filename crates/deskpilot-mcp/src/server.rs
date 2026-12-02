//! MCP tool surface: one `#[tool]` per engine action, each routed through the
//! desk worker. Failures from the engine come back as `is_error` results so the
//! model can read them; the server itself keeps running.

use deskpilot_core::{Action, MouseButton, ObserveOpts, ScrollDir};
use rmcp::{
    ServerHandler,
    handler::server::{tool::ToolRouter, wrapper::Parameters},
    model::{CallToolResult, ContentBlock},
    tool, tool_handler, tool_router,
};
use schemars::JsonSchema;
use serde::Deserialize;

use crate::journal::Journal;
use crate::worker::DeskWorker;
use std::sync::Arc;

#[derive(Clone, Debug, Deserialize, JsonSchema)]
pub struct BatchParams {
    /// Actions to run in order, e.g. [{"action":"fill","selector":"Edit:Amount","text":"1140.00"},
    /// {"action":"invoke","selector":"Button:Save"}]. Every Action variant is allowed:
    /// click, click_element, set_value, type, key, scroll, drag, move_mouse, wait, focus_window,
    /// invoke, fill, wait_for.
    pub actions: Vec<Action>,
    /// Stop at the first failing step (default true).
    #[serde(default)]
    pub stop_on_error: Option<bool>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct SelectorParams {
    /// "Role:Name" (e.g. "Button:Save", "Edit:Amount"), a plain name, or "#automation_id".
    pub selector: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct FillParams {
    /// "Role:Name", a plain name or label text (resolves to the nearest edit box), or "#automation_id".
    pub selector: String,
    pub text: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct WaitForParams {
    pub selector: String,
    /// Max wait in ms (default 5000).
    #[serde(default)]
    pub timeout_ms: Option<u64>,
    /// Wait for the element to disappear instead.
    #[serde(default)]
    pub gone: Option<bool>,
}

pub struct DeskPilotServer {
    journal: Arc<Journal>,
    desk: DeskWorker,
    tool_router: ToolRouter<Self>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct ClickParams {
    /// X in screenshot pixels, as reported by observe.
    pub x: i32,
    /// Y in screenshot pixels, as reported by observe.
    pub y: i32,
    /// "left" (default), "right" or "middle".
    pub button: Option<MouseButton>,
    /// Number of clicks: 1 (default), or 2 for a double-click.
    pub count: Option<u8>,
    /// Modifier keys held during the click, e.g. "ctrl" or "ctrl+shift".
    pub modifiers: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct ElementParams {
    /// Element id from the most recent observe.
    pub id: u32,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct SetValueParams {
    /// Element id from the most recent observe.
    pub id: u32,
    /// The text that should end up in the field.
    pub text: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct TypeTextParams {
    /// Text to type into the focused control.
    pub text: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct KeyParams {
    /// Key or combination, e.g. "Return", "Tab", "Escape", "ctrl+s", "alt+Tab".
    pub combo: String,
    /// How many times to press it (default 1).
    pub repeat: Option<u8>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct ScrollParams {
    /// X in screenshot pixels, as reported by observe.
    pub x: i32,
    /// Y in screenshot pixels, as reported by observe.
    pub y: i32,
    /// Scroll direction: "up", "down", "left" or "right".
    pub dir: ScrollDir,
    /// Wheel notches to scroll (default 3).
    pub amount: Option<u8>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct DragParams {
    /// Start point [x, y] in screenshot pixels, as reported by observe.
    pub from: [i32; 2],
    /// End point [x, y] in screenshot pixels, as reported by observe.
    pub to: [i32; 2],
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct WaitParams {
    /// Milliseconds to wait (maximum 300000).
    pub ms: u64,
}

impl DeskPilotServer {
    pub fn new(desk: DeskWorker, journal: Journal) -> Self {
        Self {
            journal: Arc::new(journal),
            desk,
            tool_router: Self::tool_router(),
        }
    }

    /// Count the call against the step budget, run it, and journal its metadata
    /// (tool name, ok, elapsed; never arguments or results).
    async fn tracked<F>(&self, tool: &str, fut: F) -> CallToolResult
    where
        F: std::future::Future<Output = CallToolResult>,
    {
        let step = match self.journal.begin(tool) {
            Ok(s) => s,
            Err(e) => return error_result(e),
        };
        let t = std::time::Instant::now();
        let res = fut.await;
        let ok = !res.is_error.unwrap_or(false);
        self.journal
            .record(step, tool, ok, t.elapsed().as_millis() as u64);
        res
    }

    /// Run one engine action and return its `ActResult` as JSON text.
    async fn run_action(&self, action: Action) -> CallToolResult {
        match self.desk.call(move |desk| desk.act(&action)).await {
            Ok(result) => match serde_json::to_string(&result) {
                Ok(json) => CallToolResult::success(vec![ContentBlock::text(json)]),
                Err(e) => error_result(e.into()),
            },
            Err(e) => error_result(e),
        }
    }
}

fn error_result(e: anyhow::Error) -> CallToolResult {
    CallToolResult::error(vec![ContentBlock::text(format!("{e:#}"))])
}

#[tool_router]
impl DeskPilotServer {
    #[tool(
        description = "Observe the target application. Returns the numbered UI element list (id, role, name, value, rect x,y,w,h in screenshot pixels) and, unless screenshot is false, a PNG screenshot. Ids are STABLE across observes while an element stays on screen. To save tokens: pass screenshot=false when the element list is enough, and delta=true to get only elements that appeared/changed plus removed ids since your previous observe. Coordinates in every tool are screenshot pixels from this output."
    )]
    async fn observe(&self, Parameters(opts): Parameters<ObserveOpts>) -> CallToolResult {
        self.tracked("observe", async move {
            match self.desk.call(move |desk| desk.observe(&opts)).await {
                Ok(obs) => {
                    let text = format!(
                        "{}capture_ms={} uia_ms={}",
                        obs.elements_text(),
                        obs.capture_ms,
                        obs.uia_ms
                    );
                    let mut content = vec![ContentBlock::text(text)];
                    if let Some(png) = obs.png_b64 {
                        content.push(ContentBlock::image(png, "image/png"));
                    }
                    CallToolResult::success(content)
                }
                Err(e) => error_result(e),
            }
        })
        .await
    }

    #[tool(
        description = "Run SEVERAL actions in ONE call (one model round-trip), each verified (screen diff or value read-back); stops at the first failure by default. Use it to fill a whole form: fill each field by selector, then invoke the submit button. Returns per-step results."
    )]
    async fn act_batch(&self, Parameters(p): Parameters<BatchParams>) -> CallToolResult {
        self.tracked("act_batch", async move {
            let stop = p.stop_on_error.unwrap_or(true);
            match self
                .desk
                .call(move |desk| Ok(desk.act_batch(&p.actions, stop)))
                .await
            {
                Ok(r) => match serde_json::to_string(&r) {
                    Ok(json) => {
                        let res = CallToolResult::success(vec![ContentBlock::text(json)]);
                        if r.ok {
                            res
                        } else {
                            CallToolResult::error(res.content)
                        }
                    }
                    Err(e) => error_result(e.into()),
                },
                Err(e) => error_result(e),
            }
        })
        .await
    }

    #[tool(
        description = "Read the FULL name and current value of an element (lists in observe are truncated). selector: \"Role:Name\", label text, \"#automation_id\", or \"id:N\" for an id from the last observe."
    )]
    async fn read(&self, Parameters(p): Parameters<SelectorParams>) -> CallToolResult {
        self.tracked("read", async move {
            match self.desk.call(move |desk| desk.read(&p.selector)).await {
                Ok(text) => CallToolResult::success(vec![ContentBlock::text(text)]),
                Err(e) => error_result(e),
            }
        })
        .await
    }

    #[tool(
        description = "Press a button/menu item/link found by selector (\"Button:Save\", \"MenuItem:File\", or a name) without needing an observe first. Uses UIA Invoke when available."
    )]
    async fn invoke(&self, Parameters(p): Parameters<SelectorParams>) -> CallToolResult {
        self.tracked("invoke", async move {
            self.run_action(Action::Invoke {
                selector: p.selector,
            })
            .await
        })
        .await
    }

    #[tool(
        description = "Set the text of an input found by selector (\"Edit:Amount\", a label text such as \"Amount\", or \"#automation_id\"); the value is read back to verify. Refuses password fields."
    )]
    async fn fill(&self, Parameters(p): Parameters<FillParams>) -> CallToolResult {
        self.tracked("fill", async move {
            self.run_action(Action::Fill {
                selector: p.selector,
                text: p.text,
            })
            .await
        })
        .await
    }

    #[tool(
        description = "Wait until an element matching the selector appears (or disappears with gone=true). Returns as soon as it happens (polls UIA every 50 ms) instead of a fixed sleep."
    )]
    async fn wait_for(&self, Parameters(p): Parameters<WaitForParams>) -> CallToolResult {
        self.tracked("wait_for", async move {
            self.run_action(Action::WaitFor {
                selector: p.selector,
                timeout_ms: p.timeout_ms.unwrap_or(5000),
                gone: p.gone.unwrap_or(false),
            })
            .await
        })
        .await
    }

    #[tool(
        description = "Click at screenshot-pixel (x, y) from observe. Prefer click_element with an element id over raw coordinates when the target is in the element list. button: left (default), right or middle. count: 2 for a double-click. modifiers: keys held during the click, e.g. ctrl or ctrl+shift. Check screen_changed in the JSON result; false means the click probably missed."
    )]
    async fn click(&self, Parameters(p): Parameters<ClickParams>) -> CallToolResult {
        self.tracked("click", async move {
            self.run_action(Action::Click {
                x: p.x,
                y: p.y,
                button: p.button.unwrap_or_default(),
                count: p.count.unwrap_or(1),
                modifiers: p.modifiers,
            })
            .await
        })
        .await
    }

    #[tool(
        description = "Click a UI element from the latest observe, by its id. Uses UI Automation Invoke for buttons, menu items and links where possible, otherwise a mouse click at the element centre. Preferred over raw coordinates. If the element list is stale, observe again first. Check screen_changed in the JSON result."
    )]
    async fn click_element(&self, Parameters(p): Parameters<ElementParams>) -> CallToolResult {
        self.tracked("click_element", async move {
            self.run_action(Action::ClickElement { id: p.id }).await
        })
        .await
    }

    #[tool(
        description = "Replace the text of an editable element (edit box, combo box) from the latest observe, by id, verified through UI Automation. Preferred over click plus type_text. Password fields are refused. Check the note and screen_changed in the JSON result."
    )]
    async fn set_value(&self, Parameters(p): Parameters<SetValueParams>) -> CallToolResult {
        self.tracked("set_value", async move {
            self.run_action(Action::SetValue {
                id: p.id,
                text: p.text,
            })
            .await
        })
        .await
    }

    #[tool(
        description = "Type text into the currently focused control. To fill a specific field, use set_value with its element id instead. Password fields are refused. Check screen_changed in the JSON result."
    )]
    async fn type_text(&self, Parameters(p): Parameters<TypeTextParams>) -> CallToolResult {
        self.tracked("type_text", async move {
            self.run_action(Action::Type { text: p.text }).await
        })
        .await
    }

    #[tool(
        description = "Press a key or key combination, e.g. Return, Tab, Escape, ctrl+s, alt+Tab. repeat presses it that many times (default 1). Check screen_changed in the JSON result."
    )]
    async fn key(&self, Parameters(p): Parameters<KeyParams>) -> CallToolResult {
        self.tracked("key", async move {
            self.run_action(Action::Key {
                combo: p.combo,
                repeat: p.repeat.unwrap_or(1),
            })
            .await
        })
        .await
    }

    #[tool(
        description = "Scroll at screenshot-pixel (x, y) from observe, in direction dir (up, down, left, right) by amount wheel notches (default 3). Check screen_changed in the JSON result."
    )]
    async fn scroll(&self, Parameters(p): Parameters<ScrollParams>) -> CallToolResult {
        self.tracked("scroll", async move {
            self.run_action(Action::Scroll {
                x: p.x,
                y: p.y,
                dir: p.dir,
                amount: p.amount.unwrap_or(3),
            })
            .await
        })
        .await
    }

    #[tool(
        description = "Drag with the left mouse button from from=[x, y] to to=[x, y], both in screenshot pixels from observe (for example to move a slider, select text or reorder items). Check screen_changed in the JSON result."
    )]
    async fn drag(&self, Parameters(p): Parameters<DragParams>) -> CallToolResult {
        self.tracked("drag", async move {
            self.run_action(Action::Drag {
                from: p.from,
                to: p.to,
            })
            .await
        })
        .await
    }

    #[tool(
        description = "Wait ms milliseconds (maximum 300000), for example while the app finishes loading. Call observe afterwards to see the result."
    )]
    async fn wait(&self, Parameters(p): Parameters<WaitParams>) -> CallToolResult {
        self.tracked("wait", async move {
            self.run_action(Action::Wait { ms: p.ms }).await
        })
        .await
    }
}

#[tool_handler(
    router = self.tool_router,
    name = "deskpilot-mcp",
    instructions = "DeskPilot drives one Windows application, fast. Start with observe (screenshot=false is often enough). Prefer selectors and element ids (fill, invoke, set_value, click_element) over raw coordinates, and batch known steps with act_batch to save round-trips. Later observes can use delta=true. Check ok / screen_changed / verified values in results; observe again only when you need new information."
)]
impl ServerHandler for DeskPilotServer {}
