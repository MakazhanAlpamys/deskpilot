use crate::runner::{self, AgentEvent, AgentRun};
use anyhow::{Context, Result};
use deskpilot_core::win::{WinInfo, windows};
use std::cell::{Cell, RefCell};
use std::ffi::c_void;
use std::io;
use std::ptr::{null, null_mut};
use std::sync::mpsc::{self, Receiver, TryRecvError};
use windows_sys::Win32::Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows_sys::Win32::Graphics::Gdi::{
    CLEARTYPE_QUALITY, CreateFontW, CreateSolidBrush, DC_BRUSH, DC_PEN, DEFAULT_CHARSET, DT_CENTER,
    DT_END_ELLIPSIS, DT_NOPREFIX, DT_SINGLELINE, DT_VCENTER, DeleteObject, DrawTextW, FillRect,
    GetStockObject, HBRUSH, HDC, HFONT, InvalidateRect, RoundRect, SelectObject, SetBkColor,
    SetBkMode, SetDCBrushColor, SetDCPenColor, SetTextColor, TRANSPARENT,
};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::Controls::{
    DRAWITEMSTRUCT, EM_SCROLLCARET, EM_SETSEL, ODS_DISABLED, ODS_FOCUS, ODS_SELECTED,
};
use windows_sys::Win32::UI::HiDpi::{
    AdjustWindowRectExForDpi, DPI_AWARENESS_CONTEXT_SYSTEM_AWARE, GetDpiForSystem,
    SetThreadDpiAwarenessContext,
};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{EnableWindow, SetFocus};
use windows_sys::Win32::UI::WindowsAndMessaging::*;

const WIDTH: i32 = 930;
const HEIGHT: i32 = 588;
const TITLE: &str = "DeskPilot | Управление приложениями Windows";
const ENTIRE_DESKTOP: &str = "Весь рабочий стол";
const TIMER: usize = 1;
const WINDOW_LIST: i32 = 210;
const REFRESH: i32 = 211;
const PROMPT: i32 = 220;
const PHYSICAL: i32 = 225;
const RUN: i32 = 230;
const STOP: i32 = 231;
const LOG: i32 = 240;
const PHASE: i32 = 250;
const FOOTER: i32 = 251;

const PAPER: u32 = color(0xF0F3F8);
const WHITE: u32 = color(0xFFFFFF);
const INK: u32 = color(0x182840);
const MUTED: u32 = color(0x52647D);
const LINE: u32 = color(0xD8E1ED);
const ACCENT: u32 = color(0x315BC9);
const ACCENT_DARK: u32 = color(0x2548A9);
const ACCENT_LIGHT: u32 = color(0xEAF0FE);
const LOG_SURFACE: u32 = color(0xF6F8FC);
const SUCCESS: u32 = color(0x1B674D);
const SUCCESS_BG: u32 = color(0xE7F5EF);
const ALERT: u32 = color(0x9A413B);
const ALERT_BG: u32 = color(0xFCF0EE);

pub fn run() -> Result<()> {
    let system_dpi = unsafe {
        SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_SYSTEM_AWARE);
        GetDpiForSystem().max(96)
    };
    let style = WS_CAPTION | WS_SYSMENU | WS_MINIMIZEBOX | WS_CLIPCHILDREN;
    let mut work = RECT::default();
    let has_work_area = unsafe {
        SystemParametersInfoW(SPI_GETWORKAREA, 0, (&mut work as *mut RECT).cast(), 0) != 0
    };
    let dpi = if has_work_area {
        let mut chrome = RECT::default();
        unsafe { AdjustWindowRectExForDpi(&mut chrome, style, 0, 0, system_dpi) };
        let available_w = (work.right - work.left - chrome.right + chrome.left).max(1);
        let available_h = (work.bottom - work.top - chrome.bottom + chrome.top).max(1);
        (system_dpi as i32)
            .min(available_w * 96 / WIDTH)
            .min(available_h * 96 / HEIGHT)
            .max(64)
    } else {
        system_dpi as i32
    };
    let panel = Panel::new(dpi);
    let mut bounds = panel.theme.rect([0, 0, WIDTH, HEIGHT]);
    unsafe { AdjustWindowRectExForDpi(&mut bounds, style, 0, 0, system_dpi) };
    let width = bounds.right - bounds.left;
    let height = bounds.bottom - bounds.top;
    let (x, y) = if has_work_area {
        (
            work.left + (work.right - work.left - width).max(0) / 2,
            work.top + (work.bottom - work.top - height).max(0) / 2,
        )
    } else {
        (CW_USEDEFAULT, CW_USEDEFAULT)
    };

    let class = wide("DeskPilotControlPanel");
    let title = wide(TITLE);
    // The panel and its resources outlive the native window and its message loop.
    unsafe {
        let instance = GetModuleHandleW(null());
        let desc = WNDCLASSW {
            lpfnWndProc: Some(window_proc),
            hInstance: instance,
            hCursor: LoadCursorW(null_mut(), IDC_ARROW),
            lpszClassName: class.as_ptr(),
            ..Default::default()
        };
        if RegisterClassW(&desc) == 0 {
            return Err(io::Error::last_os_error()).context("Регистрация окна DeskPilot");
        }
        let window = CreateWindowExW(
            0,
            class.as_ptr(),
            title.as_ptr(),
            style,
            x,
            y,
            width,
            height,
            null_mut(),
            null_mut(),
            instance,
            (&panel as *const Panel).cast::<c_void>(),
        );
        if window.is_null() {
            return Err(io::Error::last_os_error()).context("Открытие окна DeskPilot");
        }
        if let Err(error) = panel.create_controls(window, instance) {
            DestroyWindow(window);
            return Err(error);
        }
        if SetTimer(window, TIMER, 70, None) == 0 {
            let error = io::Error::last_os_error();
            DestroyWindow(window);
            return Err(error).context("Запуск обновления интерфейса");
        }
        panel.refresh(window);
        panel.reset_log(
            window,
            "Здесь появятся действия DeskPilot и результат задачи.",
        );
        ShowWindow(window, SW_SHOW);
        SetFocus(control(window, WINDOW_LIST));

        let mut message = MSG::default();
        loop {
            match GetMessageW(&mut message, null_mut(), 0, 0) {
                -1 => {
                    let error = io::Error::last_os_error();
                    DestroyWindow(window);
                    return Err(error).context("Обработка событий DeskPilot");
                }
                0 => return Ok(()),
                _ => {
                    if IsDialogMessageW(window, &message) == 0 {
                        TranslateMessage(&message);
                        DispatchMessageW(&message);
                    }
                }
            }
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Phase {
    Idle,
    Running,
    Stopping,
    Done,
    Stopped,
    Failed,
}

impl Phase {
    fn caption(self) -> &'static str {
        match self {
            Self::Idle => "Готов к работе",
            Self::Running => "Выполняется",
            Self::Stopping => "Остановка…",
            Self::Done => "Готово",
            Self::Stopped => "Остановлено",
            Self::Failed => "Ошибка",
        }
    }

    fn colors(self) -> (u32, u32) {
        match self {
            Self::Done => (SUCCESS, SUCCESS_BG),
            Self::Failed | Self::Stopping => (ALERT, ALERT_BG),
            Self::Running => (ACCENT_DARK, ACCENT_LIGHT),
            Self::Idle | Self::Stopped => (MUTED, LOG_SURFACE),
        }
    }
}

struct Active {
    task: AgentRun,
    events: Receiver<AgentEvent>,
}

struct Panel {
    theme: Theme,
    phase: Cell<Phase>,
    closing: Cell<bool>,
    options: RefCell<Vec<WinInfo>>,
    order: RefCell<Vec<isize>>,
    physical_opt_in: Cell<bool>,
    active: RefCell<Option<Active>>,
    log: RefCell<String>,
}

impl Panel {
    fn new(dpi: i32) -> Self {
        Self {
            theme: Theme::new(dpi),
            phase: Cell::new(Phase::Idle),
            closing: Cell::new(false),
            options: RefCell::new(Vec::new()),
            order: RefCell::new(Vec::new()),
            physical_opt_in: Cell::new(false),
            active: RefCell::new(None),
            log: RefCell::new(String::new()),
        }
    }

    fn create_controls(&self, window: HWND, instance: HINSTANCE) -> Result<()> {
        let t = &self.theme;
        let layout = Layout {
            window,
            instance,
            theme: t,
        };
        for (id, text, bounds, font) in [
            (201, "DeskPilot", [79, 19, 229, 32], t.brand),
            (
                202,
                "Управление приложениями Windows",
                [80, 52, 380, 24],
                t.body,
            ),
            (212, "Окна Windows", [43, 125, 210, 30], t.heading),
            (
                213,
                "Выберите окна или весь рабочий стол.",
                [44, 287, 308, 22],
                t.small,
            ),
            (221, "Задача", [43, 313, 309, 29], t.heading),
            (241, "Ход работы", [405, 125, 446, 31], t.heading),
            (FOOTER, "", [24, 566, 879, 21], t.small),
        ] {
            layout.add("STATIC", id, text, bounds, 0x80, font)?; // SS_NOPREFIX
        }
        layout.add(
            "STATIC",
            PHASE,
            Phase::Idle.caption(),
            [745, 33, 153, 24],
            1,
            t.small,
        )?;
        layout.add(
            "LISTBOX",
            WINDOW_LIST,
            "",
            [44, 164, 310, 116],
            (LBS_NOTIFY | LBS_MULTIPLESEL | LBS_NOINTEGRALHEIGHT) as u32 | WS_VSCROLL | WS_TABSTOP,
            t.body,
        )?;
        layout.add(
            "BUTTON",
            REFRESH,
            "Обновить",
            [255, 124, 100, 30],
            BS_OWNERDRAW as u32 | WS_TABSTOP,
            t.label,
        )?;
        let edit_style =
            (ES_MULTILINE | ES_AUTOVSCROLL | ES_WANTRETURN) as u32 | WS_VSCROLL | WS_TABSTOP;
        layout.add("EDIT", PROMPT, "", [53, 351, 292, 77], edit_style, t.body)?;
        layout.add(
            "BUTTON",
            PHYSICAL,
            "Разрешить мышь и клавиатуру",
            [43, 451, 310, 29],
            BS_AUTOCHECKBOX as u32 | WS_TABSTOP,
            t.body,
        )?;
        layout.add(
            "BUTTON",
            RUN,
            "Выполнить",
            [43, 493, 174, 43],
            BS_OWNERDRAW as u32 | WS_TABSTOP,
            t.label,
        )?;
        layout.add(
            "BUTTON",
            STOP,
            "Остановить",
            [229, 493, 126, 43],
            BS_OWNERDRAW as u32 | WS_TABSTOP,
            t.label,
        )?;
        layout.add(
            "EDIT",
            LOG,
            "",
            [417, 174, 468, 355],
            edit_style | ES_READONLY as u32,
            t.body,
        )?;
        Ok(())
    }

    fn refresh(&self, window: HWND) {
        if self.active.borrow().is_some() {
            return;
        }
        self.sync_order(window);
        let mut options: Vec<_> = windows()
            .into_iter()
            .filter(|item| item.pid != std::process::id() && !item.title.trim().is_empty())
            .collect();
        options.sort_by_cached_key(|item| item.title.to_lowercase());
        options.insert(
            0,
            WinInfo {
                hwnd: 0,
                pid: 0,
                title: ENTIRE_DESKTOP.into(),
                rect: [0; 4],
            },
        );
        let list = control(window, WINDOW_LIST);
        let previously_selected: Vec<_> = {
            let order = self.order.borrow();
            let old = self.options.borrow();
            old.iter()
                .filter(|item| order.contains(&item.hwnd))
                .cloned()
                .collect()
        };
        unsafe { SendMessageW(list, LB_RESETCONTENT, 0, 0) };
        for (index, item) in options.iter().enumerate() {
            let text = wide(&item.title);
            unsafe {
                SendMessageW(list, LB_ADDSTRING, 0, text.as_ptr() as LPARAM);
                if previously_selected.iter().any(|old| same_window(old, item)) {
                    SendMessageW(list, LB_SETSEL, 1, index as LPARAM);
                }
            }
        }
        let no_applications = options.len() == 1;
        *self.options.borrow_mut() = options;
        self.sync_order(window);
        if no_applications {
            self.set_phase(
                window,
                Phase::Idle,
                "Выберите весь рабочий стол или откройте нужное приложение.",
            );
        } else {
            self.set_phase(window, Phase::Idle, "Выберите окна и опишите задачу.");
        }
        self.update_actions(window);
    }

    fn sync_order(&self, window: HWND) {
        let list = control(window, WINDOW_LIST);
        let options = self.options.borrow();
        let mut selected: Vec<_> = options
            .iter()
            .enumerate()
            .filter_map(|(index, item)| {
                (unsafe { SendMessageW(list, LB_GETSEL, index, 0) } > 0).then_some(item.hwnd)
            })
            .collect();
        let mut order = self.order.borrow_mut();
        if selected.len() > 1 && selected.contains(&0) {
            let caret = unsafe { SendMessageW(list, LB_GETCARETINDEX, 0, 0) };
            let choose_desktop = caret == 0 && !order.is_empty() && !order.contains(&0);
            unsafe {
                if choose_desktop {
                    SendMessageW(list, LB_SETSEL, 0, -1);
                    SendMessageW(list, LB_SETSEL, 1, 0);
                    selected.retain(|handle| *handle == 0);
                } else {
                    SendMessageW(list, LB_SETSEL, 0, 0);
                    selected.retain(|handle| *handle != 0);
                }
            }
        }
        order.retain(|handle| selected.contains(handle));
        for handle in selected {
            if !order.contains(&handle) {
                order.push(handle);
            }
        }
    }

    fn start(&self, window: HWND) {
        if self.active.borrow().is_some() {
            return;
        }
        self.sync_order(window);
        let prompt = get_text(control(window, PROMPT)).trim().to_owned();
        let selected: Vec<WinInfo> = {
            let options = self.options.borrow();
            self.order
                .borrow()
                .iter()
                .filter_map(|handle| options.iter().find(|item| item.hwnd == *handle).cloned())
                .collect()
        };
        if prompt.is_empty() || selected.is_empty() {
            self.update_actions(window);
            return;
        }
        let desktop_mode = selected[0].hwnd == 0;
        let current = windows();
        if !desktop_mode
            && selected
                .iter()
                .any(|old| !current.iter().any(|new| same_window(old, new)))
        {
            self.set_phase(
                window,
                Phase::Failed,
                "Выбранное окно изменилось. Обновите список и выберите его снова.",
            );
            return;
        }

        let physical = desktop_mode
            || unsafe { SendMessageW(control(window, PHYSICAL), BM_GETCHECK, 0, 0) == 1 };
        let targets = selected
            .iter()
            .map(|item| (item.hwnd, item.title.clone()))
            .collect();
        let (updates, events) = mpsc::channel();
        match runner::start(targets, physical, prompt, updates) {
            Ok(task) => {
                *self.active.borrow_mut() = Some(Active { task, events });
                let names = selected
                    .iter()
                    .map(|item| item.title.as_str())
                    .collect::<Vec<_>>()
                    .join("\n");
                self.reset_log(
                    window,
                    &format!("Выбранные окна\n{names}\n\nЗапуск задачи…"),
                );
                let caption = if desktop_mode {
                    "DeskPilot выполняет задачу на рабочем столе."
                } else {
                    "DeskPilot выполняет задачу в выбранных окнах."
                };
                self.set_phase(window, Phase::Running, caption);
                if physical && !desktop_mode {
                    unsafe { SetForegroundWindow(selected[0].hwnd as HWND) };
                }
            }
            Err(error) => {
                self.reset_log(window, &format!("Не удалось запустить задачу.\n{error:#}"));
                self.set_phase(window, Phase::Failed, "Не удалось запустить задачу.");
            }
        }
        self.update_actions(window);
    }

    fn stop(&self, window: HWND) -> bool {
        let requested = {
            let active = self.active.borrow();
            if let Some(active) = active.as_ref() {
                active.task.cancel();
                true
            } else {
                false
            }
        };
        if requested && self.phase.get() != Phase::Stopping {
            self.append_log(window, "Запрошена остановка задачи.");
            self.set_phase(
                window,
                Phase::Stopping,
                "Ожидаем остановки текущего действия.",
            );
            self.update_actions(window);
        }
        requested
    }

    fn poll(&self, window: HWND) {
        for _ in 0..64 {
            let event = {
                let state = self.active.borrow();
                let Some(active) = state.as_ref() else { return };
                active.events.try_recv()
            };
            match event {
                Ok(AgentEvent::Step(text)) => self.append_log(window, &text),
                Ok(AgentEvent::Done(report)) => {
                    self.append_log(
                        window,
                        &format!(
                            "\nРезультат\n{}\n\n{:.1} с · Действий {} · Токены {} вход / {} выход",
                            report.text,
                            report.wall_ms as f64 / 1000.0,
                            report.tool_calls,
                            report.input_tokens,
                            report.output_tokens,
                        ),
                    );
                    self.finish(window, Phase::Done, "Задача завершена.");
                    return;
                }
                Ok(AgentEvent::Failed(error)) => {
                    if self.phase.get() == Phase::Stopping {
                        self.append_log(window, &error);
                        self.finish(window, Phase::Stopped, "Задача остановлена.");
                    } else {
                        self.append_log(window, &format!("\nОшибка\n{error}"));
                        self.finish(window, Phase::Failed, "Выполнение завершилось с ошибкой.");
                    }
                    return;
                }
                Err(TryRecvError::Empty) => return,
                Err(TryRecvError::Disconnected) => {
                    let stopped = self.phase.get() == Phase::Stopping;
                    let phase = if stopped {
                        Phase::Stopped
                    } else {
                        Phase::Failed
                    };
                    let message = if stopped {
                        "Задача остановлена."
                    } else {
                        "Процесс завершился без результата."
                    };
                    self.append_log(window, message);
                    self.finish(window, phase, message);
                    return;
                }
            }
        }
    }

    fn finish(&self, window: HWND, phase: Phase, caption: &str) {
        self.active.borrow_mut().take();
        if self.closing.get() {
            unsafe { DestroyWindow(window) };
        } else {
            self.set_phase(window, phase, caption);
            self.update_actions(window);
        }
    }

    fn set_phase(&self, window: HWND, phase: Phase, caption: &str) {
        self.phase.set(phase);
        set_text(control(window, PHASE), phase.caption());
        set_text(control(window, FOOTER), caption);
        unsafe { InvalidateRect(window, null(), 1) };
    }

    fn update_actions(&self, window: HWND) {
        self.sync_order(window);
        let running = self.active.borrow().is_some();
        let order = self.order.borrow();
        let desktop_mode = order.first() == Some(&0);
        let can_start =
            !running && !order.is_empty() && !get_text(control(window, PROMPT)).trim().is_empty();
        drop(order);
        unsafe {
            for id in [WINDOW_LIST, REFRESH, PROMPT] {
                EnableWindow(control(window, id), (!running) as i32);
            }
            let checkbox = control(window, PHYSICAL);
            let physical = desktop_mode || self.physical_opt_in.get();
            SendMessageW(checkbox, BM_SETCHECK, usize::from(physical), 0);
            EnableWindow(checkbox, (!running && !desktop_mode) as i32);
            EnableWindow(control(window, RUN), can_start as i32);
            EnableWindow(
                control(window, STOP),
                (running && self.phase.get() != Phase::Stopping) as i32,
            );
        }
    }

    fn reset_log(&self, window: HWND, text: &str) {
        *self.log.borrow_mut() = text.to_owned();
        self.render_log(window);
    }

    fn append_log(&self, window: HWND, text: &str) {
        {
            let mut log = self.log.borrow_mut();
            log.push('\n');
            log.push_str(text);
        }
        self.render_log(window);
    }

    fn render_log(&self, window: HWND) {
        let handle = control(window, LOG);
        let text = self
            .log
            .borrow()
            .replace("\r\n", "\n")
            .replace('\n', "\r\n");
        set_text(handle, &text);
        unsafe {
            let end = GetWindowTextLengthW(handle);
            SendMessageW(handle, EM_SETSEL, end as usize, end as LPARAM);
            SendMessageW(handle, EM_SCROLLCARET, 0, 0);
        }
    }
}

unsafe extern "system" fn window_proc(
    window: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    unsafe {
        if message == WM_NCCREATE {
            let create = &*(lparam as *const CREATESTRUCTW);
            SetWindowLongPtrW(window, GWLP_USERDATA, create.lpCreateParams as isize);
        }
        let pointer = GetWindowLongPtrW(window, GWLP_USERDATA) as *const Panel;
        if let Some(panel) = pointer.as_ref() {
            match message {
                WM_COMMAND => {
                    let id = (wparam & 0xffff) as i32;
                    let event = ((wparam >> 16) & 0xffff) as u32;
                    match (id, event) {
                        (REFRESH, BN_CLICKED) => panel.refresh(window),
                        (RUN, BN_CLICKED) => panel.start(window),
                        (STOP, BN_CLICKED) => {
                            panel.stop(window);
                        }
                        (WINDOW_LIST, LBN_SELCHANGE) | (PROMPT, EN_CHANGE) => {
                            panel.update_actions(window)
                        }
                        (PHYSICAL, BN_CLICKED) => {
                            panel.physical_opt_in.set(
                                SendMessageW(control(window, PHYSICAL), BM_GETCHECK, 0, 0) == 1,
                            );
                        }
                        _ => return DefWindowProcW(window, message, wparam, lparam),
                    }
                    return 0;
                }
                WM_TIMER if wparam == TIMER => {
                    let active = panel.active.borrow().is_some();
                    if active {
                        panel.poll(window);
                    } else {
                        panel.update_actions(window);
                    }
                    return 0;
                }
                WM_DRAWITEM => {
                    if let Some(item) = (lparam as *const DRAWITEMSTRUCT).as_ref() {
                        let id = item.CtlID as i32;
                        if matches!(id, REFRESH | RUN | STOP) {
                            panel
                                .theme
                                .button(item, &get_text(item.hwndItem), id == RUN);
                            return 1;
                        }
                    }
                }
                WM_ERASEBKGND => {
                    panel.theme.background(wparam as HDC, panel.phase.get());
                    return 1;
                }
                WM_CTLCOLOREDIT | WM_CTLCOLORSTATIC | WM_CTLCOLORLISTBOX | WM_CTLCOLORBTN => {
                    let id = GetDlgCtrlID(lparam as HWND);
                    return panel
                        .theme
                        .control_color(wparam as HDC, id, panel.phase.get())
                        as LRESULT;
                }
                WM_CLOSE => {
                    panel.closing.set(true);
                    if !panel.stop(window) {
                        DestroyWindow(window);
                    }
                    return 0;
                }
                WM_DESTROY => {
                    KillTimer(window, TIMER);
                    PostQuitMessage(0);
                    return 0;
                }
                _ => {}
            }
        }
        DefWindowProcW(window, message, wparam, lparam)
    }
}

struct Layout<'a> {
    window: HWND,
    instance: HINSTANCE,
    theme: &'a Theme,
}

impl Layout<'_> {
    fn add(
        &self,
        class: &str,
        id: i32,
        caption: &str,
        bounds: [i32; 4],
        style: u32,
        font: HFONT,
    ) -> Result<()> {
        let class = wide(class);
        let caption = wide(caption);
        let area = self.theme.rect(bounds);
        unsafe {
            let child = CreateWindowExW(
                0,
                class.as_ptr(),
                caption.as_ptr(),
                WS_CHILD | WS_VISIBLE | style,
                area.left,
                area.top,
                area.right - area.left,
                area.bottom - area.top,
                self.window,
                id as usize as HMENU,
                self.instance,
                null(),
            );
            if child.is_null() {
                return Err(io::Error::last_os_error())
                    .with_context(|| format!("Создание элемента {id}"));
            }
            SendMessageW(child, WM_SETFONT, font as usize, 1);
        }
        Ok(())
    }
}

struct Theme {
    dpi: i32,
    brand: HFONT,
    heading: HFONT,
    label: HFONT,
    body: HFONT,
    small: HFONT,
    white: HBRUSH,
    paper: HBRUSH,
    log: HBRUSH,
    running: HBRUSH,
    success: HBRUSH,
    alert: HBRUSH,
}

impl Theme {
    fn new(dpi: i32) -> Self {
        let scale = |value| (value * dpi + 48) / 96;
        unsafe {
            Self {
                dpi,
                brand: font(scale(28), 700),
                heading: font(scale(21), 650),
                label: font(scale(15), 650),
                body: font(scale(15), 400),
                small: font(scale(13), 500),
                white: CreateSolidBrush(WHITE),
                paper: CreateSolidBrush(PAPER),
                log: CreateSolidBrush(LOG_SURFACE),
                running: CreateSolidBrush(ACCENT_LIGHT),
                success: CreateSolidBrush(SUCCESS_BG),
                alert: CreateSolidBrush(ALERT_BG),
            }
        }
    }

    fn px(&self, value: i32) -> i32 {
        (value * self.dpi + 48) / 96
    }

    fn rect(&self, [x, y, w, h]: [i32; 4]) -> RECT {
        RECT {
            left: self.px(x),
            top: self.px(y),
            right: self.px(x + w),
            bottom: self.px(y + h),
        }
    }

    fn background(&self, dc: HDC, phase: Phase) {
        fill(dc, self.rect([0, 0, WIDTH, HEIGHT]), PAPER);
        fill(dc, self.rect([0, 0, WIDTH, 89]), WHITE);
        fill(dc, self.rect([0, 88, WIDTH, 1]), LINE);
        rounded(dc, self.rect([24, 23, 42, 42]), self.px(10), ACCENT, ACCENT);
        rounded(dc, self.rect([34, 33, 22, 16]), self.px(4), WHITE, WHITE);
        fill(dc, self.rect([36, 37, 18, 10]), ACCENT);
        fill(dc, self.rect([40, 52, 11, 2]), WHITE);
        let (_, background) = phase.colors();
        rounded(
            dc,
            self.rect([733, 30, 177, 31]),
            self.px(17),
            background,
            background,
        );

        rounded(dc, self.rect([24, 106, 350, 450]), self.px(10), WHITE, LINE);
        rounded(
            dc,
            self.rect([386, 106, 520, 450]),
            self.px(10),
            WHITE,
            LINE,
        );
        rounded(dc, self.rect([43, 163, 312, 118]), self.px(5), WHITE, LINE);
        rounded(dc, self.rect([43, 341, 312, 97]), self.px(6), WHITE, LINE);
        rounded(
            dc,
            self.rect([405, 162, 482, 377]),
            self.px(7),
            LOG_SURFACE,
            LINE,
        );
    }

    fn control_color(&self, dc: HDC, id: i32, phase: Phase) -> HBRUSH {
        let (ink, background, brush) = match id {
            PHASE => {
                let (ink, background) = phase.colors();
                let brush = match phase {
                    Phase::Running => self.running,
                    Phase::Done => self.success,
                    Phase::Stopping | Phase::Failed => self.alert,
                    Phase::Idle | Phase::Stopped => self.log,
                };
                (ink, background, brush)
            }
            LOG => (INK, LOG_SURFACE, self.log),
            FOOTER => (MUTED, PAPER, self.paper),
            202 | 213 => (MUTED, WHITE, self.white),
            _ => (INK, WHITE, self.white),
        };
        unsafe {
            SetTextColor(dc, ink);
            SetBkColor(dc, background);
        }
        brush
    }

    fn button(&self, item: &DRAWITEMSTRUCT, text: &str, primary: bool) {
        let area = item.rcItem;
        let dc = item.hDC;
        let pressed = item.itemState & ODS_SELECTED != 0;
        let disabled = item.itemState & ODS_DISABLED != 0;
        let focused = item.itemState & ODS_FOCUS != 0;
        let (face, stroke, ink) = if disabled {
            (LOG_SURFACE, LINE, MUTED)
        } else if primary {
            let color = if pressed { ACCENT_DARK } else { ACCENT };
            (color, color, WHITE)
        } else {
            (
                if pressed { ACCENT_LIGHT } else { WHITE },
                LINE,
                ACCENT_DARK,
            )
        };
        fill(dc, area, WHITE);
        rounded(dc, area, self.px(8), face, stroke);
        if focused {
            let inset = self.px(3);
            let ring = RECT {
                left: area.left + inset,
                top: area.top + inset,
                right: area.right - inset,
                bottom: area.bottom - inset,
            };
            rounded(
                dc,
                ring,
                self.px(5),
                face,
                if primary { ACCENT_LIGHT } else { ACCENT },
            );
        }
        let mut text_area = area;
        let text = wide(text);
        unsafe {
            let old_font = SelectObject(dc, self.label);
            let old_mode = SetBkMode(dc, TRANSPARENT as i32);
            let old_ink = SetTextColor(dc, ink);
            DrawTextW(
                dc,
                text.as_ptr(),
                (text.len() - 1) as i32,
                &mut text_area,
                DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS | DT_NOPREFIX,
            );
            SetTextColor(dc, old_ink);
            SetBkMode(dc, old_mode);
            SelectObject(dc, old_font);
        }
    }
}

impl Drop for Theme {
    fn drop(&mut self) {
        for handle in [
            self.brand,
            self.heading,
            self.label,
            self.body,
            self.small,
            self.white,
            self.paper,
            self.log,
            self.running,
            self.success,
            self.alert,
        ] {
            if !handle.is_null() {
                unsafe { DeleteObject(handle) };
            }
        }
    }
}

fn font(height: i32, weight: i32) -> HFONT {
    let name = wide("Segoe UI");
    unsafe {
        CreateFontW(
            -height,
            0,
            0,
            0,
            weight,
            0,
            0,
            0,
            DEFAULT_CHARSET.into(),
            0,
            0,
            CLEARTYPE_QUALITY.into(),
            0,
            name.as_ptr(),
        )
    }
}

fn fill(dc: HDC, area: RECT, color: u32) {
    unsafe {
        SetDCBrushColor(dc, color);
        FillRect(dc, &area, GetStockObject(DC_BRUSH));
    }
}

fn rounded(dc: HDC, area: RECT, diameter: i32, face: u32, stroke: u32) {
    unsafe {
        let brush = SelectObject(dc, GetStockObject(DC_BRUSH));
        let pen = SelectObject(dc, GetStockObject(DC_PEN));
        SetDCBrushColor(dc, face);
        SetDCPenColor(dc, stroke);
        RoundRect(
            dc,
            area.left,
            area.top,
            area.right,
            area.bottom,
            diameter,
            diameter,
        );
        SelectObject(dc, pen);
        SelectObject(dc, brush);
    }
}

fn control(window: HWND, id: i32) -> HWND {
    unsafe { GetDlgItem(window, id) }
}

fn same_window(previous: &WinInfo, current: &WinInfo) -> bool {
    previous.hwnd == current.hwnd && previous.pid == current.pid && previous.title == current.title
}

fn get_text(handle: HWND) -> String {
    unsafe {
        let len = GetWindowTextLengthW(handle) + 1;
        let mut text = vec![0u16; len as usize];
        let read = GetWindowTextW(handle, text.as_mut_ptr(), len) as usize;
        String::from_utf16_lossy(&text[..read])
    }
}

fn set_text(handle: HWND, text: &str) {
    let text = wide(text);
    unsafe { SetWindowTextW(handle, text.as_ptr()) };
}

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain([0]).collect()
}

const fn color(rgb: u32) -> u32 {
    (rgb >> 16) | (rgb & 0x00FF00) | ((rgb & 0x0000FF) << 16)
}
