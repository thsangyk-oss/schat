//! Manual check of text selection in message bubbles on a real winit window (Xvfb + xdotool):
//!   SLINT_BACKEND=winit-software xvfb-run -s "-screen 0 1200x780x24" cargo run --example select_test
use slint::{ComponentHandle, ModelRc, SharedString, VecModel};
use zl_app::{AppWindow, MsgItem, Theme};

fn s(t: &str) -> SharedString {
    t.into()
}

fn main() -> anyhow::Result<()> {
    let ui = AppWindow::new()?;
    ui.global::<Theme>().set_mobile(false);
    ui.set_screen(s("main"));
    ui.set_conn_ok(true);
    let m = |id: &str, out: bool, text: &str| MsgItem {
        id: s(id),
        outgoing: out,
        kind: s("text"),
        text: s(text),
        time: s("08:00"),
        first_in_run: true,
        last_in_run: true,
        ..Default::default()
    };
    let model = std::rc::Rc::new(VecModel::from(vec![
        m("a", false, "Dòng tin nhắn thử để chọn chữ bằng chuột kéo thả"),
        m("b", true, "Tin của tôi cũng chọn được"),
    ]));
    ui.set_messages(ModelRc::from(model.clone()));
    // Like the app while avatars/thumbnails arrive: another row changes every 200 ms.
    let t = slint::Timer::default();
    let n = std::cell::Cell::new(0);
    t.start(slint::TimerMode::Repeated, std::time::Duration::from_millis(200), move || {
        n.set(n.get() + 1);
        let mut row = m("b", true, "Tin của tôi cũng chọn được");
        row.time = format!("08:{:02}", n.get() % 60).into();
        slint::Model::set_row_data(&*model, 1, row);
        // the selected row itself, unchanged content
        slint::Model::set_row_data(&*model, 0, m("a", false, "Dòng tin nhắn thử để chọn chữ bằng chuột kéo thả"));
    });
    ui.set_selected_thread(s("1"));
    ui.set_thread_title(s("Thử chọn chữ"));
    ui.run()?;
    Ok(())
}
