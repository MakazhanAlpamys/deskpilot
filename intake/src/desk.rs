use crate::scenario::{Decision, Scenario, valid_amount};
use anyhow::{Context, Result, bail, ensure};
use desksure::desktop::{MAX_RECORD_MESSAGE_BYTES, RECORD_MESSAGE_TAG};
use std::cell::{Cell, RefCell};
use std::ffi::c_void;
use std::fs::OpenOptions;
use std::io::{self, Seek, SeekFrom, Write};
use std::os::windows::fs::OpenOptionsExt;
use std::path::Path;
use std::ptr::{null, null_mut};
use std::slice;
use windows_sys::Win32::Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows_sys::Win32::Graphics::Gdi::{
    CLEARTYPE_QUALITY, CreateFontW, CreateSolidBrush, DEFAULT_CHARSET, DeleteObject, FillRect,
    HBRUSH, HDC, HFONT, SetBkColor, SetTextColor,
};
use windows_sys::Win32::System::DataExchange::COPYDATASTRUCT;
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::Controls::EM_SETMARGINS;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::SetFocus;
use windows_sys::Win32::UI::WindowsAndMessaging::*;

const WIDTH: i32 = 922;
const HEIGHT: i32 = 622;
const HEADER: i32 = 96;
const FOOTER: i32 = 572;
const TITLE: &str = "DeskSure | Intake Desk";

const BRAND: i32 = 100;
const DEPARTMENT: i32 = 101;
const PROGRESS: i32 = 102;
const QUEUE_TITLE: i32 = 103;
const QUEUE_LABEL: i32 = 104;
const QUEUE_LIST: i32 = 105;
const POLICY_LABEL: i32 = 106;
const POLICY: i32 = 107;
const OPEN_NEXT: i32 = 110;
const CASE_TITLE: i32 = 120;
const OVERVIEW: i32 = 121;
const OPEN_EVIDENCE: i32 = 122;
const EVIDENCE: i32 = 123;
const OVERVIEW_LABEL: i32 = 124;
const FORM_LABEL: i32 = 125;
const EVIDENCE_LABEL: i32 = 126;
const STATUS: i32 = 130;
const AMOUNT: i32 = 131;
const NOTE: i32 = 132;
const STATUS_LABEL: i32 = 133;
const AMOUNT_LABEL: i32 = 134;
const NOTE_LABEL: i32 = 135;
const RECORD: i32 = 140;
const STATUS_LINE: i32 = 150;

const QUEUE_CONTROLS: &[i32] = &[QUEUE_TITLE, QUEUE_LABEL, QUEUE_LIST, POLICY_LABEL, POLICY];
const CASE_CONTROLS: &[i32] = &[
    CASE_TITLE,
    OVERVIEW_LABEL,
    OVERVIEW,
    OPEN_EVIDENCE,
    FORM_LABEL,
    STATUS_LABEL,
    STATUS,
    AMOUNT_LABEL,
    AMOUNT,
    NOTE_LABEL,
    NOTE,
    RECORD,
];

const PAPER: u32 = rgb(245, 247, 246);
const INK: u32 = rgb(27, 46, 47);
const MUTED: u32 = rgb(79, 104, 104);
const NAVY: u32 = rgb(21, 50, 49);
const WHITE: u32 = rgb(255, 255, 255);
const MINT: u32 = rgb(174, 231, 209);
const ACCENT: u32 = rgb(42, 157, 123);
const SOFT_GREEN: u32 = rgb(226, 239, 234);
const ERROR: u32 = rgb(145, 44, 39);

pub fn run(scenario: &Scenario, out: &Path, guard_required: bool) -> Result<()> {
    let desk = Desk {
        scenario,
        out,
        guard_required,
        recorded: RefCell::new(Vec::new()),
        case_open: Cell::new(false),
        show_error: Cell::new(false),
        theme: Theme::new(),
    };

    // SAFETY: Desk lives until after the native window and its message loop are closed.
    unsafe {
        let instance = GetModuleHandleW(null());
        let class = wide("DeskSureIntake");
        let descriptor = WNDCLASSW {
            lpfnWndProc: Some(window_proc),
            hInstance: instance,
            hCursor: LoadCursorW(null_mut(), IDC_ARROW),
            lpszClassName: class.as_ptr(),
            ..Default::default()
        };
        if RegisterClassW(&descriptor) == 0 {
            return Err(io::Error::last_os_error()).context("registering the DeskSure window");
        }

        let style = WS_CAPTION | WS_SYSMENU | WS_MINIMIZEBOX | WS_CLIPCHILDREN;
        let mut bounds = rectangle(0, 0, WIDTH, HEIGHT);
        AdjustWindowRectEx(&mut bounds, style, 0, 0);
        let title = wide(TITLE);
        let window = CreateWindowExW(
            0,
            class.as_ptr(),
            title.as_ptr(),
            style,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            bounds.right - bounds.left,
            bounds.bottom - bounds.top,
            null_mut(),
            null_mut(),
            instance,
            (&desk as *const Desk<'_>).cast::<c_void>(),
        );
        if window.is_null() {
            return Err(io::Error::last_os_error()).context("opening the DeskSure window");
        }
        if let Err(error) = desk.build_controls(window, instance) {
            DestroyWindow(window);
            return Err(error);
        }
        desk.show_queue(window, "Queue ready.");

        ShowWindow(window, SW_SHOW);
        if !scenario.cases.is_empty() {
            SetFocus(control(window, OPEN_NEXT));
        }
        let mut message = MSG::default();
        loop {
            match GetMessageW(&mut message, null_mut(), 0, 0) {
                -1 => {
                    let error = io::Error::last_os_error();
                    DestroyWindow(window);
                    return Err(error).context("receiving a DeskSure window message");
                }
                0 => break,
                _ => {
                    if IsDialogMessageW(window, &message) == 0 {
                        TranslateMessage(&message);
                        DispatchMessageW(&message);
                    }
                }
            }
        }
    }
    Ok(())
}

struct Desk<'a> {
    scenario: &'a Scenario,
    out: &'a Path,
    guard_required: bool,
    recorded: RefCell<Vec<String>>,
    case_open: Cell<bool>,
    show_error: Cell<bool>,
    theme: Theme,
}

impl Desk<'_> {
    fn build_controls(&self, window: HWND, instance: HINSTANCE) -> Result<()> {
        let theme = &self.theme;
        let layout = Layout { window, instance };
        let labels = [
            (BRAND, "DeskSure", [28, 13, 425, 44], theme.brand, true),
            (
                DEPARTMENT,
                "ACCOUNTS PAYABLE / INTAKE DESK",
                [30, 62, 550, 23],
                theme.label,
                true,
            ),
            (PROGRESS, "", [684, 38, 210, 28], theme.label, true),
            (
                QUEUE_TITLE,
                "Case queue",
                [28, 115, 800, 40],
                theme.heading,
                false,
            ),
            (
                QUEUE_LABEL,
                "Intake sequence",
                [30, 171, 820, 22],
                theme.label,
                false,
            ),
            (
                POLICY_LABEL,
                "Review policy",
                [30, 319, 820, 22],
                theme.label,
                false,
            ),
            (CASE_TITLE, "", [28, 115, 870, 40], theme.heading, false),
            (
                OVERVIEW_LABEL,
                "Intake summary",
                [30, 171, 530, 22],
                theme.label,
                false,
            ),
            (
                EVIDENCE_LABEL,
                "Dated records",
                [30, 337, 550, 22],
                theme.label,
                false,
            ),
            (
                FORM_LABEL,
                "Decision",
                [610, 171, 284, 25],
                theme.heading_small,
                false,
            ),
            (
                STATUS_LABEL,
                "Status (Ready, Hold, Exception)",
                [610, 215, 284, 23],
                theme.label,
                false,
            ),
            (
                AMOUNT_LABEL,
                "Approved amount (USD)",
                [610, 284, 284, 23],
                theme.label,
                false,
            ),
            (
                NOTE_LABEL,
                "Rationale and record references",
                [610, 353, 284, 23],
                theme.label,
                false,
            ),
            (STATUS_LINE, "", [30, 589, 862, 25], theme.label, true),
        ];
        for (id, caption, bounds, font, visible) in labels {
            let style = if visible { WS_VISIBLE } else { 0 };
            layout.add("STATIC", id, caption, bounds, style, font)?;
        }

        let multiline = (ES_MULTILINE | ES_AUTOVSCROLL) as u32 | WS_VSCROLL;
        let readonly = multiline | ES_READONLY as u32;
        let single = ES_AUTOHSCROLL as u32;
        let edits = [
            (QUEUE_LIST, [28, 201, 866, 94], readonly),
            (POLICY, [28, 348, 866, 113], readonly),
            (OVERVIEW, [28, 201, 543, 83], readonly),
            (EVIDENCE, [28, 363, 543, 188], readonly),
            (STATUS, [608, 239, 286, 32], single),
            (AMOUNT, [608, 308, 286, 32], single),
            (NOTE, [608, 378, 286, 92], multiline | ES_WANTRETURN as u32),
        ];
        for (id, bounds, style) in edits {
            let edit = layout.add(
                "EDIT",
                id,
                "",
                bounds,
                style | WS_TABSTOP | WS_BORDER,
                theme.body,
            )?;
            unsafe {
                SendMessageW(
                    edit,
                    EM_SETMARGINS,
                    (EC_LEFTMARGIN | EC_RIGHTMARGIN) as usize,
                    8 | (8 << 16),
                )
            };
        }
        let buttons = [
            (OPEN_NEXT, "Open next case", [28, 482, 192, 41]),
            (
                OPEN_EVIDENCE,
                "Open supporting documents",
                [28, 296, 222, 34],
            ),
            (RECORD, "Record decision", [608, 486, 286, 42]),
        ];
        for (id, caption, bounds) in buttons {
            let style = if id == OPEN_EVIDENCE {
                BS_PUSHBUTTON
            } else {
                BS_DEFPUSHBUTTON
            };
            layout.add(
                "BUTTON",
                id,
                caption,
                bounds,
                WS_TABSTOP | style as u32,
                theme.label,
            )?;
        }
        set_text(window, POLICY, &win_lines(&self.scenario.policy));
        Ok(())
    }

    fn show_queue(&self, window: HWND, message: &str) {
        self.case_open.set(false);
        let recorded = self.recorded.borrow();
        let index = recorded.len();
        let count = self.scenario.cases.len();
        let pending = index < count;
        let mut rows = Vec::new();
        for (row, case) in self.scenario.cases.iter().enumerate() {
            let status = recorded.get(row).map_or("Pending", String::as_str);
            rows.push(format!(
                "{status}   |   {}   ·   {}",
                case.id, case.supplier
            ));
        }
        drop(recorded);
        if rows.is_empty() {
            rows.push("The case queue is empty.".to_string());
        }

        show_controls(window, CASE_CONTROLS, false);
        show_controls(window, &[EVIDENCE, EVIDENCE_LABEL], false);
        set_text(
            window,
            QUEUE_TITLE,
            if pending {
                "Case queue"
            } else {
                "Queue complete"
            },
        );
        set_text(window, QUEUE_LIST, &rows.join("\r\n"));
        set_text(window, PROGRESS, &format!("{index} of {count} recorded"));
        self.report(window, message, false);

        show_controls(window, QUEUE_CONTROLS, true);
        show_controls(window, &[OPEN_NEXT], pending);
        if pending {
            unsafe { SetFocus(control(window, OPEN_NEXT)) };
        }
    }

    fn open_next(&self, window: HWND) {
        let index = self.recorded.borrow().len();
        let Some(case) = self.scenario.cases.get(index) else {
            return;
        };
        if self.case_open.replace(true) {
            return;
        }
        show_controls(window, QUEUE_CONTROLS, false);
        show_controls(window, &[OPEN_NEXT], false);
        set_text(
            window,
            CASE_TITLE,
            &format!("{}  ·  {}", case.id, case.supplier),
        );
        set_text(window, OVERVIEW, &win_lines(&case.overview));
        for id in [EVIDENCE, STATUS, AMOUNT, NOTE] {
            set_text(window, id, "");
        }
        show_controls(window, CASE_CONTROLS, true);
        self.report(window, &format!("Reviewing {}.", case.id), false);
        unsafe { SetFocus(control(window, OPEN_EVIDENCE)) };
    }

    fn open_evidence(&self, window: HWND) {
        if !self.case_open.get() {
            return;
        }
        let index = self.recorded.borrow().len();
        let case = &self.scenario.cases[index];
        set_text(window, EVIDENCE, &win_lines(&case.evidence));
        show_controls(window, &[EVIDENCE_LABEL, EVIDENCE], true);
        self.report(window, "Supporting documents open.", false);
        unsafe { SetFocus(control(window, STATUS)) };
    }

    fn record(&self, window: HWND, expected: Option<Decision>) -> bool {
        if !self.case_open.get() {
            return false;
        }
        let index = self.recorded.borrow().len();
        let case = &self.scenario.cases[index];
        let result = (|| {
            ensure!(
                !self.guard_required || expected.is_some(),
                "The demo runner must confirm the decision before recording."
            );
            let decision = validated_decision(
                &case.id,
                &get_text(window, STATUS),
                &get_text(window, AMOUNT),
                &get_text(window, NOTE),
            )?;
            ensure!(
                expected.as_ref().is_none_or(|value| value == &decision),
                "The case or form changed before recording."
            );
            append_decision(self.out, &decision)?;
            Ok(decision.status)
        })();
        match result {
            Ok(status) => {
                self.recorded.borrow_mut().push(status);
                self.show_queue(window, &format!("Decision recorded for {}.", case.id));
                true
            }
            Err(error) => {
                self.report(window, &error.to_string(), true);
                false
            }
        }
    }

    fn report(&self, window: HWND, message: &str, error: bool) {
        self.show_error.set(error);
        set_text(window, STATUS_LINE, message);
    }
}

fn validated_decision(case_id: &str, status: &str, amount: &str, note: &str) -> Result<Decision> {
    let status = match status.trim().to_ascii_lowercase().as_str() {
        "ready" => "Ready",
        "hold" => "Hold",
        "exception" => "Exception",
        _ => bail!("Enter Ready, Hold, or Exception in Status."),
    };
    let amount = amount.trim();
    if !valid_amount(status, amount) {
        if status == "Ready" {
            bail!("Enter a positive USD amount with two decimals, such as 125.00.");
        }
        bail!("Leave Approved amount blank for Hold and Exception.");
    }
    let note = note.trim();
    if note.is_empty() {
        bail!("Enter a rationale with references to the supporting records.");
    }
    if note.encode_utf16().count() > 500 || note.chars().any(char::is_control) {
        bail!("Keep the rationale on one line and within 500 characters.");
    }
    Ok(Decision {
        case_id: case_id.to_string(),
        status: status.to_string(),
        amount: amount.to_string(),
        note: note.to_string(),
    })
}

fn append_decision(path: &Path, decision: &Decision) -> Result<()> {
    const FILE_SHARE_READ: u32 = 1;
    let mut line = serde_json::to_vec(decision)?;
    line.push(b'\n');
    let mut out = OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(false)
        .share_mode(FILE_SHARE_READ)
        .open(path)
        .context("Opening the decision log")?;
    let original_len = out.seek(SeekFrom::End(0))?;
    if let Err(error) = out.write_all(&line) {
        let _ = out.set_len(original_len);
        return Err(error).context("Appending to the decision log");
    }
    Ok(())
}

struct Layout {
    window: HWND,
    instance: HINSTANCE,
}

impl Layout {
    fn add(
        &self,
        class: &str,
        id: i32,
        caption: &str,
        bounds: [i32; 4],
        style: u32,
        font: HFONT,
    ) -> Result<HWND> {
        let class_name = wide(class);
        let name = wide(caption);
        let [x, y, width, height] = bounds;
        let child = unsafe {
            CreateWindowExW(
                0,
                class_name.as_ptr(),
                name.as_ptr(),
                WS_CHILD | style,
                x,
                y,
                width,
                height,
                self.window,
                id as usize as HMENU,
                self.instance,
                null(),
            )
        };
        if child.is_null() {
            return Err(io::Error::last_os_error())
                .with_context(|| format!("creating {class} control {id}"));
        }
        unsafe { SendMessageW(child, WM_SETFONT, font as usize, 1) };
        Ok(child)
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
        let desk = GetWindowLongPtrW(window, GWLP_USERDATA) as *const Desk<'_>;
        if let Some(desk) = desk.as_ref() {
            match message {
                WM_COMMAND if ((wparam >> 16) & 0xffff) == BN_CLICKED as usize => {
                    match (wparam & 0xffff) as i32 {
                        OPEN_NEXT => desk.open_next(window),
                        OPEN_EVIDENCE => desk.open_evidence(window),
                        RECORD => {
                            desk.record(window, None);
                        }
                        _ => return DefWindowProcW(window, message, wparam, lparam),
                    }
                    return 0;
                }
                WM_COPYDATA => {
                    let Some(message) = (lparam as *const COPYDATASTRUCT).as_ref() else {
                        return 0;
                    };
                    let len = message.cbData as usize;
                    if message.dwData != RECORD_MESSAGE_TAG
                        || !(1..=MAX_RECORD_MESSAGE_BYTES).contains(&len)
                        || message.lpData.is_null()
                    {
                        return 0;
                    }
                    // Win32 keeps the copied payload valid until this handler returns.
                    let payload = slice::from_raw_parts(message.lpData.cast::<u8>(), len);
                    let Ok(expected) = serde_json::from_slice(payload) else {
                        return 0;
                    };
                    return desk.record(window, Some(expected)) as LRESULT;
                }
                WM_ERASEBKGND => {
                    desk.theme.background(window, wparam as HDC);
                    return 1;
                }
                WM_CTLCOLOREDIT | WM_CTLCOLORSTATIC => {
                    let id = GetDlgCtrlID(lparam as HWND);
                    return desk
                        .theme
                        .control_color(wparam as HDC, id, desk.show_error.get())
                        as LRESULT;
                }
                WM_DESTROY => {
                    PostQuitMessage(0);
                    return 0;
                }
                _ => {}
            }
        }
        DefWindowProcW(window, message, wparam, lparam)
    }
}

struct Theme {
    brand: HFONT,
    heading: HFONT,
    heading_small: HFONT,
    label: HFONT,
    body: HFONT,
    paper: HBRUSH,
    navy: HBRUSH,
    white: HBRUSH,
    accent: HBRUSH,
    soft_green: HBRUSH,
}

impl Theme {
    fn new() -> Self {
        unsafe {
            Self {
                brand: font(36, 700),
                heading: font(29, 650),
                heading_small: font(22, 650),
                label: font(16, 600),
                body: font(17, 400),
                paper: CreateSolidBrush(PAPER),
                navy: CreateSolidBrush(NAVY),
                white: CreateSolidBrush(WHITE),
                accent: CreateSolidBrush(ACCENT),
                soft_green: CreateSolidBrush(SOFT_GREEN),
            }
        }
    }

    fn background(&self, window: HWND, dc: HDC) {
        let mut client = RECT::default();
        unsafe {
            GetClientRect(window, &mut client);
            FillRect(dc, &client, self.paper);
            FillRect(dc, &rectangle(0, 0, client.right, HEADER), self.navy);
            FillRect(dc, &rectangle(0, 0, 7, HEADER), self.accent);
            FillRect(
                dc,
                &rectangle(0, FOOTER, client.right, client.bottom),
                self.soft_green,
            );
        }
    }

    fn control_color(&self, dc: HDC, id: i32, error: bool) -> HBRUSH {
        let (ink, background, brush) = match id {
            BRAND => (WHITE, NAVY, self.navy),
            DEPARTMENT | PROGRESS => (MINT, NAVY, self.navy),
            STATUS_LINE => (if error { ERROR } else { INK }, SOFT_GREEN, self.soft_green),
            QUEUE_LIST | POLICY | OVERVIEW | EVIDENCE | STATUS | AMOUNT | NOTE => {
                (INK, WHITE, self.white)
            }
            QUEUE_LABEL | POLICY_LABEL | OVERVIEW_LABEL | EVIDENCE_LABEL | STATUS_LABEL
            | AMOUNT_LABEL | NOTE_LABEL => (MUTED, PAPER, self.paper),
            _ => (INK, PAPER, self.paper),
        };
        unsafe {
            SetTextColor(dc, ink);
            SetBkColor(dc, background);
        }
        brush
    }
}

impl Drop for Theme {
    fn drop(&mut self) {
        for resource in [
            self.brand,
            self.heading,
            self.heading_small,
            self.label,
            self.body,
            self.paper,
            self.navy,
            self.white,
            self.accent,
            self.soft_green,
        ] {
            if !resource.is_null() {
                unsafe { DeleteObject(resource) };
            }
        }
    }
}

fn font(height: i32, weight: i32) -> HFONT {
    let family = wide("Segoe UI");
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
            family.as_ptr(),
        )
    }
}

fn control(window: HWND, id: i32) -> HWND {
    unsafe { GetDlgItem(window, id) }
}

fn show_controls(window: HWND, controls: &[i32], visible: bool) {
    let action = if visible { SW_SHOWNA } else { SW_HIDE };
    for &id in controls {
        unsafe { ShowWindow(control(window, id), action) };
    }
}

fn set_text(window: HWND, id: i32, text: &str) {
    let wide = wide(text);
    unsafe { SetWindowTextW(control(window, id), wide.as_ptr()) };
}

fn get_text(window: HWND, id: i32) -> String {
    let handle = control(window, id);
    unsafe {
        let capacity = GetWindowTextLengthW(handle) + 1;
        let mut text = vec![0u16; capacity as usize];
        let length = GetWindowTextW(handle, text.as_mut_ptr(), capacity) as usize;
        String::from_utf16_lossy(&text[..length])
    }
}

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain([0]).collect()
}

fn win_lines(text: &str) -> String {
    text.replace("\r\n", "\n").replace('\n', "\r\n")
}

fn rectangle(left: i32, top: i32, right: i32, bottom: i32) -> RECT {
    RECT {
        left,
        top,
        right,
        bottom,
    }
}

const fn rgb(r: u32, g: u32, b: u32) -> u32 {
    r | (g << 8) | (b << 16)
}
