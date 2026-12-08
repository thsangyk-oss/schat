//! Auto-update: the server offers the newest Windows/Android build (`Command::CheckUpdate`);
//! when it is newer than this one, a banner offers it, and "Cập nhật" downloads it from the
//! server, checks it and installs it: `msiexec` (the MSI closes and restarts the app) on
//! Windows, the system package installer on Android.

use std::time::Duration;

use zl_client_core::zl_proto::{Command, RespData, UpdateInfo};

use crate::{on_ui, with_app, App};

/// How often to ask the server again while running.
const CHECK_EVERY: Duration = Duration::from_secs(30 * 60);

/// This build's number (minutes since 2026-01-01 UTC), set by the packaging scripts; 0 for
/// developer builds.
pub(crate) fn this_build() -> u64 {
    option_env!("ZL_BUILD").and_then(|b| b.trim().parse().ok()).unwrap_or(0)
}

/// Platforms the server has builds for.
fn platform() -> Option<&'static str> {
    if cfg!(target_os = "android") {
        Some("android")
    } else if cfg!(windows) {
        Some("windows")
    } else {
        None
    }
}

#[derive(Default)]
pub(crate) struct UpdateState {
    pub offered: Option<UpdateInfo>,
    /// Builds already announced with a notification (once each).
    pub announced: u64,
    pub busy: bool,
    pub timer: Option<slint::Timer>,
}

impl App {
    /// Connected: check now, then every half hour.
    pub(crate) fn update_online(&mut self) {
        if platform().is_none() {
            return;
        }
        self.check_update(false);
        if self.update.timer.is_none() {
            let t = slint::Timer::default();
            t.start(slint::TimerMode::Repeated, CHECK_EVERY, || with_app(|a| a.check_update(false)));
            self.update.timer = Some(t);
        }
    }

    /// `manual`: from Settings, so also say when there is nothing new.
    pub(crate) fn check_update(&mut self, manual: bool) {
        let Some(platform) = platform() else {
            if manual {
                self.toast("Bản này cập nhật bằng cách build lại".into());
            }
            return;
        };
        if self.update.busy {
            return;
        }
        self.req(Command::CheckUpdate { platform: platform.into() }, move |a, res| match res {
            Ok(RespData::Update(Some(info))) if info.build > this_build() => a.offer_update(info),
            Ok(RespData::Update(_)) => {
                a.update.offered = None;
                a.ui.set_update_state("".into());
                if manual {
                    a.toast("Đang dùng bản mới nhất".into());
                }
            }
            Ok(_) => {}
            Err(e) if manual => a.toast(format!("Không kiểm tra được cập nhật: {e}")),
            Err(_) => {}
        });
    }

    fn offer_update(&mut self, info: UpdateInfo) {
        if self.update.busy {
            return;
        }
        self.ui.set_update_version(info.version.clone().into());
        self.ui.set_update_notes(info.notes.clone().into());
        self.ui.set_update_size(format!("{:.1} MB", info.size as f64 / 1_048_576.0).into());
        self.ui.set_update_state("available".into());
        if self.update.announced != info.build {
            self.update.announced = info.build;
            crate::platform::notify_update(&format!("Có bản Schat mới ({})", info.version));
        }
        self.update.offered = Some(info);
    }

    /// "Cập nhật": ask the server for the newest build again (a newer one may have been published
    /// since the banner appeared), then download, check and install it.
    pub(crate) fn install_update(&mut self) {
        let Some(platform) = platform() else { return };
        if self.update.busy {
            return;
        }
        self.update.busy = true;
        self.ui.set_update_state("downloading".into());
        self.ui.set_update_progress(0.0);
        self.req(Command::CheckUpdate { platform: platform.into() }, |a, res| {
            a.update.busy = false;
            match res {
                Ok(RespData::Update(Some(info))) if info.build > this_build() => {
                    a.update.offered = Some(info.clone());
                    a.ui.set_update_version(info.version.clone().into());
                    a.download_update();
                }
                Ok(RespData::Update(_)) => {
                    a.update.offered = None;
                    a.ui.set_update_state("".into());
                    a.toast("Đang dùng bản mới nhất".into());
                }
                Ok(_) => {}
                Err(e) => {
                    a.ui.set_update_state("available".into());
                    a.toast(format!("Không kiểm tra được cập nhật: {e}"));
                }
            }
        });
    }

    fn download_update(&mut self) {
        let (Some(info), Some(platform), Some(client)) = (self.update.offered.clone(), platform(), self.client.clone()) else {
            return;
        };
        if self.update.busy {
            return;
        }
        self.update.busy = true;
        self.ui.set_update_state("downloading".into());
        self.ui.set_update_progress(0.0);
        let ext = if platform == "windows" { "msi" } else { "apk" };
        self.rt.spawn(async move {
            let last = std::sync::Mutex::new(0u32);
            let res = client
                .download_update(platform, &info, ext, |done, total| {
                    // At most ~100 UI updates.
                    let pct = (done * 100).checked_div(total).unwrap_or(0).min(100) as u32;
                    let mut l = last.lock().unwrap();
                    if pct != *l {
                        *l = pct;
                        on_ui(move |a| a.ui.set_update_progress(pct as f32 / 100.0));
                    }
                })
                .await;
            on_ui(move |a| match res {
                Ok(path) => a.run_installer(&path),
                Err(e) => {
                    a.update.busy = false;
                    a.ui.set_update_state("available".into());
                    a.toast(format!("Không tải được bản cập nhật: {e}. Bấm Cập nhật để thử lại."));
                    a.check_update(false);
                }
            });
        });
    }

    fn run_installer(&mut self, path: &std::path::Path) {
        self.ui.set_update_state("installing".into());
        match crate::platform::install_update(path) {
            Ok(()) => {
                // Windows: msiexec replaces and restarts us; leave so the exe is free.
                #[cfg(windows)]
                slint::Timer::single_shot(Duration::from_millis(300), || {
                    let _ = slint::quit_event_loop();
                });
                // Android: the system installer takes over; if the user backs out, offer again.
                #[cfg(not(windows))]
                slint::Timer::single_shot(Duration::from_secs(5), || {
                    with_app(|a| {
                        a.update.busy = false;
                        if a.update.offered.is_some() {
                            a.ui.set_update_state("available".into());
                        }
                    })
                });
            }
            Err(e) => {
                self.update.busy = false;
                self.ui.set_update_state("available".into());
                self.toast(format!("Không mở được trình cài: {e}"));
            }
        }
    }
}
