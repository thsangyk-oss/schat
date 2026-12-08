//! Keyboard diagnostics (desktop): with `ZL_KEYLOG=<file>` every winit keyboard/IME event and
//! every edit of the message box is appended to that file. Off unless the variable is set.

use std::io::Write;
use std::sync::Mutex;

use slint::winit_030::{winit, EventResult, WinitWindowAccessor};
use slint::ComponentHandle;

static FILE: Mutex<Option<std::fs::File>> = Mutex::new(None);

pub fn line(s: &str) {
    if let Ok(mut g) = FILE.lock() {
        if let Some(f) = g.as_mut() {
            let _ = writeln!(f, "{s}");
        }
    }
}

pub fn text(label: &str, t: &str) {
    if FILE.lock().map(|g| g.is_some()).unwrap_or(false) {
        let cps: Vec<String> = t.chars().map(|c| format!("U+{:04X}", c as u32)).collect();
        line(&format!("   {label}: {t:?} [{}]", cps.join(" ")));
    }
}

pub fn install(ui: &crate::AppWindow) {
    let Some(path) = std::env::var_os("ZL_KEYLOG") else { return };
    let Ok(f) = std::fs::OpenOptions::new().create(true).append(true).open(&path) else { return };
    *FILE.lock().unwrap() = Some(f);
    line("== zl-app keylog");
    ui.window().on_winit_window_event(|_, ev| {
        match ev {
            winit::event::WindowEvent::KeyboardInput { event, is_synthetic, .. } => line(&format!(
                "key {:?} logical={:?} text={:?} phys={:?} synthetic={is_synthetic}",
                event.state, event.logical_key, event.text, event.physical_key
            )),
            winit::event::WindowEvent::Ime(i) => line(&format!("ime {i:?}")),
            winit::event::WindowEvent::Focused(f) => line(&format!("focused {f}")),
            winit::event::WindowEvent::ModifiersChanged(m) => line(&format!("mods {:?}", m.state())),
            _ => {}
        }
        EventResult::Propagate
    });
}
