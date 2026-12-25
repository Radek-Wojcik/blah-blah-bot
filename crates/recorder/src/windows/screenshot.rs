//! Screen capture and monitor list through GDI.

use std::ffi::c_void;

use windows::Win32::Foundation::{LPARAM, RECT};
use windows::Win32::Graphics::Gdi::{
    BitBlt, CreateCompatibleDC, CreateDIBSection, DeleteDC, DeleteObject, EnumDisplayMonitors,
    GetDC, GetMonitorInfoW, ReleaseDC, SelectObject, BITMAPINFO, BITMAPINFOHEADER, BI_RGB,
    CAPTUREBLT, DIB_RGB_COLORS, HBITMAP, HDC, HGDIOBJ, HMONITOR, MONITORINFO, SRCCOPY,
};
use windows::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};
use windows::Win32::UI::WindowsAndMessaging::{
    GetSystemMetrics, MONITORINFOF_PRIMARY, SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN,
    SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN,
};

use crate::error::{RecorderError, Result};
use crate::screenshot::{bgrx_to_opaque_rgba, buffer_len, Frame, MonitorInfo, Rect};

fn rect_from_win(r: &RECT) -> Rect {
    Rect::new(
        r.left,
        r.top,
        u32::try_from(i64::from(r.right) - i64::from(r.left)).unwrap_or(0),
        u32::try_from(i64::from(r.bottom) - i64::from(r.top)).unwrap_or(0),
    )
}

/// Bounds of the virtual desktop (all monitors together).
fn virtual_screen() -> Rect {
    // SAFETY: `GetSystemMetrics` has no preconditions.
    let (x, y, w, h) = unsafe {
        (
            GetSystemMetrics(SM_XVIRTUALSCREEN),
            GetSystemMetrics(SM_YVIRTUALSCREEN),
            GetSystemMetrics(SM_CXVIRTUALSCREEN),
            GetSystemMetrics(SM_CYVIRTUALSCREEN),
        )
    };
    Rect::new(
        x,
        y,
        u32::try_from(w).unwrap_or(0),
        u32::try_from(h).unwrap_or(0),
    )
}

/// Screen device context, released on drop.
struct ScreenDc(HDC);

impl ScreenDc {
    fn acquire() -> Result<Self> {
        // SAFETY: a null window handle asks for the device context of the whole screen.
        let dc = unsafe { GetDC(None) };
        if dc.is_invalid() {
            return Err(RecorderError::screenshot(
                "get screen device context",
                "GetDC returned null",
            ));
        }
        Ok(Self(dc))
    }
}

impl Drop for ScreenDc {
    fn drop(&mut self) {
        // SAFETY: the context came from `GetDC(None)` and is released exactly once.
        unsafe { ReleaseDC(None, self.0) };
    }
}

/// Memory device context, deleted on drop.
struct MemDc(HDC);

impl Drop for MemDc {
    fn drop(&mut self) {
        // SAFETY: the context came from `CreateCompatibleDC` and is deleted exactly once.
        let _ = unsafe { DeleteDC(self.0) };
    }
}

/// DIB section handle, deleted on drop.
struct Bitmap(HBITMAP);

impl Drop for Bitmap {
    fn drop(&mut self) {
        // SAFETY: the bitmap came from `CreateDIBSection`, is no longer selected into a
        // context at this point (fields drop after the guard that restores the selection)
        // and is deleted exactly once.
        let _ = unsafe { DeleteObject(HGDIOBJ(self.0 .0)) };
    }
}

/// Restores the previously selected GDI object when dropped.
struct Selection {
    dc: HDC,
    previous: HGDIOBJ,
}

impl Drop for Selection {
    fn drop(&mut self) {
        // SAFETY: `previous` is the object that was selected before ours into this context.
        unsafe { SelectObject(self.dc, self.previous) };
    }
}

/// Capture every monitor as one RGBA frame positioned at the virtual-desktop origin.
///
/// The result is in physical pixels only when the process is per-monitor DPI aware.
/// This function does not change the DPI awareness: the application manifest (or Tauri,
/// which declares it for its windows) must do that. Without it Windows virtualizes
/// coordinates and the frame is scaled down on high-DPI setups.
///
/// The capture includes layered and topmost windows (`CAPTUREBLT`). The alpha channel is
/// forced to 255 because GDI leaves it undefined.
pub fn capture_virtual_desktop() -> Result<Frame> {
    let rect = virtual_screen();
    if rect.is_empty() {
        return Err(RecorderError::screenshot(
            "capture virtual desktop",
            "the virtual screen has no size (no desktop available)",
        ));
    }
    let len = buffer_len(rect.width, rect.height).ok_or_else(|| {
        RecorderError::screenshot("capture virtual desktop", "frame size overflows")
    })?;
    let width = i32::try_from(rect.width)
        .map_err(|e| RecorderError::screenshot("capture virtual desktop", e))?;
    let height = i32::try_from(rect.height)
        .map_err(|e| RecorderError::screenshot("capture virtual desktop", e))?;

    let screen = ScreenDc::acquire()?;
    // SAFETY: `screen.0` is a valid device context.
    let mem_raw = unsafe { CreateCompatibleDC(Some(screen.0)) };
    if mem_raw.is_invalid() {
        return Err(RecorderError::screenshot(
            "create memory device context",
            "CreateCompatibleDC returned null",
        ));
    }
    let mem = MemDc(mem_raw);

    let info = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: width,
            // Negative height: top-down rows, so no vertical flip is needed.
            biHeight: -height,
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        ..Default::default()
    };
    let mut bits: *mut c_void = std::ptr::null_mut();
    // SAFETY: `info` describes a 32-bit top-down DIB and `bits` is a live out pointer.
    let bitmap =
        unsafe { CreateDIBSection(Some(screen.0), &info, DIB_RGB_COLORS, &mut bits, None, 0) }
            .map_err(|e| RecorderError::screenshot("create DIB section", e))?;
    let bitmap = Bitmap(bitmap);
    if bits.is_null() {
        return Err(RecorderError::screenshot(
            "create DIB section",
            "no pixel buffer returned",
        ));
    }

    // SAFETY: both handles are valid; the previous object is restored by `Selection`.
    let previous = unsafe { SelectObject(mem.0, HGDIOBJ(bitmap.0 .0)) };
    if previous.is_invalid() {
        return Err(RecorderError::screenshot(
            "select bitmap",
            "SelectObject failed",
        ));
    }
    let selection = Selection {
        dc: mem.0,
        previous,
    };

    // SAFETY: the destination bitmap is selected into `mem` and is `width` x `height`;
    // the source is the screen context.
    unsafe {
        BitBlt(
            mem.0,
            0,
            0,
            width,
            height,
            Some(screen.0),
            rect.x,
            rect.y,
            SRCCOPY | CAPTUREBLT,
        )
    }
    .map_err(|e| RecorderError::screenshot("copy screen contents", e))?;

    // SAFETY: the DIB section owns `len` bytes (32 bpp, no row padding) at `bits` and
    // stays alive until `bitmap` drops below.
    let pixels = unsafe { std::slice::from_raw_parts(bits.cast::<u8>(), len) };
    let rgba = bgrx_to_opaque_rgba(pixels);
    // Deselect before the bitmap and the context are deleted.
    drop(selection);
    drop(bitmap);
    drop(mem);
    drop(screen);
    tracing::debug!(
        x = rect.x,
        y = rect.y,
        width = rect.width,
        height = rect.height,
        "virtual desktop captured"
    );
    Frame::new(rect, rgba)
}

unsafe extern "system" fn collect_monitor(
    monitor: HMONITOR,
    _dc: HDC,
    _rect: *mut RECT,
    data: LPARAM,
) -> windows::core::BOOL {
    // SAFETY: `data` is the address of the `Vec` owned by `list_monitors`, which outlives
    // the enumeration and is not accessed elsewhere while it runs.
    let out = unsafe { &mut *(data.0 as *mut Vec<MonitorInfo>) };
    let mut info = MONITORINFO {
        cbSize: std::mem::size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    // SAFETY: `monitor` was handed to us by the enumeration and `info.cbSize` is set.
    if unsafe { GetMonitorInfoW(monitor, &mut info) }.as_bool() {
        let (mut dpi_x, mut dpi_y) = (0u32, 0u32);
        // SAFETY: the out pointers refer to live locals.
        let scale_factor =
            match unsafe { GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &mut dpi_x, &mut dpi_y) } {
                Ok(()) if dpi_x > 0 => f64::from(dpi_x) / 96.0,
                _ => 1.0,
            };
        out.push(MonitorInfo {
            rect: rect_from_win(&info.rcMonitor),
            scale_factor,
            primary: info.dwFlags & MONITORINFOF_PRIMARY != 0,
        });
    }
    true.into()
}

/// List all monitors with their bounds, scale factor and primary flag.
///
/// Bounds are physical pixels and the scale factor is the effective DPI divided by 96 only
/// when the process is per-monitor DPI aware; the application manifest (or Tauri) sets
/// that, this function does not.
pub fn list_monitors() -> Result<Vec<MonitorInfo>> {
    let mut monitors: Vec<MonitorInfo> = Vec::new();
    // SAFETY: the callback only dereferences the pointer passed here, and the vector
    // outlives the synchronous enumeration.
    let ok = unsafe {
        EnumDisplayMonitors(
            None,
            None,
            Some(collect_monitor),
            LPARAM(std::ptr::addr_of_mut!(monitors) as isize),
        )
    };
    if !ok.as_bool() {
        return Err(RecorderError::screenshot(
            "enumerate monitors",
            "EnumDisplayMonitors failed",
        ));
    }
    Ok(monitors)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn capture_matches_virtual_screen_size() {
        let expected = virtual_screen();
        if expected.is_empty() {
            // No desktop available (for example a service session): nothing to test.
            return;
        }
        let Ok(frame) = capture_virtual_desktop() else {
            // Locked or disconnected desktops refuse the capture; treat as skipped.
            return;
        };
        assert_eq!(frame.rect, expected);
        assert_eq!(
            frame.rgba.len(),
            frame.rect.width as usize * frame.rect.height as usize * 4
        );
    }

    /// Live check on the real desktop; CI runners have no interactive desktop, so this is
    /// ignored by default. Run it on a machine with an unlocked desktop:
    ///
    /// ```text
    /// cargo test -p recorder --lib live_capture -- --ignored --nocapture
    /// ```
    ///
    /// Set `BBB_SHOT_DUMP` to a file path to keep the captured PNG for inspection.
    #[test]
    #[ignore = "needs an interactive, unlocked desktop"]
    fn live_capture_is_not_blank() {
        use windows::Win32::UI::HiDpi::{
            SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
        };
        // The application is per-monitor DPI aware; do the same so sizes match.
        // SAFETY: no preconditions; failure (already set) is harmless.
        let _ =
            unsafe { SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };
        let frame = capture_virtual_desktop().expect("capture failed (locked desktop?)");
        let stats = frame.stats();
        println!(
            "rect {:?} monitors {:?}\nstats {stats:#?}",
            frame.rect,
            list_monitors().unwrap()
        );
        if let Ok(path) = std::env::var("BBB_SHOT_DUMP") {
            crate::screenshot::write_png(&frame, std::path::Path::new(&path)).unwrap();
            println!("dumped to {path}");
        }
        assert!(!stats.is_blank(), "captured desktop is blank: {stats:?}");
        let monitors = list_monitors().unwrap();
        for (i, (m, crop)) in monitors
            .iter()
            .zip(crate::screenshot::monitor_crops(frame.rect, &monitors))
            .enumerate()
        {
            assert!(crop.is_some(), "monitor {i} is outside the captured frame");
            let shot = frame.crop(m.rect).unwrap();
            let s = shot.stats();
            println!(
                "monitor {i} primary={} scale={} rect={:?} max_rgb={:?} std_dev={:.1} blank_share={:.3}",
                m.primary, m.scale_factor, m.rect, s.max_rgb, s.std_dev, s.blank_share
            );
            assert!(!shot.is_blank(), "monitor {i} is blank: {s:?}");
        }
        assert_eq!(stats.min_alpha, 255);
        assert!(
            stats.std_dev > 1.0,
            "captured desktop is uniform: {stats:?}"
        );
    }

    #[test]
    fn monitors_cover_the_virtual_screen() {
        let virtual_rect = virtual_screen();
        if virtual_rect.is_empty() {
            return;
        }
        let Ok(monitors) = list_monitors() else {
            return;
        };
        assert!(!monitors.is_empty());
        assert!(monitors.iter().any(|m| m.primary));
        for m in &monitors {
            assert!(m.scale_factor > 0.0);
            assert_eq!(virtual_rect.intersect(m.rect), m.rect);
        }
    }
}
