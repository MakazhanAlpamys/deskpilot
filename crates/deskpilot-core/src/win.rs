//! Direct Win32 window lookup and capture by HWND.
//!
//! xcap's window list skips windows owned by the calling process (and some
//! tool/cloaked windows), so an agent embedded in the same process as its
//! target app could not see it. We enumerate and capture ourselves.

use anyhow::{Result, anyhow, bail};
use image::RgbaImage;
use windows::Win32::Foundation::{HWND, LPARAM, POINT, RECT};
use windows::Win32::Graphics::Dwm::{DWMWA_CLOAKED, DwmGetWindowAttribute};
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::Storage::Xps::{PRINT_WINDOW_FLAGS, PrintWindow};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::BOOL;

#[derive(Debug, Clone)]
pub struct WinInfo {
    pub hwnd: isize,
    pub pid: u32,
    pub title: String,
    /// left, top, width, height in physical px.
    pub rect: [i32; 4],
}

fn info(hwnd: HWND) -> Option<WinInfo> {
    unsafe {
        if !IsWindowVisible(hwnd).as_bool() || IsIconic(hwnd).as_bool() {
            return None;
        }
        let mut cloaked = 0u32;
        if DwmGetWindowAttribute(
            hwnd,
            DWMWA_CLOAKED,
            (&mut cloaked as *mut u32).cast(),
            std::mem::size_of::<u32>() as u32,
        )
        .is_ok()
            && cloaked != 0
        {
            return None;
        }
        let mut pid = 0u32;
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
        let mut buf = [0u16; 512];
        let n = GetWindowTextW(hwnd, &mut buf);
        let mut r = RECT::default();
        GetWindowRect(hwnd, &mut r).ok()?;
        let (w, h) = (r.right - r.left, r.bottom - r.top);
        if w < 50 || h < 50 {
            return None;
        }
        Some(WinInfo {
            hwnd: hwnd.0 as isize,
            pid,
            title: String::from_utf16_lossy(&buf[..n.max(0) as usize]),
            rect: [r.left, r.top, w, h],
        })
    }
}

unsafe extern "system" fn collect(hwnd: HWND, lp: LPARAM) -> BOOL {
    let v = unsafe { &mut *(lp.0 as *mut Vec<WinInfo>) };
    if let Some(i) = info(hwnd) {
        v.push(i);
    }
    BOOL(1)
}

/// All visible, non-minimized, uncloaked top-level windows (including our own process).
pub fn windows() -> Vec<WinInfo> {
    let mut v: Vec<WinInfo> = Vec::new();
    unsafe {
        let _ = EnumWindows(Some(collect), LPARAM(&mut v as *mut _ as isize));
    }
    v
}

/// Largest visible window of `pid` whose title contains `title` (both optional).
pub fn find(pid: Option<u32>, title: Option<&str>) -> Result<WinInfo> {
    if title.is_some_and(|value| value.trim().is_empty()) {
        bail!("window title filter must contain non-whitespace text");
    }
    let t = title.map(str::to_lowercase);
    windows()
        .into_iter()
        .filter(|w| pid.is_none_or(|p| p == w.pid))
        .filter(|w| t.as_ref().is_none_or(|t| w.title.to_lowercase().contains(t)))
        .max_by_key(|w| w.rect[2] as i64 * w.rect[3] as i64)
        .ok_or_else(|| anyhow!("target window not found (pid {pid:?}, title {title:?}); is it running and not minimized?"))
}

/// Request foreground activation through Windows and check the result.
pub fn bring_to_front(hwnd: isize) -> bool {
    let window = HWND(hwnd as *mut _);
    unsafe {
        if !IsWindow(Some(window)).as_bool() {
            return false;
        }
        if GetForegroundWindow() == window {
            return true;
        }
        if IsIconic(window).as_bool() {
            let _ = ShowWindow(window, SW_RESTORE);
        }
        let _ = SetForegroundWindow(window);
    }
    for _ in 0..5 {
        if unsafe { GetForegroundWindow() } == window {
            return true;
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    unsafe { GetForegroundWindow() == window }
}

/// Owning process id of a live window, or None if the handle is no longer a window.
pub fn owner(hwnd: isize) -> Option<u32> {
    let h = HWND(hwnd as *mut _);
    unsafe {
        if !IsWindow(Some(h)).as_bool() {
            return None;
        }
        let mut pid = 0u32;
        GetWindowThreadProcessId(h, Some(&mut pid));
        (pid != 0).then_some(pid)
    }
}

/// Current window rect (physical px) of an HWND.
pub fn rect(hwnd: isize) -> Result<[i32; 4]> {
    let mut r = RECT::default();
    unsafe { GetWindowRect(HWND(hwnd as *mut _), &mut r) }
        .map_err(|e| anyhow!("GetWindowRect: {e}"))?;
    Ok([r.left, r.top, r.right - r.left, r.bottom - r.top])
}

pub fn owns_point(hwnd: isize, x: i32, y: i32) -> bool {
    unsafe {
        let at_point = WindowFromPoint(POINT { x, y });
        !at_point.0.is_null() && GetAncestor(at_point, GA_ROOT).0 as isize == hwnd
    }
}

/// Monitor DPI / window DPI: > 1 for windows that Windows bitmap-scales.
fn dpi_factor(h: HWND) -> f64 {
    use windows::Win32::UI::HiDpi::{GetDpiForMonitor, GetDpiForWindow, MDT_EFFECTIVE_DPI};
    unsafe {
        let wdpi = GetDpiForWindow(h);
        let mon = MonitorFromWindow(h, MONITOR_DEFAULTTONEAREST);
        let (mut dx, mut dy) = (0u32, 0u32);
        if wdpi == 0
            || GetDpiForMonitor(mon, MDT_EFFECTIVE_DPI, &mut dx, &mut dy).is_err()
            || dx == 0
        {
            return 1.0;
        }
        dx as f64 / wdpi as f64
    }
}

/// Capture one window by HWND with PrintWindow (works when covered by other windows).
pub fn capture(hwnd: isize) -> Result<RgbaImage> {
    let h = HWND(hwnd as *mut _);
    let [_, _, w, ht] = rect(hwnd)?;
    if w <= 0 || ht <= 0 {
        bail!("window has empty size");
    }
    unsafe {
        let screen = GetDC(None);
        let mem = CreateCompatibleDC(Some(screen));
        let bmp = CreateCompatibleBitmap(screen, w, ht);
        let old = SelectObject(mem, bmp.into());
        // PW_RENDERFULLCONTENT (2) also captures DirectComposition content.
        let mut ok = PrintWindow(h, mem, PRINT_WINDOW_FLAGS(2)).as_bool();
        if !ok {
            ok = PrintWindow(h, mem, PRINT_WINDOW_FLAGS(0)).as_bool();
        }
        let mut bi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: w,
                biHeight: -ht, // top-down
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut buf = vec![0u8; (w * ht * 4) as usize];
        let lines = GetDIBits(
            mem,
            bmp,
            0,
            ht as u32,
            Some(buf.as_mut_ptr() as *mut _),
            &mut bi,
            DIB_RGB_COLORS,
        );
        SelectObject(mem, old);
        let _ = DeleteObject(bmp.into());
        let _ = DeleteDC(mem);
        ReleaseDC(None, screen);
        if !ok || lines == 0 {
            bail!("PrintWindow capture failed");
        }
        // BGRA -> RGBA, force opaque.
        for px in buf.as_chunks_mut::<4>().0 {
            px.swap(0, 2);
            px[3] = 255;
        }
        let img = RgbaImage::from_raw(w as u32, ht as u32, buf)
            .ok_or_else(|| anyhow!("bad bitmap size"))?;
        // A DPI-unaware window is rendered by PrintWindow at its LOGICAL size in the
        // top-left corner of the bitmap (e.g. half size at 200 % scaling). Crop it;
        // callers resize to the physical window size.
        let f = dpi_factor(h);
        if f > 1.01 {
            let (lw, lh) = (
                ((w as f64) / f).round() as u32,
                ((ht as f64) / f).round() as u32,
            );
            return Ok(image::imageops::crop_imm(&img, 0, 0, lw.max(1), lh.max(1)).to_image());
        }
        Ok(img)
    }
}

#[cfg(test)]
mod tests {
    use super::find;

    #[test]
    fn rejects_blank_title_before_looking_for_a_window() {
        for title in ["", " \t", "\u{00a0}"] {
            let error = find(Some(u32::MAX), Some(title)).unwrap_err();
            assert_eq!(
                error.to_string(),
                "window title filter must contain non-whitespace text"
            );
        }
        let error = find(Some(u32::MAX), Some("  finite title  ")).unwrap_err();
        assert!(error.to_string().contains("target window not found"));
    }
}
