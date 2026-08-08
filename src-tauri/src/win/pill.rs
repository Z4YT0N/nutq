//! The floating record button, drawn natively.
//!
//! This replaces a WebView2 instance that cost ~330 MB across six processes to render one
//! circle. Direct2D into a layered window costs a few hundred kilobytes and gives two things the
//! webview could not:
//!
//! * **A real circle.** `UpdateLayeredWindow` with per-pixel alpha means the window *is* the
//!   antialiased disc, not a transparent square containing one.
//! * **Clicks that fall through.** Layered-window hit testing follows the alpha channel, so the
//!   corners outside the circle pass mouse input to whatever is underneath — the dead zone that
//!   a transparent webview window unavoidably created is simply gone.

use std::cell::RefCell;
use std::time::Instant;

use anyhow::{anyhow, Context, Result};
use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, POINT, RECT, SIZE, WPARAM};
use windows::Win32::Graphics::Direct2D::Common::{
    D2D1_ALPHA_MODE_PREMULTIPLIED, D2D1_COLOR_F, D2D1_FIGURE_BEGIN_HOLLOW, D2D1_FIGURE_END_OPEN,
    D2D1_PIXEL_FORMAT, D2D_RECT_F, D2D_SIZE_F,
};
use windows::Win32::Graphics::Direct2D::{
    D2D1CreateFactory, ID2D1DCRenderTarget, ID2D1Factory, ID2D1PathGeometry, ID2D1SolidColorBrush,
    D2D1_ARC_SEGMENT, D2D1_ARC_SIZE_SMALL, D2D1_ELLIPSE, D2D1_FACTORY_TYPE_SINGLE_THREADED,
    D2D1_RENDER_TARGET_PROPERTIES, D2D1_RENDER_TARGET_TYPE_DEFAULT,
    D2D1_RENDER_TARGET_USAGE_NONE, D2D1_ROUNDED_RECT, D2D1_SWEEP_DIRECTION_CLOCKWISE,
};
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
use windows::Win32::Graphics::Gdi::{
    CreateCompatibleDC, CreateDIBSection, DeleteDC, DeleteObject, SelectObject, AC_SRC_ALPHA,
    AC_SRC_OVER, BITMAPINFO, BITMAPINFOHEADER, BI_RGB, BLENDFUNCTION, DIB_RGB_COLORS, HBITMAP, HDC,
    HGDIOBJ,
};
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Input::KeyboardAndMouse::{ReleaseCapture, SetCapture};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::*;

use windows_numerics::Vector2;

use crate::win::overlay::PILL_LOGICAL_SIZE;

/// What the circle is showing. Mirrors the states the session machine can be in.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub enum Visual {
    #[default]
    Idle,
    /// `level` is the latest input RMS, 0.0–1.0, which drives the halo.
    Recording {
        level: f32,
    },
    Transcribing,
    Inserted,
    /// The target was lost, so the transcript went to the clipboard.
    Copied,
    Error,
}

impl Visual {
    /// Whether this state animates, and therefore needs a repaint timer.
    fn animated(self) -> bool {
        matches!(self, Self::Recording { .. } | Self::Transcribing)
    }
}

/// Palette, matching what the webview version used so the look does not change.
mod colour {
    use windows::Win32::Graphics::Direct2D::Common::D2D1_COLOR_F;

    pub const fn rgb(r: u8, g: u8, b: u8, a: f32) -> D2D1_COLOR_F {
        D2D1_COLOR_F {
            r: r as f32 / 255.0,
            g: g as f32 / 255.0,
            b: b as f32 / 255.0,
            a,
        }
    }

    pub const IDLE_FILL: D2D1_COLOR_F = rgb(0x3a, 0x3a, 0x3a, 1.0);
    pub const STROKE: D2D1_COLOR_F = rgb(0x4a, 0x4a, 0x4a, 1.0);
    pub const ACCENT: D2D1_COLOR_F = rgb(0x3d, 0xdc, 0x84, 1.0);
    pub const DANGER: D2D1_COLOR_F = rgb(0xff, 0x4c, 0x4c, 1.0);
    pub const AMBER: D2D1_COLOR_F = rgb(0xff, 0xb3, 0x40, 1.0);
    pub const WHITE: D2D1_COLOR_F = rgb(0xff, 0xff, 0xff, 1.0);
    pub const DARK_GLYPH: D2D1_COLOR_F = rgb(0x1f, 0x1f, 0x1f, 1.0);
    pub const SPINNER_TRACK: D2D1_COLOR_F = rgb(0x5a, 0x5a, 0x5a, 1.0);
    /// Drop shadow under the disc.
    pub const SHADOW: D2D1_COLOR_F = rgb(0, 0, 0, 0.30);
}

const CLASS_NAME: PCWSTR = w!("NutqPill");

/// Distance the pointer must travel before a press becomes a drag rather than a click.
const DRAG_THRESHOLD: i32 = 4;

/// Whether a pointer that went down at `origin` and is now at `now` has travelled far enough to
/// be a drag.
fn is_drag(origin: (i32, i32), now: (i32, i32)) -> bool {
    (now.0 - origin.0).abs() >= DRAG_THRESHOLD || (now.1 - origin.1).abs() >= DRAG_THRESHOLD
}

thread_local! {
    static STATE: RefCell<Option<PillState>> = const { RefCell::new(None) };
}

struct PillState {
    hwnd: HWND,
    factory: ID2D1Factory,
    visual: Visual,
    /// Physical pixel size of the window.
    size: i32,
    dpi_scale: f32,
    started: Instant,
    /// Where the left button went down, and whether it has moved far enough to be a drag.
    press: Option<(POINT, bool)>,
    on_click: Box<dyn Fn()>,
    on_drag: Box<dyn Fn()>,
}

pub struct Pill {
    hwnd: HWND,
}

// The HWND is only ever used to post messages, which is thread-safe.
unsafe impl Send for Pill {}
unsafe impl Sync for Pill {}

impl Pill {
    /// Create the window. Must be called on the thread that runs the message loop.
    ///
    /// `on_click` fires for a press that did not move; `on_drag` when one becomes a drag, so the
    /// caller can stop repositioning the window.
    pub fn create(on_click: impl Fn() + 'static, on_drag: impl Fn() + 'static) -> Result<Self> {
        unsafe {
            let instance = GetModuleHandleW(None).context("GetModuleHandleW")?;

            let class = WNDCLASSEXW {
                cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
                lpfnWndProc: Some(wnd_proc),
                hInstance: instance.into(),
                lpszClassName: CLASS_NAME,
                hCursor: LoadCursorW(None, IDC_HAND).unwrap_or_default(),
                ..Default::default()
            };
            // A duplicate class registration is fine on a restart; only a real failure matters.
            RegisterClassExW(&class);

            let hwnd = CreateWindowExW(
                // LAYERED for per-pixel alpha, NOACTIVATE so clicking never steals the caret,
                // TOOLWINDOW to stay out of Alt-Tab, TOPMOST to float over the target app.
                WS_EX_LAYERED | WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW | WS_EX_TOPMOST,
                CLASS_NAME,
                w!("Nutq"),
                WS_POPUP,
                0,
                0,
                10,
                10,
                None,
                None,
                Some(instance.into()),
                None,
            )
            .context("CreateWindowExW")?;

            let factory: ID2D1Factory =
                D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None).context("D2D factory")?;

            let dpi = GetDpiForWindow(hwnd).max(96) as f32;
            let dpi_scale = dpi / 96.0;
            let size = (PILL_LOGICAL_SIZE as f32 * dpi_scale).round() as i32;

            SetWindowPos(hwnd, None, 0, 0, size, size, SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE)
                .context("sizing the pill")?;

            STATE.with(|s| {
                *s.borrow_mut() = Some(PillState {
                    hwnd,
                    factory,
                    visual: Visual::Idle,
                    size,
                    dpi_scale,
                    started: Instant::now(),
                    press: None,
                    on_click: Box::new(on_click),
                    on_drag: Box::new(on_drag),
                });
            });

            redraw();
            Ok(Self { hwnd })
        }
    }

    pub fn hwnd(&self) -> isize {
        self.hwnd.0 as isize
    }
}

/// Update what the circle shows. Safe to call from any thread.
pub fn set_visual(hwnd: isize, visual: Visual) {
    // Packing the visual into the message keeps the drawing thread the only one touching D2D.
    let (kind, level) = match visual {
        Visual::Idle => (0u32, 0.0f32),
        Visual::Recording { level } => (1, level),
        Visual::Transcribing => (2, 0.0),
        Visual::Inserted => (3, 0.0),
        Visual::Copied => (4, 0.0),
        Visual::Error => (5, 0.0),
    };
    unsafe {
        let _ = PostMessageW(
            Some(HWND(hwnd as *mut core::ffi::c_void)),
            WM_SET_VISUAL,
            WPARAM(kind as usize),
            LPARAM(level.to_bits() as isize),
        );
    }
}

/// Custom message carrying a new [`Visual`].
const WM_SET_VISUAL: u32 = WM_APP + 1;
const ANIMATION_TIMER: usize = 1;

fn decode_visual(kind: usize, bits: isize) -> Visual {
    let level = f32::from_bits(bits as u32);
    match kind {
        1 => Visual::Recording { level },
        2 => Visual::Transcribing,
        3 => Visual::Inserted,
        4 => Visual::Copied,
        5 => Visual::Error,
        _ => Visual::Idle,
    }
}

unsafe extern "system" fn wnd_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        // Never take focus: the caret in the target field is the whole point.
        WM_MOUSEACTIVATE => return LRESULT(MA_NOACTIVATE as isize),

        WM_SET_VISUAL => {
            let next = decode_visual(wp.0, lp.0);
            STATE.with(|s| {
                if let Some(st) = s.borrow_mut().as_mut() {
                    let was_animated = st.visual.animated();
                    if !was_animated && next.animated() {
                        st.started = Instant::now();
                        SetTimer(Some(st.hwnd), ANIMATION_TIMER, 33, None);
                    } else if was_animated && !next.animated() {
                        let _ = KillTimer(Some(st.hwnd), ANIMATION_TIMER);
                    }
                    st.visual = next;
                }
            });
            redraw();
            return LRESULT(0);
        }

        WM_TIMER if wp.0 == ANIMATION_TIMER => {
            redraw();
            return LRESULT(0);
        }

        WM_LBUTTONDOWN => {
            let mut p = POINT::default();
            let _ = GetCursorPos(&mut p);
            STATE.with(|s| {
                if let Some(st) = s.borrow_mut().as_mut() {
                    st.press = Some((p, false));
                }
            });
            SetCapture(hwnd);
            return LRESULT(0);
        }

        WM_MOUSEMOVE => {
            let mut p = POINT::default();
            let _ = GetCursorPos(&mut p);
            let start_drag = STATE.with(|s| {
                let mut b = s.borrow_mut();
                let Some(st) = b.as_mut() else { return false };
                let Some((origin, ref mut dragged)) = st.press else {
                    return false;
                };
                if *dragged {
                    return false;
                }
                if !is_drag((origin.x, origin.y), (p.x, p.y)) {
                    return false;
                }
                *dragged = true;
                (st.on_drag)();
                true
            });
            if start_drag {
                // Hand the move loop to Windows: it drags a WS_POPUP by the "caption" it does
                // not have, which is the standard way to make a frameless window movable.
                let _ = ReleaseCapture();
                SendMessageW(hwnd, WM_NCLBUTTONDOWN, Some(WPARAM(HTCAPTION as usize)), None);
            }
            return LRESULT(0);
        }

        WM_LBUTTONUP => {
            // Read the press BEFORE releasing capture. ReleaseCapture sends WM_CAPTURECHANGED
            // synchronously, and that handler clears `press` — doing it the other way round
            // discards every click.
            let clicked = STATE.with(|s| {
                let mut b = s.borrow_mut();
                let Some(st) = b.as_mut() else { return false };
                matches!(st.press.take(), Some((_, false)))
            });
            let _ = ReleaseCapture();
            if clicked {
                STATE.with(|s| {
                    if let Some(st) = s.borrow().as_ref() {
                        (st.on_click)();
                    }
                });
            }
            return LRESULT(0);
        }

        // A drag ends the press without a click.
        WM_CAPTURECHANGED => {
            STATE.with(|s| {
                if let Some(st) = s.borrow_mut().as_mut() {
                    st.press = None;
                }
            });
            return LRESULT(0);
        }

        WM_DPICHANGED => {
            STATE.with(|s| {
                if let Some(st) = s.borrow_mut().as_mut() {
                    let dpi = (wp.0 & 0xffff) as f32;
                    st.dpi_scale = dpi / 96.0;
                    st.size = (PILL_LOGICAL_SIZE as f32 * st.dpi_scale).round() as i32;
                    let _ = SetWindowPos(
                        st.hwnd,
                        None,
                        0,
                        0,
                        st.size,
                        st.size,
                        SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE,
                    );
                }
            });
            redraw();
            return LRESULT(0);
        }

        WM_DESTROY => {
            STATE.with(|s| *s.borrow_mut() = None);
            return LRESULT(0);
        }

        _ => {}
    }
    DefWindowProcW(hwnd, msg, wp, lp)
}

/// Render the current state and push it to the layered window.
fn redraw() {
    STATE.with(|s| {
        let b = s.borrow();
        let Some(st) = b.as_ref() else { return };
        if let Err(e) = paint(st) {
            tracing::debug!("pill paint failed: {e:#}");
        }
    });
}

fn paint(st: &PillState) -> Result<()> {
    unsafe {
        let size = st.size;
        let screen_dc = HDC(std::ptr::null_mut());
        let mem_dc = CreateCompatibleDC(Some(screen_dc));
        if mem_dc.is_invalid() {
            return Err(anyhow!("CreateCompatibleDC failed"));
        }

        // Top-down 32-bit BGRA, which is what UpdateLayeredWindow wants.
        let mut info = BITMAPINFO::default();
        info.bmiHeader = BITMAPINFOHEADER {
            biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: size,
            biHeight: -size,
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        };
        let mut bits: *mut core::ffi::c_void = std::ptr::null_mut();
        let bitmap: HBITMAP =
            CreateDIBSection(Some(mem_dc), &info, DIB_RGB_COLORS, &mut bits, None, 0)
                .context("CreateDIBSection")?;
        let old: HGDIOBJ = SelectObject(mem_dc, bitmap.into());

        let result = (|| -> Result<()> {
            let props = D2D1_RENDER_TARGET_PROPERTIES {
                r#type: D2D1_RENDER_TARGET_TYPE_DEFAULT,
                pixelFormat: D2D1_PIXEL_FORMAT {
                    format: DXGI_FORMAT_B8G8R8A8_UNORM,
                    alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
                },
                dpiX: 96.0,
                dpiY: 96.0,
                usage: D2D1_RENDER_TARGET_USAGE_NONE,
                minLevel: Default::default(),
            };
            let rt: ID2D1DCRenderTarget =
                st.factory.CreateDCRenderTarget(&props).context("DC render target")?;
            let rect = RECT {
                left: 0,
                top: 0,
                right: size,
                bottom: size,
            };
            rt.BindDC(mem_dc, &rect).context("BindDC")?;

            rt.BeginDraw();
            rt.Clear(Some(&colour::rgb(0, 0, 0, 0.0)));
            draw(&rt, st)?;
            rt.EndDraw(None, None).context("EndDraw")?;
            Ok(())
        })();

        if result.is_ok() {
            let mut pos = POINT::default();
            let mut win_rect = RECT::default();
            if GetWindowRect(st.hwnd, &mut win_rect).is_ok() {
                pos = POINT {
                    x: win_rect.left,
                    y: win_rect.top,
                };
            }
            let mut src = POINT { x: 0, y: 0 };
            let mut sz = SIZE { cx: size, cy: size };
            let blend = BLENDFUNCTION {
                BlendOp: AC_SRC_OVER as u8,
                BlendFlags: 0,
                SourceConstantAlpha: 255,
                AlphaFormat: AC_SRC_ALPHA as u8,
            };
            let _ = UpdateLayeredWindow(
                st.hwnd,
                Some(screen_dc),
                Some(&mut pos),
                Some(&mut sz),
                Some(mem_dc),
                Some(&mut src),
                COLORREF(0),
                Some(&blend),
                ULW_ALPHA,
            );
        }

        SelectObject(mem_dc, old);
        let _ = DeleteObject(bitmap.into());
        let _ = DeleteDC(mem_dc);
        result
    }
}

/// All the drawing, in device-independent units scaled by DPI.
fn draw(rt: &ID2D1DCRenderTarget, st: &PillState) -> Result<()> {
    unsafe {
        let s = st.dpi_scale;
        let centre = st.size as f32 / 2.0;
        let disc_r = 20.0 * s; // 40 px circle, as in the original design
        let elapsed = st.started.elapsed().as_secs_f32();

        let (fill, border, glyph) = match st.visual {
            Visual::Idle => (colour::IDLE_FILL, colour::STROKE, colour::ACCENT),
            Visual::Recording { .. } => (colour::DANGER, colour::DANGER, colour::WHITE),
            Visual::Transcribing => (colour::IDLE_FILL, colour::STROKE, colour::ACCENT),
            Visual::Inserted => (colour::ACCENT, colour::ACCENT, colour::WHITE),
            Visual::Copied => (colour::AMBER, colour::AMBER, colour::DARK_GLYPH),
            Visual::Error => (colour::DANGER, colour::DANGER, colour::WHITE),
        };

        // Halo and pulse first, so the disc sits on top of them.
        if let Visual::Recording { level } = st.visual {
            // Level-driven halo: a flat circle means the microphone is hearing nothing.
            let halo = (level * 4.0).min(1.0) * 6.0 * s;
            if halo > 0.5 {
                let brush = solid(rt, colour::rgb(0xff, 0x4c, 0x4c, 0.28))?;
                fill_circle(rt, &brush, centre, centre, disc_r + 3.0 * s + halo);
            }
            // Expanding ring: says "recording" even in silence.
            let phase = (elapsed / 1.3) % 1.0;
            let ring_r = (disc_r + 3.0 * s) * (1.0 + 0.3 * phase);
            let brush = solid(rt, colour::rgb(0xff, 0x4c, 0x4c, 0.8 * (1.0 - phase)))?;
            rt.DrawEllipse(
                &D2D1_ELLIPSE {
                    point: Vector2 { X: centre, Y: centre },
                    radiusX: ring_r,
                    radiusY: ring_r,
                },
                &brush,
                2.0 * s,
                None,
            );
        }

        // Soft shadow, offset down like the CSS box-shadow it replaces.
        let shadow = solid(rt, colour::SHADOW)?;
        fill_circle(rt, &shadow, centre, centre + 2.0 * s, disc_r + 1.0 * s);

        let fill_brush = solid(rt, fill)?;
        fill_circle(rt, &fill_brush, centre, centre, disc_r);
        let border_brush = solid(rt, border)?;
        rt.DrawEllipse(
            &D2D1_ELLIPSE {
                point: Vector2 { X: centre, Y: centre },
                radiusX: disc_r,
                radiusY: disc_r,
            },
            &border_brush,
            1.0 * s,
            None,
        );

        let glyph_brush = solid(rt, glyph)?;
        match st.visual {
            Visual::Idle => draw_mic(rt, &glyph_brush, centre, s),
            Visual::Recording { .. } => draw_stop(rt, &glyph_brush, centre, s),
            Visual::Transcribing => draw_spinner(rt, st, centre, s, elapsed)?,
            Visual::Inserted => draw_check(rt, st, &glyph_brush, centre, s)?,
            Visual::Copied => draw_clipboard(rt, &glyph_brush, centre, s),
            Visual::Error => draw_warning(rt, st, &glyph_brush, centre, s)?,
        }
        Ok(())
    }
}

/// Direct2D points are `Vector2` with capitalised fields; this keeps call sites readable.
const fn pt(x: f32, y: f32) -> Vector2 {
    Vector2 { X: x, Y: y }
}

unsafe fn solid(rt: &ID2D1DCRenderTarget, c: D2D1_COLOR_F) -> Result<ID2D1SolidColorBrush> {
    rt.CreateSolidColorBrush(&c, None).context("CreateSolidColorBrush")
}

unsafe fn fill_circle(
    rt: &ID2D1DCRenderTarget,
    brush: &ID2D1SolidColorBrush,
    x: f32,
    y: f32,
    r: f32,
) {
    rt.FillEllipse(
        &D2D1_ELLIPSE {
            point: pt(x, y),
            radiusX: r,
            radiusY: r,
        },
        brush,
    );
}

unsafe fn draw_mic(rt: &ID2D1DCRenderTarget, brush: &ID2D1SolidColorBrush, c: f32, s: f32) {
    // Capsule body.
    let bw = 3.2 * s;
    let bh = 5.0 * s;
    rt.FillRoundedRectangle(
        &D2D1_ROUNDED_RECT {
            rect: D2D_RECT_F {
                left: c - bw,
                top: c - 8.0 * s,
                right: c + bw,
                bottom: c - 8.0 * s + bh * 2.0,
            },
            radiusX: bw,
            radiusY: bw,
        },
        brush,
    );
    // Cradle arc, approximated by the lower half of an ellipse outline.
    let ar = 5.6 * s;
    rt.DrawEllipse(
        &D2D1_ELLIPSE {
            point: Vector2 { X: c, Y: c + 1.0 * s },
            radiusX: ar,
            radiusY: ar,
        },
        brush,
        1.6 * s,
        None,
    );
    // Stem.
    rt.FillRectangle(
        &D2D_RECT_F {
            left: c - 0.8 * s,
            top: c + 6.6 * s,
            right: c + 0.8 * s,
            bottom: c + 9.0 * s,
        },
        brush,
    );
}

unsafe fn draw_stop(rt: &ID2D1DCRenderTarget, brush: &ID2D1SolidColorBrush, c: f32, s: f32) {
    let half = 5.0 * s;
    rt.FillRoundedRectangle(
        &D2D1_ROUNDED_RECT {
            rect: D2D_RECT_F {
                left: c - half,
                top: c - half,
                right: c + half,
                bottom: c + half,
            },
            radiusX: 1.6 * s,
            radiusY: 1.6 * s,
        },
        brush,
    );
}

unsafe fn draw_spinner(
    rt: &ID2D1DCRenderTarget,
    st: &PillState,
    c: f32,
    s: f32,
    elapsed: f32,
) -> Result<()> {
    let r = 8.0 * s;
    let track = solid(rt, colour::SPINNER_TRACK)?;
    rt.DrawEllipse(
        &D2D1_ELLIPSE {
            point: Vector2 { X: c, Y: c },
            radiusX: r,
            radiusY: r,
        },
        &track,
        2.0 * s,
        None,
    );

    // A quarter arc sweeping once every 0.7 s, matching the CSS spinner it replaces.
    let angle = (elapsed / 0.7) % 1.0 * std::f32::consts::TAU;
    let sweep = std::f32::consts::FRAC_PI_2;
    let start = Vector2 {
        X: c + r * angle.cos(),
        Y: c + r * angle.sin(),
    };
    let end = Vector2 {
        X: c + r * (angle + sweep).cos(),
        Y: c + r * (angle + sweep).sin(),
    };
    let geometry: ID2D1PathGeometry = st.factory.CreatePathGeometry()?;
    {
        let sink = geometry.Open()?;
        sink.BeginFigure(start, D2D1_FIGURE_BEGIN_HOLLOW);
        sink.AddArc(&D2D1_ARC_SEGMENT {
            point: end,
            size: D2D_SIZE_F { width: r, height: r },
            rotationAngle: 0.0,
            sweepDirection: D2D1_SWEEP_DIRECTION_CLOCKWISE,
            arcSize: D2D1_ARC_SIZE_SMALL,
        });
        sink.EndFigure(D2D1_FIGURE_END_OPEN);
        sink.Close()?;
    }
    let head = solid(rt, colour::ACCENT)?;
    rt.DrawGeometry(&geometry, &head, 2.0 * s, None);
    Ok(())
}

unsafe fn draw_check(
    rt: &ID2D1DCRenderTarget,
    st: &PillState,
    brush: &ID2D1SolidColorBrush,
    c: f32,
    s: f32,
) -> Result<()> {
    let geometry: ID2D1PathGeometry = st.factory.CreatePathGeometry()?;
    {
        let sink = geometry.Open()?;
        sink.BeginFigure(
            Vector2 {
                X: c - 5.5 * s,
                Y: c + 0.4 * s,
            },
            D2D1_FIGURE_BEGIN_HOLLOW,
        );
        sink.AddLine(Vector2 {
            X: c - 1.6 * s,
            Y: c + 4.2 * s,
        });
        sink.AddLine(Vector2 {
            X: c + 5.8 * s,
            Y: c - 3.6 * s,
        });
        sink.EndFigure(D2D1_FIGURE_END_OPEN);
        sink.Close()?;
    }
    rt.DrawGeometry(&geometry, brush, 2.4 * s, None);
    Ok(())
}

unsafe fn draw_clipboard(rt: &ID2D1DCRenderTarget, brush: &ID2D1SolidColorBrush, c: f32, s: f32) {
    // Board.
    rt.DrawRoundedRectangle(
        &D2D1_ROUNDED_RECT {
            rect: D2D_RECT_F {
                left: c - 5.0 * s,
                top: c - 6.0 * s,
                right: c + 5.0 * s,
                bottom: c + 7.0 * s,
            },
            radiusX: 1.5 * s,
            radiusY: 1.5 * s,
        },
        brush,
        1.6 * s,
        None,
    );
    // Clip at the top.
    rt.FillRoundedRectangle(
        &D2D1_ROUNDED_RECT {
            rect: D2D_RECT_F {
                left: c - 2.6 * s,
                top: c - 8.0 * s,
                right: c + 2.6 * s,
                bottom: c - 5.0 * s,
            },
            radiusX: 0.8 * s,
            radiusY: 0.8 * s,
        },
        brush,
    );
}

unsafe fn draw_warning(
    rt: &ID2D1DCRenderTarget,
    st: &PillState,
    brush: &ID2D1SolidColorBrush,
    c: f32,
    s: f32,
) -> Result<()> {
    let geometry: ID2D1PathGeometry = st.factory.CreatePathGeometry()?;
    {
        let sink = geometry.Open()?;
        sink.BeginFigure(
            Vector2 {
                X: c,
                Y: c - 7.0 * s,
            },
            D2D1_FIGURE_BEGIN_HOLLOW,
        );
        sink.AddLine(Vector2 {
            X: c + 7.5 * s,
            Y: c + 6.0 * s,
        });
        sink.AddLine(Vector2 {
            X: c - 7.5 * s,
            Y: c + 6.0 * s,
        });
        sink.AddLine(Vector2 {
            X: c,
            Y: c - 7.0 * s,
        });
        sink.EndFigure(D2D1_FIGURE_END_OPEN);
        sink.Close()?;
    }
    rt.DrawGeometry(&geometry, brush, 1.8 * s, None);
    rt.FillRectangle(
        &D2D_RECT_F {
            left: c - 0.8 * s,
            top: c - 2.0 * s,
            right: c + 0.8 * s,
            bottom: c + 2.0 * s,
        },
        brush,
    );
    rt.FillRectangle(
        &D2D_RECT_F {
            left: c - 0.8 * s,
            top: c + 3.2 * s,
            right: c + 0.8 * s,
            bottom: c + 4.6 * s,
        },
        brush,
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_recording_and_transcribing_need_a_repaint_timer() {
        assert!(Visual::Recording { level: 0.0 }.animated());
        assert!(Visual::Transcribing.animated());
        for still in [Visual::Idle, Visual::Inserted, Visual::Copied, Visual::Error] {
            assert!(!still.animated(), "{still:?} should not run a timer");
        }
    }

    #[test]
    fn a_visual_survives_the_round_trip_through_a_window_message() {
        // set_visual packs the state into WPARAM/LPARAM; a mismatch here would silently show
        // the wrong glyph.
        for v in [
            Visual::Idle,
            Visual::Transcribing,
            Visual::Inserted,
            Visual::Copied,
            Visual::Error,
        ] {
            let (kind, level) = match v {
                Visual::Idle => (0usize, 0.0f32),
                Visual::Recording { level } => (1, level),
                Visual::Transcribing => (2, 0.0),
                Visual::Inserted => (3, 0.0),
                Visual::Copied => (4, 0.0),
                Visual::Error => (5, 0.0),
            };
            assert_eq!(decode_visual(kind, level.to_bits() as isize), v);
        }
    }

    #[test]
    fn a_still_pointer_is_a_click_not_a_drag() {
        assert!(!is_drag((100, 100), (100, 100)));
        assert!(!is_drag((100, 100), (103, 102)), "hand tremor is not a drag");
    }

    #[test]
    fn moving_past_the_threshold_on_either_axis_is_a_drag() {
        assert!(is_drag((100, 100), (104, 100)));
        assert!(is_drag((100, 100), (100, 104)));
        assert!(is_drag((100, 100), (90, 90)), "direction does not matter");
    }

    #[test]
    fn the_recording_level_survives_the_round_trip() {
        let decoded = decode_visual(1, 0.42f32.to_bits() as isize);
        assert_eq!(decoded, Visual::Recording { level: 0.42 });
    }
}
