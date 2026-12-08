//! Windows screenshots ("Chụp màn hình"): grab the Schat window or (with Schat minimized) the
//! whole desktop, let the user drag a rectangle on a frameless overlay, and put that part on the
//! clipboard, ready for Ctrl+V into any chat.

use std::time::Duration;

use slint::winit_030::WinitWindowAccessor;
use slint::{ComponentHandle, PhysicalPosition, PhysicalSize, SharedPixelBuffer};
use windows_sys::Win32::Graphics::Gdi::{
    BitBlt, CreateCompatibleBitmap, CreateCompatibleDC, DeleteDC, DeleteObject, GetDC, GetDIBits, ReleaseDC, SelectObject,
    BITMAPINFO, BITMAPINFOHEADER, BI_RGB, CAPTUREBLT, DIB_RGB_COLORS, SRCCOPY,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    GetSystemMetrics, SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN,
};

use crate::{clip, with_app, App, SnipWindow};

/// An RGBA capture of a screen rectangle (physical pixels).
pub(crate) struct Shot {
    x: i32,
    y: i32,
    w: usize,
    h: usize,
    rgba: Vec<u8>,
}

/// Copy a rectangle of the screen (what is shown, all windows composed).
fn capture(x: i32, y: i32, w: i32, h: i32) -> Option<Shot> {
    if w <= 0 || h <= 0 {
        return None;
    }
    // SAFETY: plain GDI calls on handles we create and release here; the buffer has room for
    // w*h 32-bit pixels, which is what the BITMAPINFO asks GetDIBits for.
    unsafe {
        let screen = GetDC(std::ptr::null_mut());
        let mem = CreateCompatibleDC(screen);
        let bmp = CreateCompatibleBitmap(screen, w, h);
        let old = SelectObject(mem, bmp);
        let ok = BitBlt(mem, 0, 0, w, h, screen, x, y, SRCCOPY | CAPTUREBLT) != 0;
        let mut bi: BITMAPINFO = std::mem::zeroed();
        bi.bmiHeader.biSize = std::mem::size_of::<BITMAPINFOHEADER>() as u32;
        bi.bmiHeader.biWidth = w;
        bi.bmiHeader.biHeight = -h; // top-down
        bi.bmiHeader.biPlanes = 1;
        bi.bmiHeader.biBitCount = 32;
        bi.bmiHeader.biCompression = BI_RGB;
        let mut buf = vec![0u8; w as usize * h as usize * 4];
        let lines = GetDIBits(mem, bmp, 0, h as u32, buf.as_mut_ptr().cast(), &mut bi, DIB_RGB_COLORS);
        SelectObject(mem, old);
        DeleteObject(bmp);
        DeleteDC(mem);
        ReleaseDC(std::ptr::null_mut(), screen);
        if !ok || lines == 0 {
            return None;
        }
        for px in buf.chunks_exact_mut(4) {
            px.swap(0, 2); // BGRA → RGBA
            px[3] = 255;
        }
        Some(Shot { x, y, w: w as usize, h: h as usize, rgba: buf })
    }
}

#[derive(Default)]
pub(crate) struct SnipState {
    overlay: Option<SnipWindow>,
    shot: Option<Shot>,
    /// Schat was minimized for a desktop shot: bring it back afterwards.
    minimized: bool,
}

impl App {
    /// "window": the Schat window as it is now; "screen": everything behind Schat.
    pub(crate) fn snip(&mut self, mode: &str) {
        if self.snip.overlay.is_some() {
            return;
        }
        let screen = mode == "screen";
        if screen {
            self.ui.window().with_winit_window(|w| w.set_minimized(true));
            self.snip.minimized = true;
        }
        // Let the sheet close (or the minimize animation finish) before grabbing pixels.
        let wait = Duration::from_millis(if screen { 450 } else { 150 });
        slint::Timer::single_shot(wait, move || with_app(|a| a.snip_capture(screen)));
    }

    fn snip_capture(&mut self, screen: bool) {
        let shot = if screen {
            // SAFETY: plain metric queries.
            let (x, y, w, h) = unsafe {
                (
                    GetSystemMetrics(SM_XVIRTUALSCREEN),
                    GetSystemMetrics(SM_YVIRTUALSCREEN),
                    GetSystemMetrics(SM_CXVIRTUALSCREEN),
                    GetSystemMetrics(SM_CYVIRTUALSCREEN),
                )
            };
            capture(x, y, w, h)
        } else {
            let rect = self.ui.window().with_winit_window(|w| {
                let p = w.inner_position().ok()?;
                let s = w.inner_size();
                Some((p.x, p.y, s.width as i32, s.height as i32))
            });
            rect.flatten().and_then(|(x, y, w, h)| capture(x, y, w, h))
        };
        let Some(shot) = shot else {
            self.snip_finish();
            self.toast("Không chụp được màn hình".into());
            return;
        };
        let overlay = match SnipWindow::new() {
            Ok(o) => o,
            Err(e) => {
                self.snip_finish();
                self.toast(format!("Không mở được khung chụp: {e}"));
                return;
            }
        };
        let buf = SharedPixelBuffer::<slint::Rgba8Pixel>::clone_from_slice(&shot.rgba, shot.w as u32, shot.h as u32);
        overlay.set_shot(slint::Image::from_rgba8(buf));
        overlay.window().set_position(PhysicalPosition::new(shot.x, shot.y));
        overlay.window().set_size(PhysicalSize::new(shot.w as u32, shot.h as u32));
        overlay.on_cancel(|| with_app(|a| a.snip_finish()));
        overlay.on_done(|x, y, w, h, ww, wh| with_app(|a| a.snip_done(x, y, w, h, ww, wh)));
        let _ = overlay.show();
        overlay.window().with_winit_window(|w| w.focus_window());
        self.snip.shot = Some(shot);
        self.snip.overlay = Some(overlay);
    }

    /// The selection, in overlay logical pixels with the overlay's size: crop and copy.
    fn snip_done(&mut self, x: f32, y: f32, w: f32, h: f32, ww: f32, wh: f32) {
        if let Some(shot) = self.snip.shot.take() {
            let (fx, fy) = (shot.w as f32 / ww.max(1.0), shot.h as f32 / wh.max(1.0));
            let cx = ((x * fx).round() as usize).min(shot.w.saturating_sub(1));
            let cy = ((y * fy).round() as usize).min(shot.h.saturating_sub(1));
            let cw = ((w * fx).round() as usize).clamp(1, shot.w - cx);
            let ch = ((h * fy).round() as usize).clamp(1, shot.h - cy);
            let mut out = Vec::with_capacity(cw * ch * 4);
            for row in cy..cy + ch {
                let start = (row * shot.w + cx) * 4;
                out.extend_from_slice(&shot.rgba[start..start + cw * 4]);
            }
            match clip::put_image(cw, ch, out) {
                Ok(()) => self.toast(format!("Đã chụp {cw}×{ch} vào clipboard · Ctrl+V để gửi")),
                Err(e) => self.toast(format!("Không chép được ảnh vào clipboard: {e}")),
            }
        }
        self.snip_finish();
    }

    fn snip_finish(&mut self) {
        if let Some(o) = self.snip.overlay.take() {
            let _ = o.hide();
        }
        self.snip.shot = None;
        if std::mem::take(&mut self.snip.minimized) {
            self.ui.window().with_winit_window(|w| {
                w.set_minimized(false);
                w.focus_window();
            });
        }
        crate::later(|a| a.ui.invoke_refocus());
    }
}
