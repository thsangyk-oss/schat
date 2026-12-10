//! Auto-update: the server offers the newest Windows/Android build (`Command::CheckUpdate`);
//! when it is newer than this one, a banner offers it, and "Cập nhật" downloads it from the
//! server, checks it and installs it: `msiexec` (the MSI closes and restarts the app) on
//! Windows, the system package installer on Android.
//!
//! Windows first tries a patch: the server keeps zstd `--patch-from` patches from recent builds'
//! exes to the newest one, usually a few MB. The app rebuilds the new exe from its own, checks
//! its SHA-256, swaps it in (a running exe can be renamed) and starts it; the new process waits
//! for this one to exit. No patch for this build, or anything fails: the MSI as before.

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
        self.download(true);
    }

    #[cfg(windows)]
    fn download_full(&mut self) {
        self.download(false);
    }

    /// `try_patch`: Windows, try the exe patch before the installer.
    fn download(&mut self, try_patch: bool) {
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
        #[cfg(not(windows))]
        let _ = try_patch;
        self.rt.spawn(async move {
            #[cfg(windows)]
            if try_patch && this_build() > 0 {
                match patch::fetch_and_apply(&client, info.build).await {
                    Ok(Some(new_exe)) => {
                        on_ui(move |a| a.swap_and_restart(new_exe));
                        return;
                    }
                    Ok(None) => {}
                    Err(e) => eprintln!("zl-sv: bản vá không dùng được ({e}), tải bản cài đầy đủ"),
                }
            }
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

    /// The patched exe is ready: put it in place of this one and start it.
    #[cfg(windows)]
    fn swap_and_restart(&mut self, new_exe: std::path::PathBuf) {
        self.ui.set_update_state("installing".into());
        match patch::swap(&new_exe) {
            Ok(()) => {
                slint::Timer::single_shot(Duration::from_millis(300), || {
                    let _ = slint::quit_event_loop();
                });
            }
            Err(e) => {
                // Fall back to the installer.
                self.update.busy = false;
                self.toast(format!("Không thay được tệp chạy ({e}), tải bản cài đầy đủ…"));
                let _ = std::fs::remove_file(&new_exe);
                self.update.busy = false;
                self.download_full();
            }
        }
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

/// Windows: the exe patch and the swap.
#[cfg(windows)]
pub(crate) mod patch {
    use std::io::Read;
    use std::path::{Path, PathBuf};

    use sha2::Digest;
    use zl_client_core::Client;

    use super::this_build;

    /// The running exe renamed out of the way, deleted by the next start.
    const OLD_NAME: &str = "zl-app.old.exe";

    /// Download the patch from this build and build the new exe next to this one
    /// (`zl-app.new.exe`). `None`: no patch for this build (or for a different newest build).
    pub(crate) async fn fetch_and_apply(client: &Client, want: u64) -> Result<Option<PathBuf>, String> {
        let Some((bytes, build, sha, size)) = client.download_patch("windows", this_build()).await.map_err(|e| e.to_string())? else {
            return Ok(None);
        };
        if build != want {
            return Ok(None);
        }
        tokio::task::spawn_blocking(move || apply(&bytes, &sha, size).map(Some)).await.map_err(|e| e.to_string())?
    }

    fn apply(patch: &[u8], sha: &str, size: u64) -> Result<PathBuf, String> {
        let exe = std::env::current_exe().map_err(|e| e.to_string())?;
        let old = std::fs::read(&exe).map_err(|e| e.to_string())?;
        let mut dec = zstd::stream::read::Decoder::with_ref_prefix(patch, &old).map_err(|e| e.to_string())?;
        dec.window_log_max(31).map_err(|e| e.to_string())?;
        let mut out = Vec::with_capacity(size as usize);
        dec.read_to_end(&mut out).map_err(|e| format!("giải bản vá: {e}"))?;
        let hex: String = sha2::Sha256::digest(&out).iter().map(|b| format!("{b:02x}")).collect();
        if !hex.eq_ignore_ascii_case(sha) || out.len() as u64 != size {
            return Err("bản vá cho ra tệp sai SHA-256".into());
        }
        let new = exe.with_file_name("zl-app.new.exe");
        std::fs::write(&new, &out).map_err(|e| e.to_string())?;
        Ok(new)
    }

    /// Rename the running exe away, put the new one in its place and start it. It waits for
    /// this process to exit (`--wait-pid`) before its single-instance check.
    pub(crate) fn swap(new: &Path) -> Result<(), String> {
        let exe = std::env::current_exe().map_err(|e| e.to_string())?;
        let old = exe.with_file_name(OLD_NAME);
        let _ = std::fs::remove_file(&old);
        std::fs::rename(&exe, &old).map_err(|e| e.to_string())?;
        if let Err(e) = std::fs::rename(new, &exe) {
            let _ = std::fs::rename(&old, &exe);
            return Err(e.to_string());
        }
        std::process::Command::new(&exe)
            .args(["--wait-pid", &std::process::id().to_string()])
            .spawn()
            .map(|_| ())
            .map_err(|e| {
                // Put the old one back so a shortcut still finds a working app.
                let _ = std::fs::rename(&exe, new);
                let _ = std::fs::rename(&old, &exe);
                e.to_string()
            })
    }

    /// At start: after an exe update, wait for the previous process to exit (so the single-
    /// instance check does not find it), then remove its renamed exe.
    pub(crate) fn after_update() {
        use windows_sys::Win32::Foundation::CloseHandle;
        use windows_sys::Win32::System::Threading::{OpenProcess, WaitForSingleObject, PROCESS_SYNCHRONIZE};
        let args: Vec<String> = std::env::args().collect();
        if let Some(pid) = args.iter().position(|a| a == "--wait-pid").and_then(|i| args.get(i + 1)).and_then(|p| p.parse::<u32>().ok()) {
            // SAFETY: a process handle we open, wait on and close.
            unsafe {
                let h = OpenProcess(PROCESS_SYNCHRONIZE, 0, pid);
                if !h.is_null() {
                    WaitForSingleObject(h, 15_000);
                    CloseHandle(h);
                }
            }
        }
        if let Ok(exe) = std::env::current_exe() {
            let _ = std::fs::remove_file(exe.with_file_name(OLD_NAME));
            let _ = std::fs::remove_file(exe.with_file_name("zl-app.new.exe"));
        }
    }
}
