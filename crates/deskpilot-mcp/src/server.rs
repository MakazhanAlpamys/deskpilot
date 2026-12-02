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
use std::sync::Mutex;

/// Fixed set of launchable apps, mapped to literal executable paths (no shell).
fn app_path(name: &str) -> Option<std::path::PathBuf> {
    let root = std::env::var_os("SystemRoot")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| r"C:\Windows".into());
    let local_app_data = std::env::var_os("LOCALAPPDATA").map(std::path::PathBuf::from);
    app_path_for(name, &root, local_app_data.as_deref())
}

fn app_path_for(
    name: &str,
    root: &std::path::Path,
    local_app_data: Option<&std::path::Path>,
) -> Option<std::path::PathBuf> {
    let sys32 = root.join("System32");
    let p = match name.to_ascii_lowercase().as_str() {
        "calc" | "calculator" => sys32.join("calc.exe"),
        "notepad" => sys32.join("notepad.exe"),
        "paint" | "mspaint" => {
            let legacy = sys32.join("mspaint.exe");
            if legacy.is_file() {
                legacy
            } else {
                local_app_data
                    .filter(|directory| directory.is_absolute())
                    .map(|directory| directory.join("Microsoft/WindowsApps/mspaint.exe"))
                    .filter(|alias| alias.is_file())
                    .unwrap_or(legacy)
            }
        }
        "explorer" => root.join("explorer.exe"),
        _ => return None,
    };
    Some(p)
}

#[cfg(test)]
mod launch_tests {
    use super::app_path_for;
    use std::{fs, time::SystemTime};

    #[test]
    fn paint_uses_its_app_execution_alias_when_system32_is_missing() -> std::io::Result<()> {
        let stamp = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = std::env::temp_dir().join(format!(
            "deskpilot-paint-test-{}-{stamp}",
            std::process::id()
        ));
        let system = root.join("System32");
        let publisher = root.join("Microsoft");
        let windows_apps = publisher.join("WindowsApps");
        fs::create_dir_all(&system)?;
        fs::create_dir_all(&windows_apps)?;
        let alias = windows_apps.join("mspaint.exe");
        let legacy = system.join("mspaint.exe");
        fs::File::create(&alias)?;
        let alias_choice = app_path_for("paint", &root, Some(&root));
        fs::File::create(&legacy)?;
        let legacy_choice = app_path_for("mspaint", &root, Some(&root));
        fs::remove_file(&alias)?;
        fs::remove_file(&legacy)?;
        for path in [&windows_apps, &publisher, &system, &root] {
            fs::remove_dir(path)?;
        }
        assert_eq!(alias_choice, Some(alias));
        assert_eq!(legacy_choice, Some(legacy));
        assert_eq!(app_path_for(r"C:\other.exe", &root, Some(&root)), None);
        Ok(())
    }
}

/// Which windows the agent may use.
#[derive(Debug, Clone)]
pub enum Scope {
    /// Only these exact window handles (granted by the user at startup), each
    /// with the process id that owned it then (detects recycled handles).
    Granted(Vec<(isize, u32)>),
    /// The whole computer: every visible window, plus `launch`.
    Desktop,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct SelectWindowParams {
    /// Window handle from the `windows` tool. In --desktop mode, 0 = whole screen.
    pub hwnd: i64,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct LaunchParams {
    /// One of the allowed apps: "calc", "notepad", "paint", "explorer".
    pub program: String,
}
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
    scope: Arc<Scope>,
    /// (hwnd, expected owner pid) of the current target; hwnd 0 = whole screen.
    current: Arc<Mutex<(isize, u32)>>,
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
    pub fn new(desk: DeskWorker, journal: Journal, scope: Scope, current: (isize, u32)) -> Self {
        Self {
            journal: Arc::new(journal),
            scope: Arc::new(scope),
            current: Arc::new(Mutex::new(current)),
            desk,
            tool_router: Self::tool_router(),
        }
    }

    /// The current target must still be the same window: same handle, still a
    /// window, still owned by the process that owned it when it was granted.
    fn check_owner((hwnd, pid): (isize, u32)) -> anyhow::Result<()> {
        if hwnd == 0 {
            return Ok(());
        }
        match deskpilot_core::win::owner(hwnd) {
            Some(p) if p == pid => Ok(()),
            Some(p) => anyhow::bail!(
                "target window {hwnd} now belongs to another process ({p}, expected {pid}); the handle was recycled. Call windows / select_window"
            ),
            None => anyhow::bail!("target window {hwnd} was closed. Call windows / select_window"),
        }
    }

    async fn scoped_call<R, F>(&self, work: F) -> anyhow::Result<R>
    where
        R: Send + 'static,
        F: FnOnce(&mut deskpilot_core::Desk) -> anyhow::Result<R> + Send + 'static,
    {
        let current = Arc::clone(&self.current);
        self.desk
            .call(move |desk| {
                let target = *current.lock().unwrap_or_else(|e| e.into_inner());
                Self::check_owner(target)?;
                work(desk)
            })
            .await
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
        match self.scoped_call(move |desk| desk.act(&action)).await {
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
        description = "List the windows you may use (hwnd, pid, title; * = current target). Call select_window with an hwnd to work in that window."
    )]
    async fn windows(&self) -> CallToolResult {
        self.tracked("windows", async move {
            let current = self.current.lock().unwrap_or_else(|e| e.into_inner()).0;
            let all = deskpilot_core::win::windows();
            let mut out = String::new();
            match &*self.scope {
                Scope::Desktop => {
                    out.push_str(&format!(
                        "{} hwnd=0 whole screen (foreground window)\n",
                        if current == 0 { "*" } else { " " }
                    ));
                    for w in all.iter().filter(|w| !w.title.trim().is_empty()) {
                        let mark = if w.hwnd == current { "*" } else { " " };
                        out.push_str(&format!(
                            "{mark} hwnd={} pid={} \"{}\"\n",
                            w.hwnd, w.pid, w.title
                        ));
                    }
                }
                Scope::Granted(list) => {
                    for (h, pid) in list {
                        let mark = if *h == current { "*" } else { " " };
                        match all.iter().find(|w| w.hwnd == *h && w.pid == *pid) {
                            Some(w) => out.push_str(&format!(
                                "{mark} hwnd={h} pid={} \"{}\"\n",
                                w.pid, w.title
                            )),
                            None => {
                                out.push_str(&format!("{mark} hwnd={h} (closed or minimized)\n"))
                            }
                        }
                    }
                }
            }
            CallToolResult::success(vec![ContentBlock::text(out)])
        })
        .await
    }

    #[tool(
        description = "Make another granted window the target of observe and all actions (hwnd from `windows`). Element ids from the previous window become invalid; observe again."
    )]
    async fn select_window(&self, Parameters(p): Parameters<SelectWindowParams>) -> CallToolResult {
        self.tracked("select_window", async move {
            let hwnd = p.hwnd as isize;
            let live = deskpilot_core::win::owner(hwnd);
            let expected: Option<u32> = match &*self.scope {
                Scope::Desktop if hwnd == 0 => Some(0),
                Scope::Desktop => deskpilot_core::win::windows().iter().find(|w| w.hwnd == hwnd).map(|w| w.pid),
                Scope::Granted(list) => list.iter().find(|(h, _)| *h == hwnd).map(|(_, p)| *p),
            };
            let Some(expected) = expected else {
                return error_result(anyhow::anyhow!(
                    "window {hwnd} is not granted to this session; call windows for the allowed list"
                ));
            };
            if hwnd != 0 && live != Some(expected) {
                return error_result(anyhow::anyhow!(
                    "window {hwnd} was closed or its handle now belongs to another process; call windows"
                ));
            }
            let target = (hwnd != 0).then(|| deskpilot_core::Target { hwnd: Some(hwnd), ..Default::default() });
            let current = Arc::clone(&self.current);
            match self
                .desk
                .call(move |desk| {
                    Self::check_owner((hwnd, expected))?;
                    desk.set_target(target);
                    *current.lock().unwrap_or_else(|e| e.into_inner()) = (hwnd, expected);
                    Ok(())
                })
                .await
            {
                Ok(()) => {
                    let what = if hwnd == 0 { "whole screen".to_string() } else { format!("window {hwnd}") };
                    CallToolResult::success(vec![ContentBlock::text(format!("target = {what}; observe to see it"))])
                }
                Err(e) => error_result(e),
            }
        })
        .await
    }

    #[tool(
        description = "Start a standard Windows app (only in --desktop mode): one of \"calc\", \"notepad\", \"paint\", \"explorer\". No shell, paths, URLs or arguments. Then call windows and select_window."
    )]
    async fn launch(&self, Parameters(p): Parameters<LaunchParams>) -> CallToolResult {
        self.tracked("launch", async move {
            if !matches!(&*self.scope, Scope::Desktop) {
                return error_result(anyhow::anyhow!(
                    "launch is only available in --desktop mode"
                ));
            }
            let program = p.program.trim().to_string();
            if program.is_empty() {
                return error_result(anyhow::anyhow!("program is empty"));
            }
            let Some(exe) = app_path(&program) else {
            return error_result(anyhow::anyhow!(
                "\"{program}\" is not an allowed app; use one of: calc, notepad, paint, explorer"
            ));
        };
        let mut cmd = std::process::Command::new(&exe);
        cmd.stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null());
        #[cfg(windows)]
        if std::env::var("DESKPILOT_PRESERVE_LAUNCHED_APPS").is_ok_and(|v| v == "1") {
            use std::os::windows::process::CommandExt;
            // CREATE_BREAKAWAY_FROM_JOB: the app outlives the agent's job object.
            cmd.creation_flags(0x0100_0000);
        }
        match cmd.spawn() {
                Ok(_) => CallToolResult::success(vec![ContentBlock::text(format!(
                    "started \"{program}\"; use wait_for or windows, then select_window"
                ))]),
                Err(e) => error_result(anyhow::anyhow!("could not start {program}: {e}")),
            }
        })
        .await
    }

    #[tool(
        description = "Observe the target application. Returns the numbered UI element list (id, role, name, value, rect x,y,w,h in screenshot pixels) and, unless screenshot is false, a PNG screenshot. Ids are STABLE across observes while an element stays on screen. To save tokens: pass screenshot=false when the element list is enough, and delta=true to get only elements that appeared/changed plus removed ids since your previous observe. Coordinates in every tool are screenshot pixels from this output."
    )]
    async fn observe(&self, Parameters(opts): Parameters<ObserveOpts>) -> CallToolResult {
        self.tracked("observe", async move {
            match self.scoped_call(move |desk| desk.observe(&opts)).await {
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
                .scoped_call(move |desk| Ok(desk.act_batch(&p.actions, stop)))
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
            match self.scoped_call(move |desk| desk.read(&p.selector)).await {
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
        description = "Click at screenshot-pixel (x, y) from a fresh observe when physical input is enabled. Prefer click_element for buttons, menu items and links. Observe again after opening a menu or expanding a tree, because controls can move. button: left (default), right or middle. count: 2 for a double-click. modifiers: keys held during the click, e.g. ctrl or ctrl+shift. Verify the expected UI state after the click."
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
        description = "Invoke a button, menu item, link or split button by id through UI Automation. Observe again if the element id is stale. With a window selected, use click with fresh coordinates if Invoke is unavailable and physical input is enabled. Physical fallback within click_element is available in desktop mode before selecting a window. Verify the expected UI state after acting."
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
    instructions = "DeskPilot controls Windows applications. Use windows and select_window to switch among available targets. Start with observe (screenshot=false is often enough). Prefer semantic actions (fill, invoke, set_value, click_element) where supported. Batch steps when controls and their locations will stay valid. Later observes can use delta=true. After a menu opens or a tree expands, refresh before clicking a moved control. Verify the expected result with a fresh observation."
)]
impl ServerHandler for DeskPilotServer {}
