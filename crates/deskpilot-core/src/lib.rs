//! DeskPilot core: a fast Windows computer-use engine for AI agents.
//!
//! * `observe` = screenshot (downscaled to the model's coordinate space) +
//!   UI Automation element list of the foreground window, in one call.
//! * `act` = mouse/keyboard/UIA action, then an automatic before/after screen
//!   diff so the agent knows whether anything happened.
//!
//! All coordinates in the public API are screenshot pixels; the engine maps
//! them to physical screen pixels itself (HiDPI-safe).

pub mod ids;
pub mod input;
pub mod toolset;
pub mod types;
#[cfg(windows)]
pub mod uia;
pub mod vision;
#[cfg(windows)]
pub mod win;

use std::time::{Duration, Instant};

use anyhow::{Result, anyhow, bail};
use image::RgbaImage;

pub use types::*;

/// Actions that send real mouse/keyboard input (need the target in front).
fn is_physical(a: &Action) -> bool {
    matches!(
        a,
        Action::Click { .. }
            | Action::Type { .. }
            | Action::Key { .. }
            | Action::Scroll { .. }
            | Action::Drag { .. }
            | Action::MoveMouse { .. }
            | Action::MouseDown
            | Action::MouseUp
            // Changing the foreground window is real desktop input too.
            | Action::FocusWindow { .. }
    )
}

fn validate_scoped_action(action: &Action) -> Result<()> {
    match action {
        Action::FocusWindow { .. } => bail!("the session is pinned to one window"),
        Action::MouseDown | Action::MouseUp => {
            bail!("a scoped session requires a click or drag with explicit coordinates")
        }
        Action::Scroll { x, y, .. } if *x < 0 || *y < 0 => {
            bail!("a scoped scroll needs explicit coordinates")
        }
        Action::Key { combo, .. } if is_desktop_shortcut(combo) => {
            bail!("desktop-wide shortcuts are unavailable in a scoped session")
        }
        Action::Click {
            modifiers: Some(keys),
            ..
        } if is_desktop_shortcut(keys) => {
            bail!("desktop-wide modifiers are unavailable in a scoped session")
        }
        _ => Ok(()),
    }
}

fn is_desktop_shortcut(combo: &str) -> bool {
    let combo = combo.to_ascii_lowercase();
    let keys: Vec<_> = combo.split('+').map(str::trim).collect();
    let has = |key| keys.contains(&key);
    keys.iter().any(|key| {
        matches!(
            *key,
            "win" | "windows" | "super" | "meta" | "cmd" | "command"
        )
    }) || (has("alt") && (has("tab") || has("esc") || has("escape")))
        || ((has("ctrl") || has("control")) && (has("esc") || has("escape")))
}

/// Make the process per-monitor DPI aware so screenshots, UIA rects and mouse
/// input all use the same physical pixel space. Call before anything else.
pub fn init_dpi() {
    #[cfg(windows)]
    unsafe {
        use windows::Win32::UI::HiDpi::*;
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }
}

/// Screen geometry: maps screenshot px <-> physical px.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Geometry {
    pub origin: (i32, i32),
    pub scale: f64,
    pub width: u32,
    pub height: u32,
}

impl Geometry {
    pub fn to_physical(&self, x: i32, y: i32) -> (i32, i32) {
        (
            self.origin.0 + (x as f64 / self.scale).round() as i32,
            self.origin.1 + (y as f64 / self.scale).round() as i32,
        )
    }
    pub fn rect_to_shot(&self, r: [i32; 4]) -> [i32; 4] {
        let s = self.scale;
        [
            ((r[0] - self.origin.0) as f64 * s).round() as i32,
            ((r[1] - self.origin.1) as f64 * s).round() as i32,
            (r[2] as f64 * s).round().max(1.0) as i32,
            (r[3] as f64 * s).round().max(1.0) as i32,
        ]
    }
}

/// Restricts the engine to one application window (safety + speed).
#[derive(
    Debug, Clone, Default, PartialEq, serde::Serialize, serde::Deserialize, schemars::JsonSchema,
)]
pub struct Target {
    /// Process id of the allowed application.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pid: Option<u32>,
    /// Case-insensitive substring of the allowed window title.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title_contains: Option<String>,
    /// Exact window handle (most precise; works for windows of this process too).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hwnd: Option<isize>,
}

impl Target {
    fn matches(&self, pid: u32, title: &str) -> bool {
        self.pid.is_none_or(|p| p == pid)
            && self
                .title_contains
                .as_ref()
                .is_none_or(|t| title.to_lowercase().contains(&t.to_lowercase()))
    }

    /// xcap window of the target (kept for compatibility; note that xcap skips
    /// windows of the calling process, prefer [`Target::find_hwnd`]).
    pub fn find_window(&self) -> Result<xcap::Window> {
        let wins = xcap::Window::all().map_err(|e| anyhow!("windows: {e}"))?;
        wins.into_iter()
            .filter(|w| !w.is_minimized().unwrap_or(true))
            .filter(|w| self.matches(w.pid().unwrap_or(0), &w.title().unwrap_or_default()))
            .max_by_key(|w| w.width().unwrap_or(0) as u64 * w.height().unwrap_or(0) as u64)
            .ok_or_else(|| anyhow!("target window not found ({self:?})"))
    }

    /// HWND of the target's main visible window (own Win32 enumeration: unlike
    /// xcap it also sees windows that belong to the calling process).
    #[cfg(windows)]
    pub fn find_hwnd(&self) -> Result<isize> {
        if let Some(h) = self.hwnd {
            return Ok(h);
        }
        Ok(win::find(self.pid, self.title_contains.as_deref())?.hwnd)
    }
}

/// Thread-safe capture: full-resolution image + geometry for the model space.
pub fn capture(target: Option<&Target>, max_edge: u32) -> Result<(RgbaImage, Geometry)> {
    let (img, origin, phys) = match target {
        #[cfg(windows)]
        Some(t) => {
            let h = t.find_hwnd()?;
            let r = win::rect(h)?;
            (
                win::capture(h)?,
                (r[0], r[1]),
                (r[2].max(1) as u32, r[3].max(1) as u32),
            )
        }
        #[cfg(not(windows))]
        Some(_) => bail!("window targets need Windows"),
        None => {
            let m = Desk::primary()?;
            let img = m.capture_image().map_err(|e| anyhow!("capture: {e}"))?;
            let dims = img.dimensions();
            (img, (m.x().unwrap_or(0), m.y().unwrap_or(0)), dims)
        }
    };
    // Geometry always follows PHYSICAL pixels (what UIA rects and input use),
    // even when the captured bitmap is smaller (DPI-unaware window).
    let scale = vision::fit_scale(phys.0, phys.1, max_edge);
    let geo = Geometry {
        origin,
        scale,
        width: ((phys.0 as f64) * scale).round() as u32,
        height: ((phys.1 as f64) * scale).round() as u32,
    };
    Ok((img, geo))
}

/// PNG bytes of one process's main window only (no other screen content).
pub fn capture_window_png(pid: u32) -> Result<Vec<u8>> {
    init_dpi();
    let hwnd = Target {
        pid: Some(pid),
        ..Default::default()
    }
    .find_hwnd()?;
    capture_hwnd_png(hwnd)
}

/// PNG bytes of one window by HWND (PrintWindow; works for own-process windows).
#[cfg(windows)]
pub fn capture_hwnd_png(hwnd: isize) -> Result<Vec<u8>> {
    init_dpi();
    let img = win::capture(hwnd)?;
    let mut buf = std::io::Cursor::new(Vec::new());
    img.write_to(&mut buf, image::ImageFormat::Png)?;
    Ok(buf.into_inner())
}

/// (pid, title) of the current foreground window.
pub fn foreground_window() -> Option<(u32, String)> {
    #[cfg(windows)]
    unsafe {
        use windows::Win32::UI::WindowsAndMessaging::*;
        let hwnd = GetForegroundWindow();
        if hwnd.0.is_null() {
            return None;
        }
        let mut pid = 0u32;
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
        let mut buf = [0u16; 512];
        let n = GetWindowTextW(hwnd, &mut buf);
        return Some((pid, String::from_utf16_lossy(&buf[..n.max(0) as usize])));
    }
    #[allow(unreachable_code)]
    None
}

pub struct Desk {
    /// When set, every observation and action is limited to this app's window.
    pub target: Option<Target>,
    input: input::Input,
    #[cfg(windows)]
    uia: uia::Uia,
    #[cfg(windows)]
    last: Option<uia::Snapshot>,
    ids: ids::IdMap,
    /// Element list the agent saw at its last observe (delta baseline).
    prev: Vec<Element>,
    font: Option<ab_glyph::FontVec>,
    geo: Option<Geometry>,
    /// Max screenshot edge (default 1280).
    pub max_edge: u32,
    /// Refuse to type into password fields.
    pub guard_passwords: bool,
    /// Abort all actions when the mouse is in the top-left corner (fail-safe).
    pub failsafe: bool,
    /// Allow real mouse/keyboard input. When false only UIA patterns
    /// (Invoke / Value) are used: no foreground stealing, no stray clicks.
    pub allow_physical: bool,
}

impl Desk {
    pub fn new() -> Result<Self> {
        init_dpi();
        Ok(Self {
            target: None,
            input: input::Input::new()?,
            #[cfg(windows)]
            uia: uia::Uia::new()?,
            #[cfg(windows)]
            last: None,
            ids: ids::IdMap::default(),
            prev: Vec::new(),
            font: vision::load_font(),
            geo: None,
            max_edge: vision::MAX_EDGE,
            guard_passwords: true,
            failsafe: true,
            allow_physical: true,
        })
    }

    fn primary() -> Result<xcap::Monitor> {
        let mons = xcap::Monitor::all().map_err(|e| anyhow!("monitors: {e}"))?;
        let idx = mons
            .iter()
            .position(|m| m.is_primary().unwrap_or(false))
            .unwrap_or(0);
        mons.into_iter()
            .nth(idx)
            .ok_or_else(|| anyhow!("no monitor found"))
    }

    /// Capture the primary monitor (or target window) at full resolution and update geometry.
    pub fn capture_raw(&mut self) -> Result<RgbaImage> {
        let (img, geo) = capture(self.target.as_ref(), self.max_edge)?;
        self.geo = Some(geo);
        Ok(img)
    }

    /// Screenshot in model space (downscaled).
    pub fn screenshot(&mut self) -> Result<RgbaImage> {
        let raw = self.capture_raw()?;
        let g = self.geometry()?;
        Ok(vision::resize_to(&raw, g.width, g.height))
    }

    /// Switch the target window (None = whole primary screen). Clears the cached
    /// geometry, live element handles and the delta baseline; element ids stay
    /// monotonic, so ids from the previous target can never address the new one.
    pub fn set_target(&mut self, target: Option<Target>) {
        self.target = target;
        self.geo = None;
        #[cfg(windows)]
        {
            self.last = None;
        }
        self.prev.clear();
        self.ids.forget();
    }

    pub fn geometry(&mut self) -> Result<Geometry> {
        #[cfg(windows)]
        if self.geo.is_none()
            && let Some(target) = &self.target
        {
            let [x, y, w, h] = win::rect(target.find_hwnd()?)?;
            if w <= 0 || h <= 0 {
                bail!("target window has empty geometry");
            }
            let scale = vision::fit_scale(w as u32, h as u32, self.max_edge);
            self.geo = Some(Geometry {
                origin: (x, y),
                scale,
                width: (w as f64 * scale).round() as u32,
                height: (h as f64 * scale).round() as u32,
            });
        }
        if self.geo.is_none() {
            let m = Self::primary()?;
            let (w, h) = (m.width().unwrap_or(1920), m.height().unwrap_or(1080));
            let scale = vision::fit_scale(w, h, self.max_edge);
            self.geo = Some(Geometry {
                origin: (m.x().unwrap_or(0), m.y().unwrap_or(0)),
                scale,
                width: (w as f64 * scale).round() as u32,
                height: (h as f64 * scale).round() as u32,
            });
        }
        Ok(self.geo.unwrap())
    }

    /// Screenshot + UI element list of the foreground window.
    pub fn observe(&mut self, opts: &ObserveOpts) -> Result<Observation> {
        let t0 = Instant::now();
        let want_shot = opts.screenshot || opts.marks;
        let target = self.target.clone();
        let max_edge = self.max_edge;
        // Screenshot on a worker thread, UIA snapshot on this (COM) thread: in parallel.
        let (shot, raw_snap, capture_ms, uia_ms) = std::thread::scope(|s| {
            let cap = want_shot.then(|| {
                s.spawn(move || {
                    let t = Instant::now();
                    let r = capture(target.as_ref(), max_edge)
                        .map(|(img, g)| (vision::resize_to(&img, g.width, g.height), g));
                    (r, t.elapsed().as_millis() as u64)
                })
            });
            let t1 = Instant::now();
            let snap = if opts.max_elements > 0 {
                Some(self.raw_snapshot(opts.max_elements))
            } else {
                None
            };
            let uia_ms = t1.elapsed().as_millis() as u64;
            let (shot, capture_ms) = match cap {
                Some(h) => {
                    let (r, ms) = h.join().map_err(|_| anyhow!("capture thread panicked"))?;
                    (Some(r?), ms)
                }
                None => (None, 0),
            };
            anyhow::Ok((shot, snap, capture_ms, uia_ms))
        })?;
        let shot = match shot {
            Some((img, g)) => {
                self.geo = Some(g);
                Some(img)
            }
            None => {
                self.geo = None;
                None
            }
        };
        let geo = self.geometry()?;
        #[allow(unused_mut)]
        let mut elements: Vec<Element> = Vec::new();
        #[allow(unused_mut)]
        let mut title = String::new();
        if let Some(snap) = raw_snap {
            (title, elements) = self.finish_snapshot(snap?, geo);
        }
        let total_elements = elements.len();
        let mut removed = Vec::new();
        let is_delta = opts.delta && !self.prev.is_empty();
        let full = elements.clone();
        if is_delta {
            let (changed, gone) = ids::delta(&self.prev, &elements);
            removed = gone;
            elements = changed;
        }
        self.prev = full.clone();

        let png_b64 = match shot {
            Some(mut img) => {
                if opts.marks {
                    vision::draw_marks(&mut img, &full, self.font.as_ref());
                }
                Some(vision::png_b64(&img)?)
            }
            None => None,
        };
        Ok(Observation {
            png_b64,
            width: geo.width,
            height: geo.height,
            scale: geo.scale,
            window_title: title,
            elements,
            removed,
            is_delta,
            total_elements,
            capture_ms,
            uia_ms,
            elapsed_ms: t0.elapsed().as_millis() as u64,
        })
    }

    /// Crop of the screenshot for a toolset `zoom`: region [x0,y0,x1,y1] in
    /// screenshot px, returned at full physical resolution (PNG base64).
    pub fn zoom_png_b64(&mut self, region: [i32; 4]) -> Result<String> {
        let raw = self.capture_raw()?;
        let g = self.geometry()?;
        let k = raw.width() as f64 / g.width.max(1) as f64;
        // Normalize: any corner order, clamp to the image, never underflow.
        let px = |v: i32| (v.max(0) as f64 * k) as u32;
        let (xa, xb) = (px(region[0].min(region[2])), px(region[0].max(region[2])));
        let (ya, yb) = (px(region[1].min(region[3])), px(region[1].max(region[3])));
        let (x0, y0) = (
            xa.min(raw.width().saturating_sub(1)),
            ya.min(raw.height().saturating_sub(1)),
        );
        let (w, h) = (
            xb.min(raw.width()).saturating_sub(x0).max(1),
            yb.min(raw.height()).saturating_sub(y0).max(1),
        );
        let mut crop = image::imageops::crop_imm(&raw, x0, y0, w, h).to_image();
        let fit = vision::fit_scale(crop.width(), crop.height(), self.max_edge);
        crop = vision::downscale(&crop, fit);
        vision::png_b64(&crop)
    }

    /// Cursor position in screenshot px.
    pub fn cursor_shot(&mut self) -> Result<(i32, i32)> {
        let g = self.geometry()?;
        let (x, y) = self.input.cursor()?;
        Ok((
            ((x - g.origin.0) as f64 * g.scale).round() as i32,
            ((y - g.origin.1) as f64 * g.scale).round() as i32,
        ))
    }

    /// Execute one Claude `computer_toolset_20260801` member call.
    /// Returns (text, optional PNG base64) for the tool_result.
    pub fn run_toolset(
        &mut self,
        name: &str,
        input: &serde_json::Value,
    ) -> Result<(String, Option<String>)> {
        match toolset::parse(name, input)? {
            toolset::ToolsetCall::Screenshot => {
                let img = self.screenshot()?;
                Ok((
                    format!("{}x{}", img.width(), img.height()),
                    Some(vision::png_b64(&img)?),
                ))
            }
            toolset::ToolsetCall::Zoom(r) => Ok(("zoom".into(), Some(self.zoom_png_b64(r)?))),
            toolset::ToolsetCall::CursorPosition => {
                let (x, y) = self.cursor_shot()?;
                Ok((format!("X={x},Y={y}"), None))
            }
            toolset::ToolsetCall::HoldKey { combo, secs } => {
                if !self.allow_physical {
                    bail!("blocked: physical input is disabled (semantic-only mode)");
                }
                self.check_failsafe()?;
                self.check_target()?;
                self.input.hold(&combo, Duration::from_secs_f64(secs))?;
                Ok((format!("held {combo} {secs}s"), None))
            }
            toolset::ToolsetCall::Act(a) => {
                let r = self.act(&a)?;
                Ok((
                    format!("OK. {} (screen_changed={})", r.note, r.screen_changed),
                    None,
                ))
            }
        }
    }

    /// Fresh UIA snapshot (no screenshot): rects in screenshot px, stable ids.
    fn snap_elements(&mut self, max: usize) -> Result<(String, Vec<Element>)> {
        let geo = self.geometry()?;
        let snap = self.raw_snapshot(max)?;
        Ok(self.finish_snapshot(snap, geo))
    }

    /// UIA snapshot with physical-pixel rects.
    #[cfg(windows)]
    fn raw_snapshot(&self, max: usize) -> Result<uia::Snapshot> {
        let hwnd = match &self.target {
            Some(t) => Some(t.find_hwnd()?),
            None => None,
        };
        // UIA occasionally fails transiently ("unable to invoke any of the subscribers"): retry once.
        self.uia.snapshot(max, hwnd).or_else(|_| {
            std::thread::sleep(Duration::from_millis(30));
            self.uia.snapshot(max, hwnd)
        })
    }

    /// Convert rects to screenshot px, assign stable ids, remember live handles.
    #[cfg(windows)]
    fn finish_snapshot(
        &mut self,
        mut snap: uia::Snapshot,
        geo: Geometry,
    ) -> (String, Vec<Element>) {
        for (e, _) in snap.items.iter_mut() {
            e.rect = geo.rect_to_shot(e.rect);
        }
        let mut els: Vec<Element> = snap.items.iter().map(|(e, _)| e.clone()).collect();
        self.ids.assign(
            &mut els,
            snap.items.iter().map(|(_, handle)| {
                handle
                    .get_cached_property_value(uiautomation::types::UIProperty::RuntimeId)
                    .ok()
                    .and_then(|value| value.get_array().ok()?.try_into().ok())
            }),
        );
        for ((e, _), id) in snap.items.iter_mut().zip(els.iter().map(|e| e.id)) {
            e.id = id;
        }
        let title = snap.title.clone();
        self.last = Some(snap);
        (title, els)
    }

    #[cfg(not(windows))]
    fn raw_snapshot(&self, _max: usize) -> Result<()> {
        bail!("UI Automation needs Windows")
    }

    #[cfg(not(windows))]
    fn finish_snapshot(&mut self, _snap: (), _geo: Geometry) -> (String, Vec<Element>) {
        (String::new(), Vec::new())
    }

    /// Find an element by selector in a fresh snapshot. For input actions a
    /// matching text label resolves to the nearest edit box right of / below it.
    pub fn resolve(&mut self, selector: &str, for_input: bool) -> Result<Element> {
        let sel = Selector::parse(selector);
        let (_, els) = self.snap_elements(400)?;
        let found = sel.find(&els).cloned().ok_or_else(|| {
            let sample: Vec<String> = els
                .iter()
                .take(25)
                .map(|e| format!("{}:{}", e.role, e.name))
                .collect();
            anyhow!(
                "no element matches \"{selector}\". Some elements: {}",
                sample.join(", ")
            )
        })?;
        if for_input && found.role == "Text" && sel.role.is_none() {
            let (lx, ly) = (
                found.rect[0] + found.rect[2],
                found.rect[1] + found.rect[3] / 2,
            );
            let edit = els
                .iter()
                .filter(|e| matches!(e.role.as_str(), "Edit" | "ComboBox" | "Document"))
                .filter(|e| {
                    e.rect[0] + 4 >= found.rect[0] && e.rect[1] + e.rect[3] >= found.rect[1]
                })
                .min_by_key(|e| {
                    let (cx, cy) = (e.rect[0], e.rect[1] + e.rect[3] / 2);
                    ((cx - lx).abs() + 2 * (cy - ly).abs()) as i64
                });
            if let Some(e) = edit {
                return Ok(e.clone());
            }
        }
        Ok(found)
    }

    /// Full name and current value of an element (no truncation), by selector or "id:N".
    pub fn read(&mut self, selector: &str) -> Result<String> {
        let e = match selector
            .strip_prefix("id:")
            .and_then(|n| n.trim().parse::<u32>().ok())
        {
            Some(id) => self
                .prev
                .iter()
                .find(|e| e.id == id)
                .cloned()
                .ok_or_else(|| anyhow!("no element {id}"))?,
            None => self.resolve(selector, false)?,
        };
        #[cfg(windows)]
        let live = self
            .last
            .as_ref()
            .and_then(|s| s.items.iter().find(|(x, _)| x.id == e.id))
            .and_then(|(_, el)| uia::Uia::read_value(el));
        #[cfg(not(windows))]
        let live: Option<String> = None;
        if e.is_password {
            return Ok(format!(
                "[{}] {} \"{}\" (password field: value hidden)",
                e.id, e.role, e.name
            ));
        }
        let value = live.or(e.value.clone()).unwrap_or_default();
        Ok(format!("[{}] {} \"{}\"\n{}", e.id, e.role, e.name, value))
    }

    /// Run several actions in ONE call (one model round-trip), verifying each.
    /// Stops at the first failure when `stop_on_error` is set.
    pub fn act_batch(&mut self, actions: &[Action], stop_on_error: bool) -> BatchResult {
        let t0 = Instant::now();
        let mut steps = Vec::with_capacity(actions.len());
        let mut completed = 0;
        for (index, a) in actions.iter().enumerate() {
            match self.act(a) {
                Ok(r) => {
                    completed += 1;
                    steps.push(StepResult {
                        index,
                        action: a.clone(),
                        ok: true,
                        result: Some(r),
                        error: None,
                    });
                }
                Err(e) => {
                    steps.push(StepResult {
                        index,
                        action: a.clone(),
                        ok: false,
                        result: None,
                        error: Some(format!("{e:#}")),
                    });
                    if stop_on_error {
                        break;
                    }
                }
            }
        }
        BatchResult {
            completed,
            total: actions.len(),
            ok: completed == actions.len(),
            steps,
            elapsed_ms: t0.elapsed().as_millis() as u64,
        }
    }

    fn check_failsafe(&self) -> Result<()> {
        if self.failsafe
            && let Ok((x, y)) = self.input.cursor()
            && x <= 2
            && y <= 2
        {
            bail!("fail-safe: mouse is in the top-left corner, actions are blocked");
        }
        Ok(())
    }

    /// With a target set, make sure the target window is in front before acting.
    fn check_target(&mut self) -> Result<()> {
        let Some(t) = self.target.clone() else {
            return Ok(());
        };
        let ok = |t: &Target| match t.hwnd {
            #[cfg(windows)]
            Some(h) => unsafe {
                windows::Win32::UI::WindowsAndMessaging::GetForegroundWindow().0 as isize == h
            },
            #[cfg(not(windows))]
            Some(_) => false,
            None => foreground_window().is_some_and(|(pid, title)| t.matches(pid, &title)),
        };
        if ok(&t) {
            return Ok(());
        }
        #[cfg(windows)]
        if let Ok(h) = t.find_hwnd()
            && win::bring_to_front(h)
        {
            // Let the window process activation before input arrives.
            std::thread::sleep(Duration::from_millis(60));
        }
        if ok(&t) {
            return Ok(());
        }
        let fg = foreground_window()
            .map(|(p, n)| format!("pid {p} \"{n}\""))
            .unwrap_or_default();
        bail!("blocked: foreground window is {fg}, not the allowed target {t:?}")
    }

    #[cfg(windows)]
    fn element(&self, id: u32) -> Result<&(Element, uiautomation::core::UIElement)> {
        let snap = self
            .last
            .as_ref()
            .ok_or_else(|| anyhow!("call observe first: no element list yet"))?;
        snap.items.iter().find(|(e, _)| e.id == id).ok_or_else(|| {
            anyhow!(
                "element {id} not found in last observation ({} elements)",
                snap.items.len()
            )
        })
    }

    /// Perform an action and verify it by diffing the screen before and after.
    pub fn act(&mut self, action: &Action) -> Result<ActResult> {
        let t0 = Instant::now();
        if self.target.is_some() {
            validate_scoped_action(action)?;
        }
        self.check_failsafe()?;
        // Semantic actions (UIA Invoke/Value) work on a background window: no
        // foreground check or refocus; they check it themselves before any mouse fallback.
        if is_physical(action) {
            if !self.allow_physical {
                bail!(
                    "blocked: physical input is disabled (semantic-only mode); use invoke / fill / set_value / click_element"
                );
            }
            self.check_target()?;
        }
        // Fill / SetValue verify by reading the value back; WaitFor verifies itself.
        let verify = is_physical(action)
            && !matches!(action, Action::Wait { .. } | Action::MoveMouse { .. });
        let before = if verify {
            Some(vision::thumb(&self.screenshot()?))
        } else {
            None
        };
        let note = self.perform(action)?;
        // A UIA-verified result needs no pixel check.
        let mut res = ActResult {
            ok: true,
            note,
            ..Default::default()
        };
        if let Some(before) = before {
            // Give the UI time to repaint; poll until something changes (max ~600 ms).
            let mut d = vision::Diff {
                ratio: 0.0,
                bbox: None,
            };
            for wait in [60u64, 120, 180, 240] {
                std::thread::sleep(Duration::from_millis(wait));
                let after = vision::thumb(&self.screenshot()?);
                d = vision::diff(&before, &after);
                if d.ratio > 0.0005 {
                    break;
                }
            }
            res.diff_ratio = d.ratio;
            res.screen_changed = d.ratio > 0.0005;
            res.changed_rect = d.bbox.map(|b| {
                [
                    b[0] as i32 * 4,
                    b[1] as i32 * 4,
                    b[2] as i32 * 4,
                    b[3] as i32 * 4,
                ]
            });
            if !res.screen_changed {
                bail!("could not verify the action: the target window did not visibly change");
            }
        }
        res.elapsed_ms = t0.elapsed().as_millis() as u64;
        Ok(res)
    }

    fn perform(&mut self, action: &Action) -> Result<String> {
        let geo = self.geometry()?;
        if self.target.is_some() {
            let pts: Vec<(i32, i32)> = match action {
                Action::Click { x, y, .. } | Action::MoveMouse { x, y } => vec![(*x, *y)],
                Action::Scroll { x, y, .. } if *x >= 0 && *y >= 0 => vec![(*x, *y)],
                Action::Drag { from, to } => vec![(from[0], from[1]), (to[0], to[1])],
                _ => vec![],
            };
            for (x, y) in pts {
                if x < 0 || y < 0 || x >= geo.width as i32 || y >= geo.height as i32 {
                    bail!(
                        "blocked: ({x},{y}) is outside the target window ({}x{})",
                        geo.width,
                        geo.height
                    );
                }
                #[cfg(windows)]
                if let Some(target) = &self.target {
                    let (px, py) = geo.to_physical(x, y);
                    if !win::owns_point(target.find_hwnd()?, px, py) {
                        bail!("point ({x},{y}) is covered by a different window");
                    }
                }
            }
        }
        match action {
            Action::Click {
                x,
                y,
                button,
                count,
                modifiers,
            } => {
                let (px, py) = geo.to_physical(*x, *y);
                self.input
                    .click(px, py, *button, *count, modifiers.as_deref())?;
                Ok(format!("clicked {button:?} x{count} at ({x},{y})"))
            }
            Action::ClickElement { id } => self.click_element(*id),
            Action::SetValue { id, text } => self.set_value(*id, text),
            Action::Type { text } => {
                self.guard_focused_password()?;
                self.input.text(text)?;
                Ok(format!("typed {} chars", text.chars().count()))
            }
            Action::Key { combo, repeat } => {
                self.guard_focused_password()?;
                self.input.combo(combo, *repeat)?;
                Ok(format!("pressed {combo} x{repeat}"))
            }
            Action::Scroll { x, y, dir, amount } => {
                // Negative coordinates = scroll where the pointer already is.
                let (px, py) = if *x < 0 || *y < 0 {
                    self.input.cursor()?
                } else {
                    geo.to_physical(*x, *y)
                };
                self.input.scroll(px, py, *dir, *amount)?;
                Ok(format!("scrolled {dir:?} {amount} at ({x},{y})"))
            }
            Action::Drag { from, to } => {
                let f = geo.to_physical(from[0], from[1]);
                let t = geo.to_physical(to[0], to[1]);
                self.input.drag(f, t)?;
                Ok(format!("dragged {from:?} -> {to:?}"))
            }
            Action::MoveMouse { x, y } => {
                let (px, py) = geo.to_physical(*x, *y);
                self.input.move_to(px, py)?;
                Ok(format!("moved to ({x},{y})"))
            }
            Action::MouseDown => self.input.button(true).map(|_| "mouse down".into()),
            Action::MouseUp => self.input.button(false).map(|_| "mouse up".into()),
            Action::Wait { ms } => {
                std::thread::sleep(Duration::from_millis((*ms).min(300_000)));
                Ok(format!("waited {ms} ms"))
            }
            Action::Invoke { selector } => {
                let e = self.resolve(selector, false)?;
                self.click_element(e.id)
            }
            Action::Fill { selector, text } => {
                let e = self.resolve(selector, true)?;
                self.set_value(e.id, text)
            }
            Action::WaitFor {
                selector,
                timeout_ms,
                gone,
            } => {
                let sel = Selector::parse(selector);
                let t = Instant::now();
                loop {
                    let (_, els) = self.snap_elements(400)?;
                    let present = sel.find(&els).is_some();
                    if present != *gone {
                        let what = if *gone { "disappeared" } else { "appeared" };
                        return Ok(format!(
                            "\"{selector}\" {what} after {} ms",
                            t.elapsed().as_millis()
                        ));
                    }
                    if t.elapsed().as_millis() as u64 >= (*timeout_ms).min(120_000) {
                        bail!(
                            "timeout: \"{selector}\" did not {} within {timeout_ms} ms",
                            if *gone { "disappear" } else { "appear" }
                        );
                    }
                    std::thread::sleep(Duration::from_millis(50));
                }
            }
            Action::FocusWindow { title_contains } => {
                #[cfg(windows)]
                {
                    let name = self.uia.focus_window(title_contains)?;
                    Ok(format!("focused window \"{name}\""))
                }
                #[cfg(not(windows))]
                bail!("focus_window needs Windows ({title_contains})")
            }
        }
    }

    #[cfg(windows)]
    fn click_element(&mut self, id: u32) -> Result<String> {
        let (e, el) = self.element(id)?;
        let (e, el) = (e.clone(), el.clone());
        if !e.enabled {
            bail!("element {id} ({} \"{}\") is disabled", e.role, e.name);
        }
        if matches!(
            e.role.as_str(),
            "Button" | "MenuItem" | "Hyperlink" | "SplitButton"
        ) && uia::Uia::invoke(&el)
        {
            return Ok(format!("invoked {} \"{}\" via UIA", e.role, e.name));
        }
        if !self.allow_physical || self.target.is_some() {
            bail!(
                "element {id} ({} \"{}\") has no UIA Invoke pattern; use an explicit point when physical input is enabled",
                e.role,
                e.name
            );
        }
        self.check_target()?;
        let before = vision::thumb(&self.screenshot()?);
        let (cx, cy) = e.center();
        let (px, py) = self.geometry()?.to_physical(cx, cy);
        self.input.click(px, py, MouseButton::Left, 1, None)?;
        std::thread::sleep(Duration::from_millis(120));
        let d = vision::diff(&before, &vision::thumb(&self.screenshot()?));
        if d.ratio <= 0.0005 {
            bail!("could not verify the click: the target window did not visibly change");
        }
        Ok(format!(
            "clicked {} \"{}\" at ({cx},{cy}) (verified: screen changed)",
            e.role, e.name
        ))
    }

    #[cfg(not(windows))]
    fn click_element(&mut self, id: u32) -> Result<String> {
        bail!("click_element needs Windows UI Automation (id {id})")
    }

    #[cfg(windows)]
    fn set_value(&mut self, id: u32, text: &str) -> Result<String> {
        let (e, el) = self.element(id)?;
        let (e, el) = (e.clone(), el.clone());
        if e.is_password && self.guard_passwords {
            bail!("refusing to fill password field {id}: password entry must be done by a human");
        }
        if uia::Uia::set_value(&el, text) && uia::Uia::read_value(&el).as_deref() == Some(text) {
            return Ok(format!(
                "set {} \"{}\" = {:?} (verified via UIA)",
                e.role, e.name, text
            ));
        }
        // Fallback: focus, select all, type (needs the target in front).
        if !self.allow_physical || self.target.is_some() {
            bail!(
                "could not verify element {id} ({} \"{}\") through UIA ValuePattern",
                e.role,
                e.name
            );
        }
        self.check_target()?;
        uia::Uia::focus(&el);
        let (cx, cy) = e.center();
        let (px, py) = self.geometry()?.to_physical(cx, cy);
        self.input.click(px, py, MouseButton::Left, 1, None)?;
        self.input.combo("ctrl+a", 1)?;
        self.input.text(text)?;
        if uia::Uia::read_value(&el).as_deref() == Some(text) {
            Ok(format!("typed into {} \"{}\" (verified)", e.role, e.name))
        } else {
            bail!("could not verify the new value of element {id}")
        }
    }

    #[cfg(not(windows))]
    fn set_value(&mut self, id: u32, _text: &str) -> Result<String> {
        bail!("set_value needs Windows UI Automation (id {id})")
    }

    fn guard_focused_password(&self) -> Result<()> {
        #[cfg(windows)]
        if self.guard_passwords {
            let password = uiautomation::core::UIAutomation::new_direct()
                .and_then(|automation| automation.get_focused_element())
                .and_then(|element| element.is_password());
            match password {
                Ok(true) => bail!("keyboard input is unavailable in a password field"),
                // Fail closed: if UIA cannot tell whether the focused field is a
                // password box, do not send keystrokes into it.
                Err(_) => bail!("could not verify the focused field; refusing keyboard input"),
                Ok(false) => {}
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scoped_input_cannot_search_other_windows_or_use_an_unbound_cursor() {
        assert!(
            validate_scoped_action(&Action::FocusWindow {
                title_contains: "A different window".into(),
            })
            .is_err()
        );
        assert!(validate_scoped_action(&Action::MouseDown).is_err());
        assert!(validate_scoped_action(&Action::MouseUp).is_err());
        assert!(
            validate_scoped_action(&Action::Scroll {
                x: -1,
                y: -1,
                dir: ScrollDir::Down,
                amount: 1,
            })
            .is_err()
        );
        assert!(
            validate_scoped_action(&Action::Key {
                combo: "Alt + Tab".into(),
                repeat: 1,
            })
            .is_err()
        );
        assert!(
            validate_scoped_action(&Action::Key {
                combo: "Ctrl+A".into(),
                repeat: 1,
            })
            .is_ok()
        );
    }

    #[test]
    fn geometry_roundtrip() {
        let g = Geometry {
            origin: (0, 0),
            scale: 0.5,
            width: 1280,
            height: 720,
        };
        assert_eq!(g.to_physical(640, 360), (1280, 720));
        assert_eq!(g.rect_to_shot([200, 100, 40, 20]), [100, 50, 20, 10]);
        let g2 = Geometry {
            origin: (-1920, 0),
            scale: 1.0,
            width: 1920,
            height: 1080,
        };
        assert_eq!(g2.to_physical(10, 10), (-1910, 10));
    }

    #[test]
    fn action_json_matches_contract() {
        let a: Action = serde_json::from_str(r#"{"action":"click","x":5,"y":6}"#).unwrap();
        assert_eq!(
            a,
            Action::Click {
                x: 5,
                y: 6,
                button: MouseButton::Left,
                count: 1,
                modifiers: None
            }
        );
        let k: Action = serde_json::from_str(r#"{"action":"key","combo":"ctrl+s"}"#).unwrap();
        assert_eq!(
            k,
            Action::Key {
                combo: "ctrl+s".into(),
                repeat: 1
            }
        );
    }
}
