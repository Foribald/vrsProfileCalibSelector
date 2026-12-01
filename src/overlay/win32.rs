//! Layered, top-most, click-through, never-focused window. **Owner: Agent C.**
//!
//! `WS_POPUP` with `WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_TOPMOST | WS_EX_NOACTIVATE |
//! WS_EX_TOOLWINDOW`; show with `SW_SHOWNOACTIVATE`; per-monitor-v2 DPI aware. The game must
//! never lose focus (verify with `GetForegroundWindow` before/after).
//!
//! # Threads and wake-up
//!
//! * The *overlay thread* owns the window and its message loop (`GetMessageW`, no polling).
//! * A tiny *forwarder thread* blocks on the public [`OverlayCmd`] channel. For each command it
//!   hands the command to the overlay thread through a second channel and posts
//!   [`WM_OVERLAY_CMD`] to the window, which wakes the message loop.
//!
//! # Status auto-hide
//!
//! The overlay hides itself: a `Show` model carrying `OverlayStatus::Applied` disappears after
//! [`APPLIED_MS`] (1 s), `OverlayStatus::Failed` after [`FAILED_MS`] (2 s), counted from the first
//! `Show` that carries that status (re-sending the identical status does not extend it). The
//! engine does not need to send `Hide` for that, but it may at any time.
//!
//! # Rendering
//!
//! The frame is composed in software into a premultiplied BGRA buffer and pushed with
//! `UpdateLayeredWindow` (per-pixel alpha). Panel and highlight bar are anti-aliased rounded
//! rectangles; text is rasterised by GDI (grayscale anti-aliasing) into a scratch DIB and used as
//! a coverage mask, so the text can be any colour on a translucent panel. Symbols (`▶ • ✓ ✗`)
//! use the "Segoe UI Symbol" font, which GDI would not pick as a fallback on its own.
//!
//! # Units
//!
//! `font_px` and `offset` are logical pixels at 96 DPI and are scaled by the DPI of the monitor
//! the overlay is placed on. `monitor` 0 is the primary monitor, the others follow in system
//! enumeration order; an out-of-range index falls back to the primary monitor.

use std::{
    cell::RefCell,
    ffi::c_void,
    panic::{AssertUnwindSafe, catch_unwind},
    sync::mpsc,
};

use crossbeam_channel::{Receiver, Sender};
use windows::{
    Win32::{
        Foundation::{COLORREF, HINSTANCE, HWND, LPARAM, LRESULT, POINT, RECT, SIZE, WPARAM},
        Graphics::Gdi::{
            AC_SRC_ALPHA, AC_SRC_OVER, ANTIALIASED_QUALITY, BI_RGB, BITMAPINFO, BITMAPINFOHEADER,
            BLENDFUNCTION, CLIP_DEFAULT_PRECIS, CreateCompatibleDC, CreateDIBSection, CreateFontW,
            DEFAULT_CHARSET, DEFAULT_PITCH, DIB_RGB_COLORS, DeleteDC, DeleteObject,
            EnumDisplayMonitors, FF_DONTCARE, FW_NORMAL, FW_SEMIBOLD, GetDC, GetMonitorInfoW,
            GetTextExtentPoint32W, HBITMAP, HDC, HFONT, HGDIOBJ, HMONITOR, MONITORINFO,
            OUT_DEFAULT_PRECIS, ReleaseDC, SelectObject, SetBkMode, SetTextColor, TRANSPARENT,
            TextOutW,
        },
        System::LibraryLoader::GetModuleHandleW,
        UI::{
            HiDpi::{
                DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, GetDpiForMonitor, MDT_EFFECTIVE_DPI,
                SetThreadDpiAwarenessContext,
            },
            WindowsAndMessaging::{
                CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW,
                GetForegroundWindow, GetMessageW, GetSystemMetrics, GetWindowTextW, HTTRANSPARENT,
                HWND_TOPMOST, KillTimer, MA_NOACTIVATE, MSG, PostMessageW, PostQuitMessage,
                RegisterClassExW, SM_CXSCREEN, SM_CYSCREEN, SW_HIDE, SW_SHOWNOACTIVATE,
                SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SetTimer, SetWindowPos, ShowWindow,
                TranslateMessage, ULW_ALPHA, UpdateLayeredWindow, WM_APP, WM_DESTROY,
                WM_MOUSEACTIVATE, WM_NCHITTEST, WM_TIMER, WNDCLASSEXW, WS_EX_LAYERED,
                WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_EX_TRANSPARENT, WS_POPUP,
            },
        },
    },
    core::{PCWSTR, w},
};

use crate::core::{
    settings::{Anchor, OverlaySettings},
    types::{OverlayCmd, OverlayModel, OverlayStatus},
};

/// Posted by the forwarder thread to wake the message loop: "commands are waiting".
pub const WM_OVERLAY_CMD: u32 = WM_APP + 1;
const TIMER_STATUS: usize = 1;

/// How long an `Applied` status stays on screen.
pub const APPLIED_MS: u32 = 1000;
/// How long a `Failed` status stays on screen.
pub const FAILED_MS: u32 = 2000;

const CLASS_NAME: PCWSTR = w!("VrsProfileCalibSelectorOverlay");

// --------------------------------------------------------------------------- pure helpers

/// Top-left corner of a `size` window anchored inside `monitor` (`left, top, right, bottom`).
/// `offset` is the distance from the anchor corner, pointing inwards (for `Center` it is a plain
/// shift).
pub fn anchor_origin(
    anchor: Anchor,
    monitor: (i32, i32, i32, i32),
    size: (i32, i32),
    offset: (i32, i32),
) -> (i32, i32) {
    let (l, t, r, b) = monitor;
    let (w, h) = size;
    let (ox, oy) = offset;
    match anchor {
        Anchor::TopLeft => (l + ox, t + oy),
        Anchor::TopRight => (r - w - ox, t + oy),
        Anchor::BottomLeft => (l + ox, b - h - oy),
        Anchor::BottomRight => (r - w - ox, b - h - oy),
        Anchor::Center => ((l + r - w) / 2 + ox, (t + b - h) / 2 + oy),
    }
}

fn status_ttl_ms(status: &OverlayStatus) -> Option<u32> {
    match status {
        OverlayStatus::None => None,
        OverlayStatus::Applied(_) => Some(APPLIED_MS),
        OverlayStatus::Failed(_) => Some(FAILED_MS),
    }
}

// --------------------------------------------------------------------------- GDI guards

struct Dc(HDC);
impl Drop for Dc {
    fn drop(&mut self) {
        // SAFETY: the DC was created by CreateCompatibleDC and is deleted exactly once.
        unsafe {
            let _ = DeleteDC(self.0);
        }
    }
}

struct Gdi(HGDIOBJ);
impl Drop for Gdi {
    fn drop(&mut self) {
        // SAFETY: the object was created by us, is not selected into a DC any more and is
        // deleted exactly once.
        unsafe {
            let _ = DeleteObject(self.0);
        }
    }
}

/// A 32-bit top-down DIB section selected into its own memory DC.
struct Dib {
    // Field order = drop order: the DC (which still has the bitmap selected) goes first.
    dc: Dc,
    _bmp: Gdi,
    bits: *mut u32,
    w: i32,
    h: i32,
}

impl Dib {
    fn new(w: i32, h: i32) -> Option<Dib> {
        if w <= 0 || h <= 0 {
            return None;
        }
        let bmi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: w,
                biHeight: -h, // top-down
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut bits: *mut c_void = std::ptr::null_mut();
        // SAFETY: `bmi` is a valid BITMAPINFO and `bits` receives the section's pixel pointer,
        // which stays valid for the lifetime of the bitmap handle that `Dib` owns.
        unsafe {
            let dc = Dc(CreateCompatibleDC(None));
            let bmp: HBITMAP =
                CreateDIBSection(Some(dc.0), &bmi, DIB_RGB_COLORS, &mut bits, None, 0).ok()?;
            if bits.is_null() {
                let _ = DeleteObject(HGDIOBJ(bmp.0));
                return None;
            }
            SelectObject(dc.0, HGDIOBJ(bmp.0));
            Some(Dib {
                dc,
                _bmp: Gdi(HGDIOBJ(bmp.0)),
                bits: bits.cast(),
                w,
                h,
            })
        }
    }

    fn pixels(&self) -> &[u32] {
        // SAFETY: `bits` points to w*h u32 pixels owned by the DIB section, alive as long as
        // `self`; the GDI calls that write to it are finished when this is read.
        unsafe { std::slice::from_raw_parts(self.bits, (self.w * self.h) as usize) }
    }

    fn pixels_mut(&mut self) -> &mut [u32] {
        // SAFETY: as in `pixels`, with exclusive access through `&mut self`.
        unsafe { std::slice::from_raw_parts_mut(self.bits, (self.w * self.h) as usize) }
    }
}

/// Make the app's embedded Instrument Sans available to GDI (process-private, once). If this
/// fails GDI falls back to a system font.
fn register_fonts() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        for bytes in [
            &include_bytes!("../../assets/fonts/InstrumentSans-Regular.ttf")[..],
            &include_bytes!("../../assets/fonts/InstrumentSans-SemiBold.ttf")[..],
        ] {
            let mut count = 0u32;
            // SAFETY: GDI copies the font data; the pointer and length describe a valid slice.
            let handle = unsafe {
                windows::Win32::Graphics::Gdi::AddFontMemResourceEx(
                    bytes.as_ptr() as *const core::ffi::c_void,
                    bytes.len() as u32,
                    None,
                    // Declared `*const` by the bindings, but Windows writes the count here.
                    std::ptr::addr_of_mut!(count) as *const u32,
                )
            };
            if handle.is_invalid() || count == 0 {
                tracing::warn!("overlay: could not register the Instrument Sans font");
            }
        }
    });
}

fn make_font(height_px: i32, weight: i32, face: PCWSTR) -> Gdi {
    // SAFETY: plain GDI call; `face` is a valid NUL-terminated wide string.
    let font: HFONT = unsafe {
        CreateFontW(
            -height_px,
            0,
            0,
            0,
            weight,
            0,
            0,
            0,
            DEFAULT_CHARSET,
            OUT_DEFAULT_PRECIS,
            CLIP_DEFAULT_PRECIS,
            ANTIALIASED_QUALITY,
            (DEFAULT_PITCH.0 | FF_DONTCARE.0) as u32,
            face,
        )
    };
    Gdi(HGDIOBJ(font.0))
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().collect()
}

/// Measured width and height of `text` in the font currently selected into `dc`.
fn text_size(dc: HDC, text: &str) -> (i32, i32) {
    let w = wide(text);
    let mut size = SIZE::default();
    // SAFETY: valid DC and output pointer.
    unsafe {
        let _ = GetTextExtentPoint32W(dc, &w, &mut size);
    }
    (size.cx, size.cy)
}

fn select(dc: HDC, font: &Gdi) {
    // SAFETY: both handles are valid; the previous font is not needed (DC is scratch).
    unsafe {
        SelectObject(dc, font.0);
    }
}

// --------------------------------------------------------------------------- software frame

/// A rendered overlay image: premultiplied BGRA, top-down, `w * h` pixels.
pub struct Frame {
    pub w: i32,
    pub h: i32,
    pub px: Vec<u32>,
}

type Rgb = (u8, u8, u8);

// VRS DirectForce design system (docs/vrs_directforce_design_system.md): carbon surface, racing
// crimson for the highlighted entry, telemetry teal for the active entry and success.
const PANEL: Rgb = (0x10, 0x13, 0x1A); // surface
const PANEL_ALPHA: f32 = 0.96;
const BAR: Rgb = (0xE1, 0x1D, 0x48); // primary-container (crimson)
const BAR_ALPHA: f32 = 0.95;
const C_TITLE: Rgb = (0xAC, 0x88, 0x89); // outline
const C_ITEM: Rgb = (0xE0, 0xE2, 0xEC); // on-surface
const C_HIGHLIGHT: Rgb = (0xFF, 0xFA, 0xF9); // on-primary-container
const C_ACTIVE: Rgb = (0x74, 0xD8, 0xBD); // tertiary (teal)
const C_OK: Rgb = (0x74, 0xD8, 0xBD);
const C_ERR: Rgb = (0xFF, 0xB4, 0xAB); // error

fn pack(r: f32, g: f32, b: f32, a: f32) -> u32 {
    let q = |v: f32| (v.clamp(0.0, 255.0) + 0.5) as u32;
    (q(a * 255.0) << 24) | (q(r) << 16) | (q(g) << 8) | q(b)
}

/// Source-over of a straight-alpha colour with coverage `cov` onto a premultiplied pixel.
fn blend(dst: &mut u32, c: Rgb, alpha: f32, cov: f32) {
    let sa = (alpha * cov).clamp(0.0, 1.0);
    if sa <= 0.0 {
        return;
    }
    let d = *dst;
    let (da, dr, dg, db) = (
        (d >> 24) as f32 / 255.0,
        ((d >> 16) & 0xff) as f32,
        ((d >> 8) & 0xff) as f32,
        (d & 0xff) as f32,
    );
    let k = 1.0 - sa;
    *dst = pack(
        c.0 as f32 * sa + dr * k,
        c.1 as f32 * sa + dg * k,
        c.2 as f32 * sa + db * k,
        sa + da * k,
    );
}

/// Anti-aliased rounded rectangle (`x0,y0,x1,y1` exclusive) source-over onto `buf`.
fn fill_rrect(buf: &mut [u32], w: i32, rect: (i32, i32, i32, i32), radius: f32, c: Rgb, a: f32) {
    let (x0, y0, x1, y1) = rect;
    let (cx, cy) = ((x0 + x1) as f32 / 2.0, (y0 + y1) as f32 / 2.0);
    let (hx, hy) = ((x1 - x0) as f32 / 2.0, (y1 - y0) as f32 / 2.0);
    let r = radius.min(hx).min(hy);
    for y in y0..y1 {
        for x in x0..x1 {
            let (px, py) = (x as f32 + 0.5 - cx, y as f32 + 0.5 - cy);
            let (qx, qy) = (px.abs() - (hx - r), py.abs() - (hy - r));
            let d = qx.max(0.0).hypot(qy.max(0.0)) + qx.max(qy).min(0.0) - r;
            let cov = (0.5 - d).clamp(0.0, 1.0);
            if cov > 0.0
                && let Some(p) = buf.get_mut((y * w + x) as usize)
            {
                blend(p, c, a, cov);
            }
        }
    }
}

enum Row<'a> {
    Title(&'a str),
    Item {
        text: &'a str,
        highlight: bool,
        active: bool,
        countdown: Option<String>,
    },
    Status {
        ok: bool,
        text: &'a str,
    },
}

/// A piece of text to draw: position, glyph font, colour.
struct Run {
    text: String,
    x: i32,
    y: i32,
    symbol: bool,
    bold: bool,
    color: Rgb,
}

/// Cut `text` so that it is at most `max_w` wide, ending in an ellipsis when shortened.
/// The font to measure with must already be selected into `dc`.
fn fit(dc: HDC, text: &str, max_w: i32) -> String {
    if text_size(dc, text).0 <= max_w {
        return text.to_owned();
    }
    let mut chars: Vec<char> = text.chars().collect();
    while !chars.is_empty() {
        chars.pop();
        let cand: String = chars.iter().collect::<String>() + "\u{2026}";
        if text_size(dc, &cand).0 <= max_w {
            return cand;
        }
    }
    "\u{2026}".to_owned()
}

/// Render `model` at the given font height (device pixels). `None` if there is nothing to draw
/// or GDI resources cannot be created.
pub fn render_frame(model: &OverlayModel, font_px: i32) -> Option<Frame> {
    let font_px = font_px.max(8);
    register_fonts();
    let font = make_font(font_px, FW_NORMAL.0 as i32, w!("Instrument Sans"));
    let font_bold = make_font(font_px, FW_SEMIBOLD.0 as i32, w!("Instrument Sans"));
    let sym_px = (font_px as f32 * 0.8).round() as i32;
    let font_sym = make_font(sym_px, FW_NORMAL.0 as i32, w!("Segoe UI Symbol"));

    let mut rows: Vec<Row> = Vec::new();
    if !model.title.is_empty() {
        rows.push(Row::Title(&model.title));
    }
    for (i, item) in model.items.iter().enumerate() {
        let highlight = i == model.highlight;
        rows.push(Row::Item {
            text: item,
            highlight,
            active: model.active == Some(i),
            countdown: highlight
                .then(|| model.countdown_s.map(|s| format!("{s}s")))
                .flatten(),
        });
    }
    match &model.status {
        OverlayStatus::None => {}
        OverlayStatus::Applied(n) => rows.push(Row::Status { ok: true, text: n }),
        OverlayStatus::Failed(r) => rows.push(Row::Status { ok: false, text: r }),
    }
    if rows.is_empty() {
        return None;
    }

    // ---- metrics (scratch DC)
    // SAFETY: plain GDI call.
    let scratch = Dc(unsafe { CreateCompatibleDC(None) });
    let dc = scratch.0;
    let line_h = (font_px as f32 * 1.42).round() as i32;
    let pad = (font_px as f32 * 0.65).round() as i32;
    let gap = (font_px as f32 * 0.4).round() as i32;
    let sep = (font_px as f32 * 0.25).round() as i32;
    let max_text_w = font_px * 16;
    let cd_gap = font_px * 2;

    select(dc, &font_sym);
    let caret_w = text_size(dc, "\u{25B6}").0;
    let dot_w = text_size(dc, "\u{2022}").0;
    let mark_w = text_size(dc, "\u{2713}").0.max(text_size(dc, "\u{2717}").0);
    let sym_h = text_size(dc, "\u{25B6}").1;
    select(dc, &font);
    let cd_w = text_size(dc, "88s").0;
    let txt_h = text_size(dc, "Ag").1;
    let name_x = pad + caret_w + gap + dot_w + gap;
    let status_x = pad + mark_w + gap;

    // Fit texts and find the widest line.
    let mut content_w = 0; // width of the area right of `pad`
    let mut longest_item = 0;
    let mut has_countdown = false;
    let mut texts: Vec<String> = Vec::with_capacity(rows.len());
    for row in &rows {
        match row {
            Row::Title(t) => {
                select(dc, &font_bold);
                let t = fit(dc, t, max_text_w);
                content_w = content_w.max(text_size(dc, &t).0);
                texts.push(t);
            }
            Row::Item {
                text, countdown, ..
            } => {
                select(dc, &font);
                let t = fit(dc, text, max_text_w);
                let tw = text_size(dc, &t).0;
                longest_item = longest_item.max(tw);
                content_w = content_w.max(name_x - pad + tw);
                has_countdown |= countdown.is_some();
                texts.push(t);
            }
            Row::Status { text, .. } => {
                select(dc, &font_bold);
                let t = fit(dc, text, max_text_w);
                content_w = content_w.max(status_x - pad + text_size(dc, &t).0);
                texts.push(t);
            }
        }
    }
    if has_countdown {
        // Reserve room so the countdown never touches the longest name.
        content_w = content_w.max(name_x - pad + longest_item + cd_gap + cd_w);
    }
    content_w = content_w.max(font_px * 8);

    let width = pad * 2 + content_w;
    let multi = rows.len() > 1;
    let n_sep = rows
        .iter()
        .enumerate()
        .filter(|(i, r)| match r {
            Row::Title(_) => multi,
            Row::Status { .. } => *i > 0,
            Row::Item { .. } => false,
        })
        .count() as i32;
    let height = pad * 2 + rows.len() as i32 * line_h + n_sep * sep;

    // ---- layout runs + highlight bar
    let mut runs: Vec<Run> = Vec::new();
    let mut bar: Option<(i32, i32, i32, i32)> = None;
    let mut y = pad;
    for (i, (row, text)) in rows.iter().zip(&texts).enumerate() {
        if i > 0 && matches!(row, Row::Status { .. }) {
            y += sep;
        }
        let ty = y + (line_h - txt_h) / 2;
        let sy = y + (line_h - sym_h) / 2;
        match row {
            Row::Title(_) => {
                runs.push(Run {
                    text: text.clone(),
                    x: pad,
                    y: ty,
                    symbol: false,
                    bold: true,
                    color: C_TITLE,
                });
            }
            Row::Item {
                highlight,
                active,
                countdown,
                ..
            } => {
                if *highlight {
                    bar = Some((pad / 2, y, width - pad / 2, y + line_h));
                    runs.push(Run {
                        text: "\u{25B6}".into(),
                        x: pad,
                        y: sy,
                        symbol: true,
                        bold: false,
                        color: C_HIGHLIGHT,
                    });
                }
                if *active {
                    runs.push(Run {
                        text: "\u{2022}".into(),
                        x: pad + caret_w + gap,
                        y: sy,
                        symbol: true,
                        bold: false,
                        color: if *highlight { C_HIGHLIGHT } else { C_ACTIVE },
                    });
                }
                runs.push(Run {
                    text: text.clone(),
                    x: name_x,
                    y: ty,
                    symbol: false,
                    bold: *highlight,
                    color: if *highlight { C_HIGHLIGHT } else { C_ITEM },
                });
                if let Some(cd) = countdown {
                    select(dc, &font_bold);
                    let w = text_size(dc, cd).0;
                    runs.push(Run {
                        text: cd.clone(),
                        x: width - pad - w,
                        y: ty,
                        symbol: false,
                        bold: true,
                        color: C_HIGHLIGHT,
                    });
                }
            }
            Row::Status { ok, .. } => {
                let color = if *ok { C_OK } else { C_ERR };
                runs.push(Run {
                    text: if *ok { "\u{2713}" } else { "\u{2717}" }.into(),
                    x: pad,
                    y: sy,
                    symbol: true,
                    bold: false,
                    color,
                });
                runs.push(Run {
                    text: text.clone(),
                    x: status_x,
                    y: ty,
                    symbol: false,
                    bold: true,
                    color,
                });
            }
        }
        y += line_h;
        if i == 0 && matches!(row, Row::Title(_)) && multi {
            y += sep;
        }
    }

    // ---- text mask: white text on black, coverage = green channel
    let mask = Dib::new(width, height)?;
    // SAFETY: valid DC; plain GDI state calls. Text is drawn only into our own scratch DIB.
    unsafe {
        SetBkMode(mask.dc.0, TRANSPARENT);
        SetTextColor(mask.dc.0, COLORREF(0x00FF_FFFF));
    }
    let mut boxes = Vec::with_capacity(runs.len());
    for run in &runs {
        let f = if run.symbol {
            &font_sym
        } else if run.bold {
            &font_bold
        } else {
            &font
        };
        select(mask.dc.0, f);
        let wtxt = wide(&run.text);
        let (tw, th) = text_size(mask.dc.0, &run.text);
        // SAFETY: valid DC and UTF-16 slice.
        unsafe {
            let _ = TextOutW(mask.dc.0, run.x, run.y, &wtxt);
        }
        boxes.push((run.x, run.y, run.x + tw, run.y + th));
    }

    // ---- compose
    let mut px = vec![0u32; (width * height) as usize];
    let radius = (font_px as f32 * 0.6).max(6.0);
    fill_rrect(
        &mut px,
        width,
        (0, 0, width, height),
        radius,
        PANEL,
        PANEL_ALPHA,
    );
    if let Some(b) = bar {
        fill_rrect(&mut px, width, b, (line_h as f32) * 0.28, BAR, BAR_ALPHA);
    }
    let m = mask.pixels();
    for (run, &(x0, y0, x1, y1)) in runs.iter().zip(&boxes) {
        for yy in y0.max(0)..y1.min(height) {
            for xx in x0.max(0)..x1.min(width) {
                let i = (yy * width + xx) as usize;
                let cov = ((m[i] >> 8) & 0xff) as f32 / 255.0;
                if cov > 0.0 {
                    blend(&mut px[i], run.color, 1.0, cov);
                }
            }
        }
    }
    Some(Frame {
        w: width,
        h: height,
        px,
    })
}

// --------------------------------------------------------------------------- monitors

#[derive(Clone, Copy)]
struct Monitor {
    handle: HMONITOR,
    rect: (i32, i32, i32, i32),
    primary: bool,
}

unsafe extern "system" fn enum_monitor_proc(
    hmon: HMONITOR,
    _dc: HDC,
    _rect: *mut RECT,
    data: LPARAM,
) -> windows::core::BOOL {
    // SAFETY: `data` is the `&mut Vec<Monitor>` passed by `monitors()`, valid for the call.
    let out = unsafe { &mut *(data.0 as *mut Vec<Monitor>) };
    let mut info = MONITORINFO {
        cbSize: size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    // SAFETY: valid monitor handle and correctly sized struct.
    if unsafe { GetMonitorInfoW(hmon, &mut info) }.as_bool() {
        let r = info.rcMonitor;
        out.push(Monitor {
            handle: hmon,
            rect: (r.left, r.top, r.right, r.bottom),
            primary: info.dwFlags & 1 != 0,
        });
    }
    true.into()
}

/// Monitors with the primary first, the rest in enumeration order.
fn monitors() -> Vec<Monitor> {
    let mut list: Vec<Monitor> = Vec::new();
    // SAFETY: the callback only touches the Vec that we pass by pointer and outlives the call.
    unsafe {
        let _ = EnumDisplayMonitors(
            None,
            None,
            Some(enum_monitor_proc),
            LPARAM(&mut list as *mut Vec<Monitor> as isize),
        );
    }
    list.sort_by_key(|m| !m.primary); // stable: primary first
    if list.is_empty() {
        // SAFETY: no preconditions.
        let (w, h) = unsafe { (GetSystemMetrics(SM_CXSCREEN), GetSystemMetrics(SM_CYSCREEN)) };
        list.push(Monitor {
            handle: HMONITOR::default(),
            rect: (0, 0, w, h),
            primary: true,
        });
    }
    list
}

fn monitor_scale(m: &Monitor) -> f32 {
    let (mut x, mut y) = (96u32, 96u32);
    // SAFETY: valid output pointers; failure leaves the 96 DPI default.
    let ok = unsafe { GetDpiForMonitor(m.handle, MDT_EFFECTIVE_DPI, &mut x, &mut y) }.is_ok();
    if ok && x > 0 { x as f32 / 96.0 } else { 1.0 }
}

// --------------------------------------------------------------------------- window state

struct State {
    settings: OverlaySettings,
    rx: Receiver<OverlayCmd>,
    model: Option<OverlayModel>,
    /// Status of the last `Show`, to start the auto-hide timer only when it changes.
    last_status: OverlayStatus,
    visible: bool,
}

thread_local! {
    static STATE: RefCell<Option<State>> = const { RefCell::new(None) };
}

impl State {
    /// Draw the current model at the configured place and show the window (no activation).
    fn render(&mut self, hwnd: HWND) {
        let Some(model) = &self.model else { return };
        let mons = monitors();
        let mon = mons
            .get(self.settings.monitor as usize)
            .or_else(|| mons.first())
            .copied()
            .unwrap_or(Monitor {
                handle: HMONITOR::default(),
                rect: (0, 0, 1920, 1080),
                primary: true,
            });
        let scale = monitor_scale(&mon);
        let font_px = (self.settings.font_px.clamp(8, 200) as f32 * scale).round() as i32;
        let Some(frame) = render_frame(model, font_px) else {
            return;
        };
        let off = (
            (self.settings.offset[0] as f32 * scale).round() as i32,
            (self.settings.offset[1] as f32 * scale).round() as i32,
        );
        let (x, y) = anchor_origin(self.settings.anchor, mon.rect, (frame.w, frame.h), off);
        let opacity = self.settings.opacity.clamp(0.05, 1.0);
        present(hwnd, &frame, (x, y), (opacity * 255.0).round() as u8);
        if !self.visible {
            // SAFETY: valid window handle owned by this thread.
            unsafe {
                let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
            }
            self.visible = true;
        }
        // Stay above other top-most windows (borderless games) without taking focus.
        // SAFETY: valid window handle owned by this thread.
        unsafe {
            let _ = SetWindowPos(
                hwnd,
                Some(HWND_TOPMOST),
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
            );
        }
    }

    fn hide(&mut self, hwnd: HWND) {
        // SAFETY: valid window handle owned by this thread.
        unsafe {
            let _ = KillTimer(Some(hwnd), TIMER_STATUS);
            if self.visible {
                let _ = ShowWindow(hwnd, SW_HIDE);
            }
        }
        self.visible = false;
        self.model = None;
        self.last_status = OverlayStatus::None;
    }

    /// Returns `false` once the window was destroyed.
    fn apply(&mut self, cmd: OverlayCmd, hwnd: HWND) -> bool {
        match cmd {
            OverlayCmd::Show(model) => {
                if model.status != self.last_status {
                    // SAFETY: valid window handle owned by this thread.
                    unsafe {
                        let _ = KillTimer(Some(hwnd), TIMER_STATUS);
                        if let Some(ms) = status_ttl_ms(&model.status) {
                            SetTimer(Some(hwnd), TIMER_STATUS, ms, None);
                        }
                    }
                    self.last_status = model.status.clone();
                }
                if self.model.as_ref() != Some(&model) || !self.visible {
                    self.model = Some(model);
                    self.render(hwnd);
                }
            }
            OverlayCmd::Hide => self.hide(hwnd),
            OverlayCmd::Reconfigure(settings) => {
                if self.settings != settings {
                    self.settings = settings;
                    self.render(hwnd);
                }
            }
            OverlayCmd::Shutdown => {
                // SAFETY: valid window handle owned by this thread.
                unsafe {
                    let _ = DestroyWindow(hwnd);
                }
                return false;
            }
        }
        true
    }

    fn drain(&mut self, hwnd: HWND) {
        while let Ok(cmd) = self.rx.try_recv() {
            if !self.apply(cmd, hwnd) {
                break;
            }
        }
    }
}

/// Push `frame` into the layered window at `pos` with constant alpha `opacity`.
fn present(hwnd: HWND, frame: &Frame, pos: (i32, i32), opacity: u8) {
    let Some(mut dib) = Dib::new(frame.w, frame.h) else {
        return;
    };
    dib.pixels_mut().copy_from_slice(&frame.px);
    let dst = POINT { x: pos.0, y: pos.1 };
    let src = POINT::default();
    let size = SIZE {
        cx: frame.w,
        cy: frame.h,
    };
    let blend = BLENDFUNCTION {
        BlendOp: AC_SRC_OVER as u8,
        BlendFlags: 0,
        SourceConstantAlpha: opacity,
        AlphaFormat: AC_SRC_ALPHA as u8,
    };
    // SAFETY: all pointers refer to locals that outlive the call; `dib.dc` holds the bitmap.
    unsafe {
        let screen = GetDC(None);
        let _ = UpdateLayeredWindow(
            hwnd,
            Some(screen),
            Some(&dst),
            Some(&size),
            Some(dib.dc.0),
            Some(&src),
            COLORREF(0),
            Some(&blend),
            ULW_ALPHA,
        );
        ReleaseDC(None, screen);
    }
}

fn with_state(f: impl FnOnce(&mut State)) {
    STATE.with(|s| {
        if let Ok(mut s) = s.try_borrow_mut()
            && let Some(state) = s.as_mut()
        {
            f(state);
        }
    });
}

fn handle(hwnd: HWND, msg: u32, wparam: WPARAM) -> Option<LRESULT> {
    match msg {
        WM_OVERLAY_CMD => {
            with_state(|s| s.drain(hwnd));
            Some(LRESULT(0))
        }
        WM_TIMER if wparam.0 == TIMER_STATUS => {
            with_state(|s| s.hide(hwnd));
            Some(LRESULT(0))
        }
        WM_MOUSEACTIVATE => Some(LRESULT(MA_NOACTIVATE as isize)),
        WM_NCHITTEST => Some(LRESULT(HTTRANSPARENT as isize)),
        WM_DESTROY => {
            // SAFETY: no preconditions.
            unsafe { PostQuitMessage(0) };
            Some(LRESULT(0))
        }
        _ => None,
    }
}

unsafe extern "system" fn wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    // Never unwind across the window procedure.
    let r = catch_unwind(AssertUnwindSafe(|| handle(hwnd, msg, wparam)));
    match r {
        Ok(Some(l)) => l,
        // SAFETY: forwarding the unchanged message to the default procedure.
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

fn create_window() -> Option<HWND> {
    // SAFETY: standard window-class registration and creation on the calling thread.
    unsafe {
        let hmod = GetModuleHandleW(None).ok()?;
        let hinst = HINSTANCE(hmod.0);
        let class = WNDCLASSEXW {
            cbSize: size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(wnd_proc),
            hInstance: hinst,
            lpszClassName: CLASS_NAME,
            ..Default::default()
        };
        // Fails harmlessly when the class already exists (second overlay in this process).
        RegisterClassExW(&class);
        CreateWindowExW(
            WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_TOPMOST | WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW,
            CLASS_NAME,
            w!("VRS overlay"),
            WS_POPUP,
            0,
            0,
            1,
            1,
            None,
            None,
            Some(hinst),
            None,
        )
        .ok()
    }
}

// --------------------------------------------------------------------------- thread entry points

/// Overlay thread: create the window, report its handle, run the message loop until shutdown.
pub fn run(
    settings: OverlaySettings,
    rx: Receiver<OverlayCmd>,
    ready: mpsc::Sender<Option<isize>>,
) {
    // Per-monitor-v2 for this thread only (no process-wide side effect on the settings UI).
    // SAFETY: no preconditions.
    unsafe {
        SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }
    let Some(hwnd) = create_window() else {
        tracing::error!("overlay: cannot create window");
        let _ = ready.send(None);
        return;
    };
    STATE.with(|s| {
        *s.borrow_mut() = Some(State {
            settings,
            rx,
            model: None,
            last_status: OverlayStatus::None,
            visible: false,
        });
    });
    let _ = ready.send(Some(hwnd.0 as isize));

    let mut msg = MSG::default();
    loop {
        // SAFETY: standard message loop on the thread that owns the window.
        let r = unsafe { GetMessageW(&mut msg, None, 0, 0) };
        if r.0 <= 0 {
            break;
        }
        // SAFETY: `msg` was filled in by GetMessageW.
        unsafe {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
    STATE.with(|s| *s.borrow_mut() = None);
}

/// Forwarder thread: blocks on the public channel and wakes the message loop for each command.
pub fn forward(
    rx: Receiver<OverlayCmd>,
    inner: Sender<OverlayCmd>,
    ready: mpsc::Receiver<Option<isize>>,
) {
    let Some(raw) = ready.recv().ok().flatten() else {
        return;
    };
    let hwnd = HWND(raw as *mut c_void);
    let wake = |cmd: OverlayCmd| -> bool {
        if inner.send(cmd).is_err() {
            return false;
        }
        // SAFETY: PostMessageW may be called from any thread; a stale handle only returns Err.
        unsafe { PostMessageW(Some(hwnd), WM_OVERLAY_CMD, WPARAM(0), LPARAM(0)) }.is_ok()
    };
    for cmd in rx.iter() {
        let stop = matches!(cmd, OverlayCmd::Shutdown);
        if !wake(cmd) || stop {
            return;
        }
    }
    // Every sender was dropped: shut the window down too.
    wake(OverlayCmd::Shutdown);
}

/// Foreground window handle and title (for the focus check in `--overlay-demo`).
pub fn foreground_window() -> (isize, String) {
    // SAFETY: no preconditions; the buffer is valid for the stated length.
    unsafe {
        let hwnd = GetForegroundWindow();
        let mut buf = [0u16; 256];
        let n = GetWindowTextW(hwnd, &mut buf).max(0) as usize;
        (hwnd.0 as isize, String::from_utf16_lossy(&buf[..n]))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn anchors() {
        let m = (100, 50, 1100, 850); // 1000 x 800
        let s = (200, 100);
        assert_eq!(anchor_origin(Anchor::TopLeft, m, s, (10, 20)), (110, 70));
        assert_eq!(anchor_origin(Anchor::TopRight, m, s, (10, 20)), (890, 70));
        assert_eq!(
            anchor_origin(Anchor::BottomLeft, m, s, (10, 20)),
            (110, 730)
        );
        assert_eq!(
            anchor_origin(Anchor::BottomRight, m, s, (10, 20)),
            (890, 730)
        );
        assert_eq!(anchor_origin(Anchor::Center, m, s, (0, 0)), (500, 400));
        assert_eq!(anchor_origin(Anchor::Center, m, s, (5, -5)), (505, 395));
    }

    #[test]
    fn status_durations() {
        assert_eq!(status_ttl_ms(&OverlayStatus::None), None);
        assert_eq!(
            status_ttl_ms(&OverlayStatus::Applied("x".into())),
            Some(1000)
        );
        assert_eq!(
            status_ttl_ms(&OverlayStatus::Failed("x".into())),
            Some(2000)
        );
    }

    fn sample() -> OverlayModel {
        OverlayModel {
            title: "Profile".into(),
            items: vec!["GT3 Sprint".into(), "Formula".into(), "Hypercar".into()],
            highlight: 1,
            active: Some(0),
            countdown_s: Some(4),
            status: OverlayStatus::None,
        }
    }

    /// Count of bright (text-coloured) pixels in a rectangle.
    fn lit(frame: &Frame, x0: i32, y0: i32, x1: i32, y1: i32) -> usize {
        let mut n = 0;
        for y in y0..y1 {
            for x in x0..x1 {
                let p = frame.px[(y * frame.w + x) as usize];
                if (p >> 16) & 0xff > 150 {
                    n += 1;
                }
            }
        }
        n
    }

    #[test]
    fn renders_panel_and_text() {
        let f = render_frame(&sample(), 28).expect("frame");
        assert!(f.w > 200 && f.h > 100, "{}x{}", f.w, f.h);
        assert_eq!(f.px.len(), (f.w * f.h) as usize);
        // Corner is transparent, the panel body is mostly opaque.
        assert_eq!(f.px[0] >> 24, 0);
        let mid = f.px[((f.h / 2) * f.w + 3) as usize];
        assert!(mid >> 24 > 150);
        // Premultiplied: no colour channel exceeds alpha.
        for &p in &f.px {
            let a = p >> 24;
            assert!(
                ((p >> 16) & 0xff) <= a + 1 && ((p >> 8) & 0xff) <= a + 1 && (p & 0xff) <= a + 1
            );
        }
        assert!(lit(&f, 0, 0, f.w, f.h) > 200, "text must be drawn");
    }

    #[test]
    fn status_only_and_empty() {
        let m = OverlayModel {
            status: OverlayStatus::Applied("GT3 Sprint".into()),
            countdown_s: None,
            ..Default::default()
        };
        let f = render_frame(&m, 28).expect("frame");
        assert!(f.h < 28 * 3);
        assert!(render_frame(&OverlayModel::default(), 28).is_none());
    }

    #[test]
    fn caret_glyph_has_ink() {
        // The highlighted row (2nd item) must carry a caret in the marker column.
        let f = render_frame(&sample(), 28).expect("frame");
        let pad = (28.0f32 * 0.65).round() as i32;
        let line_h = (28.0f32 * 1.42).round() as i32;
        let sep = (28.0f32 * 0.25).round() as i32;
        let row_y = pad + 2 * line_h + sep; // title, then item 0, then item 1
        let ink = lit(&f, pad, row_y, pad + 16, row_y + line_h);
        assert!(ink > 5, "caret glyph missing ({ink})");
    }

    #[test]
    fn long_names_are_truncated() {
        let mut m = sample();
        m.items[0] = "X".repeat(300);
        let f = render_frame(&m, 28).expect("frame");
        assert!(f.w < 28 * 40, "width {}", f.w);
    }

    #[test]
    fn dump_for_eyeballing() {
        // `VRS_OVERLAY_DUMP=<file.bmp> cargo test dump_for_eyeballing` writes the frame composited
        // over mid-gray for a quick visual check without a window.
        let Ok(path) = std::env::var("VRS_OVERLAY_DUMP") else {
            return;
        };
        let mut m = sample();
        m.status = OverlayStatus::Failed("failed: device busy".into());
        let f = render_frame(&m, 28).expect("frame");
        let mut out = Vec::new();
        out.extend_from_slice(b"BM");
        let size = 54 + f.px.len() * 4;
        out.extend_from_slice(&(size as u32).to_le_bytes());
        out.extend_from_slice(&[0; 4]);
        out.extend_from_slice(&54u32.to_le_bytes());
        out.extend_from_slice(&40u32.to_le_bytes());
        out.extend_from_slice(&f.w.to_le_bytes());
        out.extend_from_slice(&(-f.h).to_le_bytes());
        out.extend_from_slice(&1u16.to_le_bytes());
        out.extend_from_slice(&32u16.to_le_bytes());
        out.extend_from_slice(&[0; 24]);
        for &p in &f.px {
            let a = (p >> 24) as f32 / 255.0;
            let bg = 120.0 * (1.0 - a);
            let ch = |v: u32| ((v & 0xff) as f32 + bg).min(255.0) as u8;
            out.extend_from_slice(&[ch(p), ch(p >> 8), ch(p >> 16), 255]);
        }
        std::fs::write(path, out).expect("write bmp");
    }

    /// Writes the overlay as a BMP (composited over a dark grey) to `VRS_OVERLAY_DUMP`, for a
    /// visual check without showing a window: `cargo test dump_overlay_preview -- --ignored`.
    #[test]
    #[ignore]
    fn dump_overlay_preview() {
        let Ok(path) = std::env::var("VRS_OVERLAY_DUMP") else {
            return;
        };
        let f = render_frame(&sample(), 28).expect("frame");
        let (w, h) = (f.w as usize, f.h as usize);
        let mut bmp = Vec::with_capacity(54 + w * h * 4);
        let size = (54 + w * h * 4) as u32;
        bmp.extend_from_slice(b"BM");
        bmp.extend_from_slice(&size.to_le_bytes());
        bmp.extend_from_slice(&[0, 0, 0, 0, 54, 0, 0, 0, 40, 0, 0, 0]);
        bmp.extend_from_slice(&(w as i32).to_le_bytes());
        bmp.extend_from_slice(&(h as i32).to_le_bytes());
        bmp.extend_from_slice(&[1, 0, 32, 0, 0, 0, 0, 0]);
        bmp.extend_from_slice(&((w * h * 4) as u32).to_le_bytes());
        bmp.extend_from_slice(&[0; 16]);
        for y in (0..h).rev() {
            for x in 0..w {
                let p = f.px[y * w + x];
                let a = (p >> 24) as f32 / 255.0;
                let bg = 60.0 * (1.0 - a);
                let ch = |shift: u32| ((((p >> shift) & 0xff) as f32) + bg).min(255.0) as u8;
                bmp.extend_from_slice(&[ch(0), ch(8), ch(16), 255]);
            }
        }
        std::fs::write(path, bmp).expect("write bmp");
    }
}
