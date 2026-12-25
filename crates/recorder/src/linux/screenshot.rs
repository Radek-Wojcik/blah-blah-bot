//! Screen capture and monitor list through X11.
//!
//! The capture is the root window of the X screen, which covers all monitors, so frame
//! coordinates are root-window pixels with the origin at (0, 0). Wayland sessions are refused:
//! XWayland only sees its own windows and gives black or partial images.

use x11rb::connection::Connection;
use x11rb::protocol::randr::{self, ConnectionExt as _};
use x11rb::protocol::xproto::{self, ConnectionExt as _};
use x11rb::rust_connection::RustConnection;

use crate::error::{RecorderError, Result};
use crate::screenshot::{bgrx_to_opaque_rgba, buffer_len, Frame, MonitorInfo, Rect};

/// Upper bound of the pixel data asked for in one `GetImage` request.
const STRIP_BYTES: usize = 4 * 1024 * 1024;
/// The only supported pixel size on the wire.
const BITS_PER_PIXEL: u8 = 32;
/// Channel masks (red, green, blue) of a BGRX pixel read as a little-endian number.
const BGRX_MASKS: (u32, u32, u32) = (0x00ff_0000, 0x0000_ff00, 0x0000_00ff);
/// DPI that stands for a scale factor of 1.0.
const BASE_DPI: f64 = 96.0;
/// X resource that desktops set to the DPI chosen by the user.
const DPI_RESOURCE: &str = "Xft.dpi";
/// First RandR version with `GetMonitors`.
const RANDR_VERSION: (u32, u32) = (1, 5);
/// Longest `RESOURCE_MANAGER` property read, in 4-byte units.
const RESOURCE_UNITS: u32 = 256 * 1024;

/// Capture every monitor as one opaque RGBA frame in physical pixels.
pub fn capture_virtual_desktop() -> Result<Frame> {
    let wayland_display = std::env::var("WAYLAND_DISPLAY").ok();
    let session_type = std::env::var("XDG_SESSION_TYPE").ok();
    if is_wayland_session(wayland_display.as_deref(), session_type.as_deref()) {
        return Err(RecorderError::screenshot(
            "capture virtual desktop",
            "screenshots need an X11 session for now, Wayland is not supported yet",
        ));
    }
    capture_root_window()
}

/// List all monitors with their bounds, scale factor and primary flag.
///
/// X has one DPI setting for the whole screen, so every monitor gets the same scale factor.
/// When no monitor is marked as primary, the first one counts as primary.
pub fn list_monitors() -> Result<Vec<MonitorInfo>> {
    let (connection, screen) = connect()?;
    let root = root_screen(&connection, screen)?.root;
    check_randr(&connection)?;
    let reply = connection
        .randr_get_monitors(root, true)
        .map_err(|e| RecorderError::screenshot("enumerate monitors", e))?
        .reply()
        .map_err(|e| RecorderError::screenshot("enumerate monitors", e))?;
    let scale_factor = read_scale_factor(&connection, root);
    Ok(monitor_list(&reply.monitors, scale_factor))
}

/// True when the values of `WAYLAND_DISPLAY` and `XDG_SESSION_TYPE` describe Wayland.
fn is_wayland_session(wayland_display: Option<&str>, session_type: Option<&str>) -> bool {
    wayland_display.is_some_and(|name| !name.is_empty())
        || session_type.is_some_and(|kind| kind.eq_ignore_ascii_case("wayland"))
}

fn connect() -> Result<(RustConnection, usize)> {
    x11rb::connect(None).map_err(|e| RecorderError::screenshot("connect to the X server", e))
}

fn root_screen(connection: &RustConnection, screen: usize) -> Result<&xproto::Screen> {
    connection.setup().roots.get(screen).ok_or_else(|| {
        RecorderError::screenshot("connect to the X server", "the default screen is missing")
    })
}

/// Read the whole root window, whatever the session type is.
fn capture_root_window() -> Result<Frame> {
    let (connection, screen) = connect()?;
    let screen = root_screen(&connection, screen)?;
    check_pixel_format(connection.setup(), screen)?;
    let geometry = connection
        .get_geometry(screen.root)
        .map_err(|e| RecorderError::screenshot("read screen size", e))?
        .reply()
        .map_err(|e| RecorderError::screenshot("read screen size", e))?;
    let rect = Rect::new(0, 0, geometry.width.into(), geometry.height.into());
    if rect.is_empty() {
        return Err(RecorderError::screenshot(
            "capture virtual desktop",
            "the X screen has no size",
        ));
    }
    let rgba = read_strips(&connection, screen.root, geometry.width, geometry.height)?;
    tracing::debug!(
        width = rect.width,
        height = rect.height,
        "virtual desktop captured"
    );
    Frame::new(rect, rgba)
}

/// Make sure that `GetImage` on the root window yields 32-bit BGRX pixels.
fn check_pixel_format(setup: &xproto::Setup, screen: &xproto::Screen) -> Result<()> {
    let bits_per_pixel = setup
        .pixmap_formats
        .iter()
        .find(|f| f.depth == screen.root_depth)
        .map(|f| f.bits_per_pixel);
    let masks = screen
        .allowed_depths
        .iter()
        .flat_map(|d| &d.visuals)
        .find(|v| v.visual_id == screen.root_visual)
        .map(|v| (v.red_mask, v.green_mask, v.blue_mask));
    let lsb_first = setup.image_byte_order == xproto::ImageOrder::LSB_FIRST;
    if is_bgrx(screen.root_depth, bits_per_pixel, lsb_first, masks) {
        return Ok(());
    }
    Err(RecorderError::screenshot(
        "check pixel format",
        format!(
            "unsupported screen format (depth {}, bits per pixel {bits_per_pixel:?}, \
             least significant byte first: {lsb_first}, channel masks {masks:x?}); \
             only 24 or 32-bit BGRX is supported",
            screen.root_depth
        ),
    ))
}

fn is_bgrx(
    depth: u8,
    bits_per_pixel: Option<u8>,
    lsb_first: bool,
    masks: Option<(u32, u32, u32)>,
) -> bool {
    matches!(depth, 24 | 32)
        && bits_per_pixel == Some(BITS_PER_PIXEL)
        && lsb_first
        && masks == Some(BGRX_MASKS)
}

/// The `(top, height)` of horizontal strips that cover an image, each within `max_bytes`
/// (at least one row per strip).
fn strips(width: u16, height: u16, max_bytes: usize) -> impl Iterator<Item = (u16, u16)> {
    let row_bytes = buffer_len(width.into(), 1).unwrap_or(usize::MAX).max(1);
    let rows = u16::try_from(max_bytes / row_bytes)
        .unwrap_or(u16::MAX)
        .max(1);
    (0..height)
        .step_by(rows.into())
        .map(move |top| (top, rows.min(height - top)))
}

/// Fetch the drawable strip by strip and convert it to opaque RGBA.
fn read_strips(
    connection: &RustConnection,
    root: xproto::Window,
    width: u16,
    height: u16,
) -> Result<Vec<u8>> {
    let overflow = || RecorderError::screenshot("capture virtual desktop", "frame size overflows");
    let len = buffer_len(width.into(), height.into()).ok_or_else(overflow)?;
    let mut rgba = Vec::with_capacity(len);
    for (top, rows) in strips(width, height, STRIP_BYTES) {
        // A screen is at most 32767 pixels high, the limit of X coordinates.
        let y = i16::try_from(top).map_err(|_| overflow())?;
        let image = connection
            .get_image(xproto::ImageFormat::Z_PIXMAP, root, 0, y, width, rows, !0)
            .map_err(|e| RecorderError::screenshot("copy screen contents", e))?
            .reply()
            .map_err(|e| RecorderError::screenshot("copy screen contents", e))?;
        rgba.extend_from_slice(&bgrx_to_opaque_rgba(&image.data));
    }
    Ok(rgba)
}

fn check_randr(connection: &RustConnection) -> Result<()> {
    let version = connection
        .randr_query_version(RANDR_VERSION.0, RANDR_VERSION.1)
        .map_err(|e| RecorderError::screenshot("query RandR", e))?
        .reply()
        .map_err(|e| RecorderError::screenshot("query RandR", e))?;
    if (version.major_version, version.minor_version) < RANDR_VERSION {
        return Err(RecorderError::screenshot(
            "query RandR",
            "the X server is older than RandR 1.5",
        ));
    }
    Ok(())
}

fn monitor_list(monitors: &[randr::MonitorInfo], scale_factor: f64) -> Vec<MonitorInfo> {
    let has_primary = monitors.iter().any(|m| m.primary);
    monitors
        .iter()
        .enumerate()
        .map(|(index, m)| MonitorInfo {
            rect: Rect::new(m.x.into(), m.y.into(), m.width.into(), m.height.into()),
            scale_factor,
            primary: m.primary || (!has_primary && index == 0),
        })
        .collect()
}

/// Scale factor from the resource database of the root window; 1.0 when it cannot be read.
fn read_scale_factor(connection: &RustConnection, root: xproto::Window) -> f64 {
    let reply = connection
        .get_property(
            false,
            root,
            xproto::AtomEnum::RESOURCE_MANAGER,
            xproto::AtomEnum::STRING,
            0,
            RESOURCE_UNITS,
        )
        .map_err(x11rb::errors::ReplyError::from)
        .and_then(|cookie| cookie.reply());
    match reply {
        Ok(property) => scale_factor_from_resources(&String::from_utf8_lossy(&property.value)),
        Err(e) => {
            tracing::warn!(error = %e, "X resources not read, assuming a scale factor of 1");
            1.0
        }
    }
}

/// `Xft.dpi` divided by 96, from the `name:\tvalue` lines of the resource database.
fn scale_factor_from_resources(resources: &str) -> f64 {
    resources
        .lines()
        .rev()
        .filter_map(|line| line.split_once(':'))
        .find(|(name, _)| name.trim() == DPI_RESOURCE)
        .and_then(|(_, value)| value.trim().parse::<f64>().ok())
        .filter(|dpi| dpi.is_finite() && *dpi > 0.0)
        .map_or(1.0, |dpi| dpi / BASE_DPI)
}

#[cfg(test)]
mod tests {
    use x11rb::wrapper::ConnectionExt as _;

    use super::*;

    #[test]
    fn wayland_is_recognised_from_either_variable() {
        assert!(is_wayland_session(Some("wayland-0"), None));
        assert!(is_wayland_session(None, Some("wayland")));
        assert!(is_wayland_session(Some("wayland-0"), Some("x11")));
        assert!(!is_wayland_session(None, Some("x11")));
        assert!(!is_wayland_session(Some(""), Some("tty")));
        assert!(!is_wayland_session(None, None));
    }

    #[test]
    fn only_bgrx_pixels_are_accepted() {
        let masks = Some(BGRX_MASKS);
        assert!(is_bgrx(24, Some(32), true, masks));
        assert!(is_bgrx(32, Some(32), true, masks));
        assert!(!is_bgrx(16, Some(16), true, masks));
        assert!(!is_bgrx(30, Some(32), true, masks));
        assert!(!is_bgrx(24, Some(24), true, masks));
        assert!(!is_bgrx(24, Some(32), false, masks));
        assert!(!is_bgrx(24, Some(32), true, Some((0xff, 0xff00, 0xff0000))));
        assert!(!is_bgrx(24, None, true, None));
    }

    #[test]
    fn strips_cover_the_image_without_overlap() {
        let parts: Vec<_> = strips(100, 25, 100 * 4 * 10).collect();
        assert_eq!(parts, [(0, 10), (10, 10), (20, 5)]);
        assert_eq!(strips(100, 3, 1).count(), 3, "a row is never split");
        assert_eq!(strips(100, 25, usize::MAX).collect::<Vec<_>>(), [(0, 25)]);
    }

    #[test]
    fn scale_factor_comes_from_xft_dpi() {
        let resources = "Xcursor.size:\t24\nXft.dpi:\t144\nXft.hinting:\t1\n";
        assert_eq!(scale_factor_from_resources(resources), 1.5);
        assert_eq!(scale_factor_from_resources(""), 1.0);
        assert_eq!(scale_factor_from_resources("Xft.dpi:\tlarge\n"), 1.0);
        assert_eq!(scale_factor_from_resources("Xft.dpi:\t0\n"), 1.0);
    }

    fn randr_monitor(x: i16, primary: bool) -> randr::MonitorInfo {
        randr::MonitorInfo {
            x,
            width: 1920,
            height: 1080,
            primary,
            ..Default::default()
        }
    }

    #[test]
    fn exactly_one_monitor_is_primary() {
        let flags = |monitors: &[randr::MonitorInfo]| {
            let list = monitor_list(monitors, 1.0);
            list.iter().map(|m| m.primary).collect::<Vec<_>>()
        };
        let marked = [randr_monitor(0, false), randr_monitor(1920, true)];
        assert_eq!(flags(&marked), [false, true]);
        let unmarked = [randr_monitor(0, false), randr_monitor(1920, false)];
        assert_eq!(flags(&unmarked), [true, false]);
        assert_eq!(
            monitor_list(&marked, 1.25)[1].rect,
            Rect::new(1920, 0, 1920, 1080)
        );
    }

    /// Show an unmanaged window filled with one colour; it lives as long as the connection.
    fn show_window(connection: &RustConnection, screen: usize, rect: (i16, i16), colour: u32) {
        let screen = &connection.setup().roots[screen];
        let window = connection.generate_id().unwrap();
        let attributes = xproto::CreateWindowAux::new()
            .background_pixel(colour)
            .override_redirect(1);
        connection
            .create_window(
                screen.root_depth,
                window,
                screen.root,
                rect.0,
                rect.1,
                200,
                200,
                0,
                xproto::WindowClass::INPUT_OUTPUT,
                screen.root_visual,
                &attributes,
            )
            .unwrap();
        connection.map_window(window).unwrap();
        connection.sync().unwrap();
    }

    #[test]
    #[ignore = "needs an X server"]
    fn capture_has_the_colours_of_the_screen() {
        let (connection, screen) = connect().unwrap();
        let root = &connection.setup().roots[screen];
        let (width, height) = (root.width_in_pixels, root.height_in_pixels);
        // Put the window across the border of the first two strips, if there are two.
        let border = strips(width, height, STRIP_BYTES).next().unwrap().1;
        let top = i16::try_from(border.min(height - 100)).unwrap() - 100;
        show_window(&connection, screen, (40, top), 0x0033_6699);

        let frame = capture_root_window().unwrap();

        assert_eq!(frame.rect, Rect::new(0, 0, width.into(), height.into()));
        assert_eq!(frame.stats().min_alpha, 255);
        let window = frame.crop(Rect::new(40, i32::from(top), 200, 200)).unwrap();
        assert_eq!(window.rgba, [0x33, 0x66, 0x99, 255].repeat(200 * 200));
    }

    #[test]
    #[ignore = "needs an X server"]
    fn monitors_lie_on_the_screen() {
        let (connection, screen) = connect().unwrap();
        let root = &connection.setup().roots[screen];
        let desktop = Rect::new(
            0,
            0,
            root.width_in_pixels.into(),
            root.height_in_pixels.into(),
        );
        let monitors = list_monitors().unwrap();
        assert!(!monitors.is_empty());
        assert_eq!(monitors.iter().filter(|m| m.primary).count(), 1);
        for m in &monitors {
            assert!(m.scale_factor > 0.0);
            assert_eq!(desktop.intersect(m.rect), m.rect);
        }
    }
}
