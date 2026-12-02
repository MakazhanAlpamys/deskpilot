use crate::scenario::Decision;
use anyhow::{Context, Result, bail, ensure};
use serde::Serialize;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::ptr::null_mut;
use std::thread;
use std::time::{Duration, Instant};
use windows_sys::Win32::{
    Foundation::{HWND, LPARAM, WAIT_TIMEOUT},
    System::DataExchange::COPYDATASTRUCT,
    System::Threading::{OpenProcess, PROCESS_SYNCHRONIZE, WaitForSingleObject},
    UI::WindowsAndMessaging::{
        BM_CLICK, BS_DEFPUSHBUTTON, BS_PUSHBUTTON, BS_TYPEMASK, ES_READONLY, EnumChildWindows,
        EnumWindows, GA_PARENT, GW_OWNER, GWL_STYLE, GetAncestor, GetClassNameW, GetDlgCtrlID,
        GetWindow, GetWindowLongPtrW, GetWindowThreadProcessId, IsWindowVisible, SMTO_ABORTIFHUNG,
        SMTO_BLOCK, SMTO_ERRORONEXIT, SendMessageTimeoutW, WM_COPYDATA, WM_GETTEXT, WM_SETTEXT,
        WS_DISABLED,
    },
};

const ATTACH_TIMEOUT: Duration = Duration::from_secs(5);
const MESSAGE_TIMEOUT_MS: u32 = 500;
const MAX_EDIT_UNITS: usize = 4096;
// The desk expands policy line breaks to CRLF for multiline Windows controls.
const MAX_SNAPSHOT_UNITS: usize = 32_000;
const MAX_CHILDREN: usize = 64;
pub const RECORD_MESSAGE_TAG: usize = 0x44535245;
pub const MAX_RECORD_MESSAGE_BYTES: usize = 4096;

pub struct Desktop {
    process: OwnedHandle,
    pid: u32,
    window: HWND,
    window_thread: u32,
}

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct Snapshot {
    pub title: String,
    pub controls: Vec<Control>,
}

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct Control {
    pub id: i32,
    pub kind: String,
    pub text: String,
    pub enabled: bool,
}

impl Desktop {
    pub fn attach(pid: u32) -> Result<Self> {
        let process = unsafe { OpenProcess(PROCESS_SYNCHRONIZE, 0, pid) };
        if process.is_null() {
            return Err(std::io::Error::last_os_error()).context("open the launched process");
        }
        let process = unsafe { OwnedHandle::from_raw_handle(process) };
        let deadline = Instant::now() + ATTACH_TIMEOUT;
        loop {
            check_process(&process)?;
            let mut search = WindowSearch {
                pid,
                window: null_mut(),
                ambiguous: false,
            };
            unsafe {
                EnumWindows(
                    Some(find_window),
                    (&mut search as *mut WindowSearch) as LPARAM,
                )
            };
            ensure!(
                !search.ambiguous,
                "launched process has several visible top-level windows"
            );
            if !search.window.is_null() {
                let (window_thread, _) = window_owner(search.window);
                let desktop = Self {
                    process,
                    pid,
                    window: search.window,
                    window_thread,
                };
                desktop.check_window()?;
                return Ok(desktop);
            }
            ensure!(
                Instant::now() < deadline,
                "launched process did not show its window"
            );
            thread::sleep(Duration::from_millis(30));
        }
    }

    pub fn snapshot(&self) -> Result<Snapshot> {
        self.check_window()?;
        let title = read_text(self.window).context("read the window title")?;
        let window_enabled = window_style(self.window) & WS_DISABLED == 0;
        let controls = self
            .children()?
            .into_iter()
            .map(|control| {
                self.check_child(&control)?;
                Ok(Control {
                    id: control.id,
                    kind: control.kind.into(),
                    text: read_text(control.window)
                        .with_context(|| format!("read control {}", control.id))?,
                    enabled: window_enabled && window_style(control.window) & WS_DISABLED == 0,
                })
            })
            .collect::<Result<_>>()?;
        self.check_window()?;
        Ok(Snapshot { title, controls })
    }

    pub fn set_text(&self, id: i32, text: &str) -> Result<()> {
        ensure!(!text.contains('\0'), "edit value contains a NUL character");
        let mut value: Vec<u16> = text.encode_utf16().take(MAX_EDIT_UNITS + 1).collect();
        ensure!(
            value.len() <= MAX_EDIT_UNITS,
            "edit value exceeds the native text limit"
        );
        value.push(0);

        let control = self.action_target(id)?;
        ensure!(
            control.kind == "edit" && window_style(control.window) & ES_READONLY as u32 == 0,
            "control {id} cannot be edited"
        );
        let accepted = send(control.window, WM_SETTEXT, 0, value.as_ptr() as LPARAM)
            .with_context(|| format!("set text for control {id}"))?;
        ensure!(accepted == 1, "Windows rejected the edit for control {id}");
        Ok(())
    }

    pub fn invoke(&self, id: i32) -> Result<()> {
        let control = self.push_button(id)?;
        send(control.window, BM_CLICK, 0, 0).with_context(|| format!("invoke control {id}"))?;
        Ok(())
    }

    pub fn record(&self, id: i32, decision: &Decision) -> Result<()> {
        let mut payload = serde_json::to_vec(decision).context("encode the expected decision")?;
        ensure!(
            payload.len() <= MAX_RECORD_MESSAGE_BYTES,
            "expected decision exceeds the native record message limit"
        );
        let control = self.push_button(id)?;
        ensure!(
            read_text(control.window)? == "Record decision",
            "control {id} is not the Record decision button"
        );
        self.check_window()?;

        let message = COPYDATASTRUCT {
            dwData: RECORD_MESSAGE_TAG,
            cbData: payload.len() as u32,
            lpData: payload.as_mut_ptr().cast(),
        };
        // Windows copies this synchronous message's data to the receiver before dispatch.
        let accepted = send(
            self.window,
            WM_COPYDATA,
            0,
            (&message as *const COPYDATASTRUCT) as LPARAM,
        )
        .context("record the expected decision")?;
        ensure!(
            accepted == 1,
            "the intake window rejected the expected decision"
        );
        Ok(())
    }

    fn check_window(&self) -> Result<()> {
        check_process(&self.process)?;
        ensure!(
            self.window_thread != 0
                && window_owner(self.window) == (self.window_thread, self.pid)
                && unsafe { GetWindow(self.window, GW_OWNER).is_null() }
                && unsafe { IsWindowVisible(self.window) != 0 },
            "attached window is no longer visible and owned by the launched process"
        );
        Ok(())
    }

    fn check_child(&self, control: &NativeControl) -> Result<()> {
        ensure!(
            window_owner(control.window) == (self.window_thread, self.pid)
                && unsafe { GetAncestor(control.window, GA_PARENT) == self.window }
                && unsafe { IsWindowVisible(control.window) != 0 }
                && unsafe { GetDlgCtrlID(control.window) == control.id }
                && control_kind(control.window) == Some(control.kind),
            "control {} changed or disappeared",
            control.id
        );
        Ok(())
    }

    fn children(&self) -> Result<Vec<NativeControl>> {
        self.check_window()?;
        let mut search = ChildSearch {
            root: self.window,
            process_owner: (self.window_thread, self.pid),
            controls: Vec::new(),
        };
        unsafe {
            EnumChildWindows(
                self.window,
                Some(find_child),
                (&mut search as *mut ChildSearch) as LPARAM,
            )
        };
        ensure!(
            search.controls.len() <= MAX_CHILDREN,
            "too many native controls to inspect"
        );
        search.controls.sort_unstable_by_key(|control| control.id);
        for pair in search.controls.windows(2) {
            ensure!(
                pair[0].id != pair[1].id,
                "control ID {} is ambiguous",
                pair[0].id
            );
        }
        Ok(search.controls)
    }

    fn action_target(&self, id: i32) -> Result<NativeControl> {
        let control = self
            .children()?
            .into_iter()
            .find(|control| control.id == id)
            .with_context(|| format!("no visible control with ID {id}"))?;
        self.check_window()?;
        self.check_child(&control)?;
        ensure!(
            (window_style(control.window) | window_style(self.window)) & WS_DISABLED == 0,
            "control {id} is disabled"
        );
        Ok(control)
    }

    fn push_button(&self, id: i32) -> Result<NativeControl> {
        let control = self.action_target(id)?;
        let button_type = window_style(control.window) as i32 & BS_TYPEMASK;
        ensure!(
            control.kind == "button" && matches!(button_type, BS_PUSHBUTTON | BS_DEFPUSHBUTTON),
            "control {id} is not a push button"
        );
        Ok(control)
    }
}

struct WindowSearch {
    pid: u32,
    window: HWND,
    ambiguous: bool,
}

unsafe extern "system" fn find_window(window: HWND, parameter: LPARAM) -> i32 {
    let search = unsafe { &mut *(parameter as *mut WindowSearch) };
    if window_owner(window).1 == search.pid
        && unsafe { IsWindowVisible(window) != 0 }
        && unsafe { GetWindow(window, GW_OWNER).is_null() }
    {
        if !search.window.is_null() {
            search.ambiguous = true;
            return 0;
        }
        search.window = window;
    }
    1
}

struct NativeControl {
    window: HWND,
    id: i32,
    kind: &'static str,
}

struct ChildSearch {
    root: HWND,
    process_owner: (u32, u32),
    controls: Vec<NativeControl>,
}

unsafe extern "system" fn find_child(window: HWND, parameter: LPARAM) -> i32 {
    let search = unsafe { &mut *(parameter as *mut ChildSearch) };
    if window_owner(window) != search.process_owner
        || unsafe { GetAncestor(window, GA_PARENT) != search.root }
        || unsafe { IsWindowVisible(window) == 0 }
    {
        return 1;
    }
    let id = unsafe { GetDlgCtrlID(window) };
    if id <= 0 {
        return 1;
    }
    if let Some(kind) = control_kind(window) {
        search.controls.push(NativeControl { window, id, kind });
    }
    i32::from(search.controls.len() <= MAX_CHILDREN)
}

fn check_process(process: &OwnedHandle) -> Result<()> {
    let state = unsafe { WaitForSingleObject(process.as_raw_handle(), 0) };
    ensure!(
        state == WAIT_TIMEOUT,
        "launched process has exited or cannot be checked"
    );
    Ok(())
}

fn window_owner(window: HWND) -> (u32, u32) {
    let mut pid = 0;
    let thread = unsafe { GetWindowThreadProcessId(window, &mut pid) };
    (thread, pid)
}

fn window_style(window: HWND) -> u32 {
    unsafe { GetWindowLongPtrW(window, GWL_STYLE) as u32 }
}

fn control_kind(window: HWND) -> Option<&'static str> {
    let mut class = [0u16; 32];
    let length = unsafe { GetClassNameW(window, class.as_mut_ptr(), class.len() as i32) };
    let class = String::from_utf16_lossy(&class[..length as usize]).to_ascii_lowercase();
    match class.as_str() {
        "button" => Some("button"),
        "edit" => Some("edit"),
        "static" => Some("static"),
        _ => None,
    }
}

fn read_text(window: HWND) -> Result<String> {
    let mut buffer = vec![0u16; MAX_SNAPSHOT_UNITS + 2];
    let length = send(
        window,
        WM_GETTEXT,
        buffer.len(),
        buffer.as_mut_ptr() as LPARAM,
    )?;
    if length > MAX_SNAPSHOT_UNITS {
        bail!("native text exceeds the snapshot limit");
    }
    Ok(String::from_utf16_lossy(&buffer[..length]))
}

fn send(window: HWND, message: u32, word: usize, parameter: LPARAM) -> Result<usize> {
    let mut result = 0;
    let completed = unsafe {
        SendMessageTimeoutW(
            window,
            message,
            word,
            parameter,
            SMTO_ABORTIFHUNG | SMTO_BLOCK | SMTO_ERRORONEXIT,
            MESSAGE_TIMEOUT_MS,
            &mut result,
        )
    };
    ensure!(
        completed != 0,
        "Windows message {message:#x} failed or timed out"
    );
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::{Desktop, MAX_RECORD_MESSAGE_BYTES, RECORD_MESSAGE_TAG, read_text};
    use crate::scenario::Decision;
    use std::ptr::null_mut;
    use windows_sys::Win32::{
        Foundation::{HWND, LPARAM, LRESULT, WPARAM},
        System::DataExchange::COPYDATASTRUCT,
        System::LibraryLoader::GetModuleHandleW,
        UI::WindowsAndMessaging::{
            BM_CLICK, CreateWindowExW, DefWindowProcW, DestroyWindow, ES_MULTILINE, ES_READONLY,
            GetDlgItem, RegisterClassW, SW_HIDE, SendMessageW, SetWindowTextW, ShowWindow,
            WM_COMMAND, WM_COPYDATA, WNDCLASSW, WS_CHILD, WS_DISABLED, WS_OVERLAPPEDWINDOW,
            WS_VISIBLE,
        },
    };

    #[test]
    fn observes_native_controls_and_verifies_edit_and_button_effects() {
        let fixture = Fixture::new();
        let desktop = Desktop::attach(std::process::id()).expect("attach to test window");
        let initial = desktop.snapshot().expect("capture the initial state");

        assert_eq!(initial.title, "Native backend test fixture");
        assert_eq!(initial.controls.len(), 6);
        assert_eq!(
            initial
                .controls
                .iter()
                .take(5)
                .map(|control| (
                    control.id,
                    control.kind.as_str(),
                    control.text.as_str(),
                    control.enabled
                ))
                .collect::<Vec<_>>(),
            [
                (1, "static", "Pending", true),
                (2, "edit", "Initial", true),
                (3, "button", "Record decision", true),
                (5, "edit", "Read-only", true),
                (6, "button", "Disabled", false),
            ],
        );
        assert_eq!(initial.controls[5].id, 7);
        assert_eq!(initial.controls[5].text, "A policy rule.\r\n".repeat(900));

        assert!(desktop.set_text(4, "hidden").is_err());
        assert!(desktop.set_text(5, "read-only").is_err());
        assert!(desktop.set_text(3, "wrong control type").is_err());
        assert!(desktop.set_text(2, "embedded\0NUL").is_err());
        assert!(desktop.set_text(2, &"a".repeat(4097)).is_err());
        assert!(desktop.invoke(6).is_err());

        desktop.set_text(2, "Reviewed ✓").expect("set edit value");
        let mut prepared = Decision {
            case_id: "TEST-01".into(),
            status: "Ready".into(),
            amount: "42.00".into(),
            note: "Previously observed".into(),
        };
        assert!(desktop.record(3, &prepared).is_err());
        assert_eq!(desktop.snapshot().unwrap().controls[0].text, "Pending");
        prepared.note = "Reviewed ✓".into();
        assert!(desktop.record(2, &prepared).is_err());
        desktop
            .record(3, &prepared)
            .expect("record the current edit value");
        assert_eq!(desktop.snapshot().unwrap().controls[0].text, "Recorded");

        unsafe { SetWindowTextW(GetDlgItem(fixture.0, 1), wide("Pending").as_ptr()) };
        desktop.invoke(3).expect("invoke visible push button");
        let final_state = desktop.snapshot().expect("capture the outcome");
        assert_eq!(final_state.controls[0].text, "Recorded");
        assert_eq!(final_state.controls[1].text, "Reviewed ✓");

        unsafe { ShowWindow(fixture.0, SW_HIDE) };
        assert!(desktop.snapshot().is_err());
        assert!(desktop.invoke(3).is_err());
    }

    struct Fixture(HWND);

    impl Fixture {
        fn new() -> Self {
            let class = wide("DeskSureBackendTestWindow");
            let title = wide("Native backend test fixture");
            let instance = unsafe { GetModuleHandleW(std::ptr::null()) };
            let window_class = WNDCLASSW {
                lpfnWndProc: Some(window_proc),
                hInstance: instance,
                lpszClassName: class.as_ptr(),
                ..Default::default()
            };
            assert_ne!(unsafe { RegisterClassW(&window_class) }, 0);
            let window = unsafe {
                CreateWindowExW(
                    0,
                    class.as_ptr(),
                    title.as_ptr(),
                    WS_OVERLAPPEDWINDOW | WS_VISIBLE,
                    -1000,
                    -1000,
                    320,
                    240,
                    null_mut(),
                    null_mut(),
                    instance,
                    null_mut(),
                )
            };
            assert!(!window.is_null());
            let fixture = Self(window);
            let policy = "A policy rule.\r\n".repeat(900);
            for (id, class, text, style) in [
                (1, "Static", "Pending", WS_VISIBLE),
                (2, "Edit", "Initial", WS_VISIBLE),
                (3, "Button", "Record decision", WS_VISIBLE),
                (4, "Edit", "Hidden", 0),
                (5, "Edit", "Read-only", WS_VISIBLE | ES_READONLY as u32),
                (6, "Button", "Disabled", WS_VISIBLE | WS_DISABLED),
                (
                    7,
                    "Edit",
                    &policy,
                    WS_VISIBLE | (ES_READONLY | ES_MULTILINE) as u32,
                ),
            ] {
                let child = unsafe {
                    CreateWindowExW(
                        0,
                        wide(class).as_ptr(),
                        wide(text).as_ptr(),
                        WS_CHILD | style,
                        10,
                        id * 24,
                        160,
                        22,
                        window,
                        id as usize as _,
                        instance,
                        null_mut(),
                    )
                };
                assert!(!child.is_null());
            }
            fixture
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            unsafe { DestroyWindow(self.0) };
        }
    }

    unsafe extern "system" fn window_proc(
        hwnd: HWND,
        message: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        if message == WM_COMMAND && wparam == 3 {
            unsafe { SetWindowTextW(GetDlgItem(hwnd, 1), wide("Recorded").as_ptr()) };
            return 0;
        }
        if message == WM_COPYDATA {
            let packet = unsafe { &*(lparam as *const COPYDATASTRUCT) };
            let len = packet.cbData as usize;
            if packet.dwData != RECORD_MESSAGE_TAG
                || !(1..=MAX_RECORD_MESSAGE_BYTES).contains(&len)
                || packet.lpData.is_null()
            {
                return 0;
            }
            let bytes = unsafe { std::slice::from_raw_parts(packet.lpData.cast(), len) };
            let Ok(decision) = serde_json::from_slice::<Decision>(bytes) else {
                return 0;
            };
            let current = read_text(unsafe { GetDlgItem(hwnd, 2) });
            if current.as_ref().is_ok_and(|value| value == &decision.note)
                && decision.case_id == "TEST-01"
                && decision.status == "Ready"
                && decision.amount == "42.00"
            {
                unsafe { SendMessageW(GetDlgItem(hwnd, 3), BM_CLICK, 0, 0) };
                return 1;
            }
            return 0;
        }
        unsafe { DefWindowProcW(hwnd, message, wparam, lparam) }
    }

    fn wide(text: &str) -> Vec<u16> {
        text.encode_utf16().chain([0]).collect()
    }
}
