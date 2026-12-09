//! Platform services: notifications, opening links, saving files, permissions and the photo
//! gallery. Android goes through JNI on the NativeActivity; desktops use the usual tools.

use std::path::Path;

#[cfg(not(target_os = "android"))]
use crate::util;

// -- desktop ------------------------------------------------------------------------------------

/// A new-message notification (`thread` empty: a test one). `silent`: no sound.
#[cfg(not(target_os = "android"))]
pub fn notify(thread: &str, title: &str, body: &str, silent: bool) {
    #[cfg(windows)]
    crate::toast::show(crate::toast::Toast {
        tag: thread.into(),
        title: title.into(),
        lines: vec![body.into()],
        reply: !thread.is_empty(),
        silent,
        ..Default::default()
    });
    #[cfg(not(windows))]
    {
        let _ = silent;
        util::notify(thread, title.to_string(), body.to_string());
    }
}

/// Why the system will not show our notifications, if it will not.
#[cfg(not(target_os = "android"))]
pub fn notification_block() -> Option<String> {
    #[cfg(windows)]
    return crate::toast::blocked();
    #[cfg(not(windows))]
    None
}

#[cfg(not(target_os = "android"))]
pub fn can_request_notification_permission() -> bool {
    false
}

/// Android only: battery optimisation (desktops: nothing to do).
#[cfg(not(target_os = "android"))]
pub fn battery_unrestricted() -> bool {
    true
}

#[cfg(not(target_os = "android"))]
pub fn request_unrestricted_battery() {}

#[cfg(not(target_os = "android"))]
pub fn request_notification_permission() {}

/// The system's notification settings (Windows: Settings → System → Notifications).
#[cfg(not(target_os = "android"))]
pub fn open_notification_settings() {
    #[cfg(windows)]
    let _ = std::process::Command::new("explorer.exe").arg("ms-settings:notifications").spawn();
}

/// Windows: start with Windows (hidden in the tray), `HKCU\...\Run\zl-sv`.
#[cfg(windows)]
const RUN_KEY: &str = "Software\\Microsoft\\Windows\\CurrentVersion\\Run";

#[cfg(windows)]
fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(Some(0)).collect()
}

#[cfg(windows)]
pub fn autostart() -> bool {
    use windows_sys::Win32::System::Registry::{RegGetValueW, HKEY_CURRENT_USER, RRF_RT_REG_SZ};
    let (key, name) = (wide(RUN_KEY), wide("Schat"));
    let mut size = 0u32;
    // SAFETY: NUL-terminated strings we own; size query only.
    unsafe { RegGetValueW(HKEY_CURRENT_USER, key.as_ptr(), name.as_ptr(), RRF_RT_REG_SZ, std::ptr::null_mut(), std::ptr::null_mut(), &mut size) == 0 }
}

#[cfg(windows)]
pub fn set_autostart(on: bool) -> Result<(), String> {
    use windows_sys::Win32::System::Registry::{RegDeleteKeyValueW, RegSetKeyValueW, HKEY_CURRENT_USER, REG_SZ};
    let (key, name) = (wide(RUN_KEY), wide("Schat"));
    let rc = if on {
        let exe = std::env::current_exe().map_err(|e| e.to_string())?;
        let cmd = wide(&format!("\"{}\" --tray", exe.display()));
        // SAFETY: as above; the data is a NUL-terminated UTF-16 string, length in bytes.
        unsafe { RegSetKeyValueW(HKEY_CURRENT_USER, key.as_ptr(), name.as_ptr(), REG_SZ, cmd.as_ptr() as *const _, (cmd.len() * 2) as u32) }
    } else {
        // SAFETY: as above.
        let rc = unsafe { RegDeleteKeyValueW(HKEY_CURRENT_USER, key.as_ptr(), name.as_ptr()) };
        if rc == 2 { 0 } else { rc } // already absent
    };
    if rc == 0 { Ok(()) } else { Err(format!("lỗi registry {rc}")) }
}

#[cfg(not(target_os = "android"))]
pub fn open_url(url: &str) {
    if url.starts_with("http://") || url.starts_with("https://") {
        let _ = util::open_file(Path::new(url));
    }
}

/// Copy a downloaded file to the Downloads folder under a readable name; returns where.
#[cfg(not(target_os = "android"))]
pub fn save_to_downloads(path: &Path, name: &str, _open: bool) -> std::io::Result<String> {
    let dir = std::env::var_os("XDG_DOWNLOAD_DIR")
        .map(std::path::PathBuf::from)
        .or_else(|| home().map(|h| h.join("Downloads")))
        .unwrap_or_else(std::env::temp_dir);
    let target = unique_target(&dir, name);
    std::fs::create_dir_all(&dir)?;
    std::fs::copy(path, &target)?;
    Ok(target.display().to_string())
}

#[cfg(not(target_os = "android"))]
pub fn can_read_media() -> bool {
    true
}

#[cfg(not(target_os = "android"))]
pub fn request_media_permission() {}

#[cfg(not(target_os = "android"))]
pub fn can_record_audio() -> bool {
    true
}

#[cfg(not(target_os = "android"))]
pub fn request_mic_permission() {}

/// An incoming call: a notification that brings the app to the front when tapped.
#[cfg(not(target_os = "android"))]
pub fn notify_call(title: &str, body: &str) {
    #[cfg(windows)]
    crate::toast::plain(title, body);
    #[cfg(not(windows))]
    util::notify_text(title, body);
}

/// A new app build is available.
#[cfg(not(target_os = "android"))]
pub fn notify_update(text: &str) {
    #[cfg(windows)]
    crate::toast::plain("Schat", text);
    #[cfg(not(windows))]
    let _ = text;
}

/// Hand a downloaded update to the system installer. Windows: `msiexec` with a progress bar
/// only; the MSI closes this app, replaces it and starts the new one.
#[cfg(not(target_os = "android"))]
pub fn install_update(path: &Path) -> Result<(), String> {
    #[cfg(windows)]
    {
        std::process::Command::new("msiexec")
            .arg("/i")
            .arg(path)
            .args(["/passive", "/norestart"])
            .spawn()
            .map(|_| ())
            .map_err(|e| e.to_string())
    }
    #[cfg(not(windows))]
    {
        let _ = path;
        Err("chỉ có cho Windows và Android".into())
    }
}

/// Recent photos/videos (newest first): `(path, is_video)`.
#[cfg(not(target_os = "android"))]
pub fn recent_media() -> Vec<(String, bool)> {
    let home = home().unwrap_or_default();
    scan(&[home.join("Pictures"), home.join("Downloads"), home.join("Videos")]).into_iter().map(|(p, v, _)| (p, v)).collect()
}

#[cfg(not(target_os = "android"))]
fn home() -> Option<std::path::PathBuf> {
    std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE")).map(std::path::PathBuf::from)
}

// -- shared -------------------------------------------------------------------------------------

fn unique_target(dir: &Path, name: &str) -> std::path::PathBuf {
    let clean: String = name.chars().filter(|c| !matches!(c, '/' | '\\') && !c.is_control()).collect();
    let clean = clean.trim().trim_start_matches('.').to_string();
    let clean = if clean.is_empty() { "tep".to_string() } else { clean };
    let mut target = dir.join(&clean);
    let (stem, ext) = match clean.rsplit_once('.') {
        Some((s, e)) => (s.to_string(), format!(".{e}")),
        None => (clean.clone(), String::new()),
    };
    let mut n = 1;
    while target.exists() {
        target = dir.join(format!("{stem} ({n}){ext}"));
        n += 1;
    }
    target
}

const IMAGE_EXT: [&str; 6] = ["jpg", "jpeg", "png", "webp", "gif", "heic"];
const VIDEO_EXT: [&str; 4] = ["mp4", "mov", "3gp", "webm"];

/// Media files under `roots` (3 levels deep), newest first, at most 120.
fn scan(roots: &[std::path::PathBuf]) -> Vec<(String, bool, std::time::SystemTime)> {
    fn walk(dir: &Path, depth: u32, out: &mut Vec<(String, bool, std::time::SystemTime)>) {
        let Ok(rd) = std::fs::read_dir(dir) else { return };
        for e in rd.flatten() {
            let p = e.path();
            let name = e.file_name().to_string_lossy().to_string();
            if name.starts_with('.') {
                continue;
            }
            let Ok(meta) = e.metadata() else { continue };
            if meta.is_dir() {
                if depth < 3 && name != "thumbnails" && name != "cache" {
                    walk(&p, depth + 1, out);
                }
                continue;
            }
            let ext = p.extension().map(|x| x.to_string_lossy().to_lowercase()).unwrap_or_default();
            let video = VIDEO_EXT.contains(&ext.as_str());
            if video || IMAGE_EXT.contains(&ext.as_str()) {
                out.push((p.to_string_lossy().into_owned(), video, meta.modified().unwrap_or(std::time::UNIX_EPOCH)));
            }
        }
    }
    let mut out = Vec::new();
    for r in roots {
        walk(r, 0, &mut out);
    }
    out.sort_by(|a, b| b.2.cmp(&a.2));
    out.dedup_by(|a, b| a.0 == b.0);
    out.truncate(120);
    out
}

// -- Android ------------------------------------------------------------------------------------

#[cfg(target_os = "android")]
pub use android::*;

#[cfg(target_os = "android")]
mod android {
    use std::path::Path;
    use std::sync::OnceLock;

    use jni::objects::{JObject, JValue};
    use jni::JNIEnv;

    use crate::util;

    /// The process's `JavaVM*`.
    static VM: OnceLock<usize> = OnceLock::new();
    /// The open activity (`jobject` from android-activity), while there is one. The process
    /// outlives activities (the KeepAlive service), so this changes and can be empty.
    static ACTIVITY: std::sync::Mutex<Option<usize>> = std::sync::Mutex::new(None);
    /// The application context: notifications and services without an activity.
    static APP_CTX: OnceLock<jni::objects::GlobalRef> = OnceLock::new();

    pub fn android_init(app: &slint::android::AndroidApp) {
        let _ = VM.set(app.vm_as_ptr() as usize);
        *ACTIVITY.lock().unwrap() = Some(app.activity_as_ptr() as usize);
        with_env(|env, act| {
            if APP_CTX.get().is_none() {
                let ctx = env.call_method(act, "getApplicationContext", "()Landroid/content/Context;", &[])?.l()?;
                let _ = APP_CTX.set(env.new_global_ref(ctx)?);
            }
            Ok(())
        });
        start_keepalive();
    }

    /// The activity is going away (the connection stays, see bg.rs).
    pub fn android_detach() {
        *ACTIVITY.lock().unwrap() = None;
    }

    /// Called from `KeepAlive.nativeStart`: remember the VM and the application context; returns
    /// the app's files directory.
    pub fn service_init(env: &mut JNIEnv, ctx: &JObject) -> Option<std::path::PathBuf> {
        if VM.get().is_none() {
            let vm = env.get_java_vm().ok()?;
            let _ = VM.set(vm.get_java_vm_pointer() as usize);
        }
        if APP_CTX.get().is_none() {
            let _ = APP_CTX.set(env.new_global_ref(ctx).ok()?);
        }
        let dir = env.call_method(ctx, "getFilesDir", "()Ljava/io/File;", &[]).ok()?.l().ok()?;
        let path = env.call_method(&dir, "getAbsolutePath", "()Ljava/lang/String;", &[]).ok()?.l().ok()?;
        let path: String = env.get_string(&path.into()).ok()?.into();
        Some(std::path::PathBuf::from(path))
    }

    /// Start the `dev.zlsv.KeepAlive` foreground service (keeps the connection while the app is
    /// in the background or closed). Its class lives in our dex: load it through the app's
    /// class loader (FindClass from a native thread only sees system classes).
    fn start_keepalive() {
        with_env(|env, act| {
            let loader = env.call_method(act, "getClassLoader", "()Ljava/lang/ClassLoader;", &[])?.l()?;
            let name = env.new_string("dev.zlsv.KeepAlive")?;
            let cls = env.call_method(&loader, "loadClass", "(Ljava/lang/String;)Ljava/lang/Class;", &[JValue::Object(&name)])?.l()?;
            let intent = env.new_object(
                "android/content/Intent",
                "(Landroid/content/Context;Ljava/lang/Class;)V",
                &[JValue::Object(act), JValue::Object(&cls)],
            )?;
            env.call_method(act, "startForegroundService", "(Landroid/content/Intent;)Landroid/content/ComponentName;", &[JValue::Object(&intent)])?;
            Ok(())
        });
    }

    /// Whether Android leaves us out of battery optimisation (no Doze limits).
    pub fn battery_unrestricted() -> bool {
        with_env(|env, act| {
            let svc = env.new_string("power")?;
            let pm = env.call_method(act, "getSystemService", "(Ljava/lang/String;)Ljava/lang/Object;", &[JValue::Object(&svc)])?.l()?;
            let pkg = env.call_method(act, "getPackageName", "()Ljava/lang/String;", &[])?.l()?;
            env.call_method(&pm, "isIgnoringBatteryOptimizations", "(Ljava/lang/String;)Z", &[JValue::Object(&pkg)])?.z()
        })
        .unwrap_or(true)
    }

    /// The system dialog "let Schat run in the background" (no battery optimisation).
    pub fn request_unrestricted_battery() {
        with_env(|env, act| {
            let pkg: String = {
                let p = env.call_method(act, "getPackageName", "()Ljava/lang/String;", &[])?.l()?;
                env.get_string(&p.into())?.into()
            };
            let uri_s = env.new_string(format!("package:{pkg}"))?;
            let uri = env.call_static_method("android/net/Uri", "parse", "(Ljava/lang/String;)Landroid/net/Uri;", &[JValue::Object(&uri_s)])?.l()?;
            let action = env.new_string("android.settings.REQUEST_IGNORE_BATTERY_OPTIMIZATIONS")?;
            let intent = env.new_object("android/content/Intent", "(Ljava/lang/String;Landroid/net/Uri;)V", &[JValue::Object(&action), JValue::Object(&uri)])?;
            env.call_method(&intent, "addFlags", "(I)Landroid/content/Intent;", &[JValue::Int(0x1000_0000)])?;
            env.call_method(act, "startActivity", "(Landroid/content/Intent;)V", &[JValue::Object(&intent)])?;
            Ok(())
        });
    }

    /// Run `f` with a JNI env attached to this thread and the open activity (or, without one,
    /// the application context); Java exceptions are cleared and logged.
    fn with_env<R>(f: impl FnOnce(&mut JNIEnv, &JObject) -> jni::errors::Result<R>) -> Option<R> {
        let vm = *VM.get()?;
        // SAFETY: the pointer comes from the JVM and lives as long as the process.
        let vm = unsafe { jni::JavaVM::from_raw(vm as *mut jni::sys::JavaVM) }.ok()?;
        let mut env = vm.attach_current_thread_permanently().ok()?;
        let act = *ACTIVITY.lock().unwrap();
        let owned;
        let target: &JObject = match act {
            // SAFETY: android-activity keeps the activity object alive while it is open.
            Some(a) => {
                owned = unsafe { JObject::from_raw(a as jni::sys::jobject) };
                &owned
            }
            None => APP_CTX.get()?.as_obj(),
        };
        match f(&mut env, target) {
            Ok(r) => Some(r),
            Err(e) => {
                if env.exception_check().unwrap_or(false) {
                    let _ = env.exception_describe();
                    let _ = env.exception_clear();
                }
                util::android_log(&format!("JNI: {e}"));
                None
            }
        }
    }

    fn sdk_int() -> i32 {
        with_env(|env, _| env.get_static_field("android/os/Build$VERSION", "SDK_INT", "I")?.i()).unwrap_or(28)
    }

    fn has_permission(p: &str) -> bool {
        with_env(|env, act| {
            let name = env.new_string(p)?;
            env.call_method(act, "checkSelfPermission", "(Ljava/lang/String;)I", &[JValue::Object(&name)])?.i()
        })
        .is_some_and(|r| r == 0)
    }

    fn request_permissions(perms: &[&str]) {
        with_env(|env, act| {
            let arr = env.new_object_array(perms.len() as i32, "java/lang/String", JObject::null())?;
            for (i, p) in perms.iter().enumerate() {
                let s = env.new_string(p)?;
                env.set_object_array_element(&arr, i as i32, s)?;
            }
            env.call_method(act, "requestPermissions", "([Ljava/lang/String;I)V", &[JValue::Object(&arr), JValue::Int(7)])?;
            Ok(())
        });
    }

    /// Send the app to the background (like Home) without finishing the activity.
    pub fn move_task_to_back() -> bool {
        with_env(|env, act| env.call_method(act, "moveTaskToBack", "(Z)Z", &[JValue::Bool(1)])?.z()).unwrap_or(false)
    }

    pub fn request_notification_permission() {
        if sdk_int() >= 33 && !has_permission("android.permission.POST_NOTIFICATIONS") {
            request_permissions(&["android.permission.POST_NOTIFICATIONS"]);
        }
    }

    pub fn can_read_media() -> bool {
        let sdk = sdk_int();
        if sdk >= 34 {
            // Android 14+: "select photos" grants only the chosen ones (still readable by path).
            has_permission("android.permission.READ_MEDIA_IMAGES")
                || has_permission("android.permission.READ_MEDIA_VISUAL_USER_SELECTED")
        } else if sdk >= 33 {
            has_permission("android.permission.READ_MEDIA_IMAGES")
        } else {
            has_permission("android.permission.READ_EXTERNAL_STORAGE")
        }
    }

    pub fn request_media_permission() {
        if sdk_int() >= 34 {
            request_permissions(&[
                "android.permission.READ_MEDIA_IMAGES",
                "android.permission.READ_MEDIA_VIDEO",
                "android.permission.READ_MEDIA_VISUAL_USER_SELECTED",
            ]);
        } else if sdk_int() >= 33 {
            request_permissions(&["android.permission.READ_MEDIA_IMAGES", "android.permission.READ_MEDIA_VIDEO"]);
        } else {
            request_permissions(&["android.permission.READ_EXTERNAL_STORAGE"]);
        }
    }

    pub fn recent_media() -> Vec<(String, bool)> {
        let root = Path::new("/storage/emulated/0");
        let dirs = ["DCIM", "Pictures", "Download", "Movies"].map(|d| root.join(d));
        super::scan(&dirs).into_iter().map(|(p, v, _)| (p, v)).collect()
    }

    pub fn open_url(url: &str) {
        if !(url.starts_with("http://") || url.starts_with("https://")) {
            return;
        }
        with_env(|env, act| {
            let s = env.new_string(url)?;
            let uri = env.call_static_method("android/net/Uri", "parse", "(Ljava/lang/String;)Landroid/net/Uri;", &[JValue::Object(&s)])?.l()?;
            let action = env.new_string("android.intent.action.VIEW")?;
            let intent = env.new_object("android/content/Intent", "(Ljava/lang/String;Landroid/net/Uri;)V", &[JValue::Object(&action), JValue::Object(&uri)])?;
            env.call_method(&intent, "addFlags", "(I)Landroid/content/Intent;", &[JValue::Int(0x1000_0000)])?;
            env.call_method(act, "startActivity", "(Landroid/content/Intent;)V", &[JValue::Object(&intent)])?;
            Ok(())
        });
    }

    /// Copy into Download/zl-sv (shared storage); optionally hand it to a viewer app.
    pub fn save_to_downloads(path: &Path, name: &str, open: bool) -> std::io::Result<String> {
        let dir = Path::new("/storage/emulated/0/Download/zl-sv");
        std::fs::create_dir_all(dir)?;
        let target = super::unique_target(dir, name);
        std::fs::copy(path, &target)?;
        let shown = target.display().to_string();
        let mime = util::mime_for_name(name);
        with_env(|env, act| {
            // Let the gallery/file apps see it.
            let p = env.new_string(&shown)?;
            let arr = env.new_object_array(1, "java/lang/String", JObject::null())?;
            env.set_object_array_element(&arr, 0, &p)?;
            env.call_static_method(
                "android/media/MediaScannerConnection",
                "scanFile",
                "(Landroid/content/Context;[Ljava/lang/String;[Ljava/lang/String;Landroid/media/MediaScannerConnection$OnScanCompletedListener;)V",
                &[JValue::Object(act), JValue::Object(&arr), JValue::Object(&JObject::null()), JValue::Object(&JObject::null())],
            )?;
            if open {
                // file:// URIs need the strict-mode check off (no FileProvider in a NativeActivity).
                let builder = env.new_object("android/os/StrictMode$VmPolicy$Builder", "()V", &[])?;
                let policy = env.call_method(&builder, "build", "()Landroid/os/StrictMode$VmPolicy;", &[])?.l()?;
                env.call_static_method("android/os/StrictMode", "setVmPolicy", "(Landroid/os/StrictMode$VmPolicy;)V", &[JValue::Object(&policy)])?;
                let file = env.new_object("java/io/File", "(Ljava/lang/String;)V", &[JValue::Object(&p)])?;
                let uri = env.call_static_method("android/net/Uri", "fromFile", "(Ljava/io/File;)Landroid/net/Uri;", &[JValue::Object(&file)])?.l()?;
                let action = env.new_string("android.intent.action.VIEW")?;
                let intent = env.new_object("android/content/Intent", "(Ljava/lang/String;)V", &[JValue::Object(&action)])?;
                let m = env.new_string(mime)?;
                env.call_method(&intent, "setDataAndType", "(Landroid/net/Uri;Ljava/lang/String;)Landroid/content/Intent;", &[JValue::Object(&uri), JValue::Object(&m)])?;
                env.call_method(&intent, "addFlags", "(I)Landroid/content/Intent;", &[JValue::Int(0x1000_0001)])?;
                env.call_method(act, "startActivity", "(Landroid/content/Intent;)V", &[JValue::Object(&intent)])?;
            }
            Ok(())
        });
        Ok(shown)
    }

    pub fn can_record_audio() -> bool {
        has_permission("android.permission.RECORD_AUDIO")
    }

    pub fn request_mic_permission() {
        if !can_record_audio() {
            request_permissions(&["android.permission.RECORD_AUDIO"]);
        }
    }

    pub fn notify_call(title: &str, body: &str) {
        post(1, "calls", "Cuộc gọi", title, body);
    }

    pub fn notify_update(text: &str) {
        post(2, "updates", "Cập nhật", "Schat", text);
    }

    /// Put the APK in Download/zl-sv through MediaStore (that gives a content:// URI we may
    /// share without a FileProvider) and open it with the system package installer. Needs
    /// REQUEST_INSTALL_PACKAGES; the installer itself asks to allow zl-sv as a source once.
    pub fn install_update(path: &Path) -> Result<(), String> {
        let bytes = std::fs::read(path).map_err(|e| e.to_string())?;
        let mime = "application/vnd.android.package-archive";
        let done = with_env(|env, act| {
            let resolver = env.call_method(act, "getContentResolver", "()Landroid/content/ContentResolver;", &[])?.l()?;
            let coll = env
                .get_static_field("android/provider/MediaStore$Downloads", "EXTERNAL_CONTENT_URI", "Landroid/net/Uri;")?
                .l()?;
            // Drop the APKs of earlier updates (ours, so we may).
            let sel = env.new_string("_display_name LIKE 'zl-sv-update%'")?;
            let _ = env.call_method(
                &resolver,
                "delete",
                "(Landroid/net/Uri;Ljava/lang/String;[Ljava/lang/String;)I",
                &[JValue::Object(&coll), JValue::Object(&sel), JValue::Object(&JObject::null())],
            );
            if env.exception_check()? {
                env.exception_clear()?;
            }
            let cv = env.new_object("android/content/ContentValues", "()V", &[])?;
            for (k, v) in [("_display_name", "zl-sv-update.apk"), ("mime_type", mime), ("relative_path", "Download/zl-sv")] {
                let k = env.new_string(k)?;
                let v = env.new_string(v)?;
                env.call_method(&cv, "put", "(Ljava/lang/String;Ljava/lang/String;)V", &[JValue::Object(&k), JValue::Object(&v)])?;
            }
            let uri = env
                .call_method(&resolver, "insert", "(Landroid/net/Uri;Landroid/content/ContentValues;)Landroid/net/Uri;", &[JValue::Object(&coll), JValue::Object(&cv)])?
                .l()?;
            if uri.is_null() {
                return Ok(false);
            }
            let out = env.call_method(&resolver, "openOutputStream", "(Landroid/net/Uri;)Ljava/io/OutputStream;", &[JValue::Object(&uri)])?.l()?;
            for chunk in bytes.chunks(1 << 20) {
                let arr = env.byte_array_from_slice(chunk)?;
                env.call_method(&out, "write", "([BII)V", &[JValue::Object(&arr), JValue::Int(0), JValue::Int(chunk.len() as i32)])?;
                env.delete_local_ref(arr)?;
            }
            env.call_method(&out, "close", "()V", &[])?;
            let action = env.new_string("android.intent.action.VIEW")?;
            let intent = env.new_object("android/content/Intent", "(Ljava/lang/String;)V", &[JValue::Object(&action)])?;
            let m = env.new_string(mime)?;
            env.call_method(&intent, "setDataAndType", "(Landroid/net/Uri;Ljava/lang/String;)Landroid/content/Intent;", &[JValue::Object(&uri), JValue::Object(&m)])?;
            // FLAG_GRANT_READ_URI_PERMISSION | FLAG_ACTIVITY_NEW_TASK
            env.call_method(&intent, "addFlags", "(I)Landroid/content/Intent;", &[JValue::Int(0x1000_0001)])?;
            env.call_method(act, "startActivity", "(Landroid/content/Intent;)V", &[JValue::Object(&intent)])?;
            Ok(true)
        });
        match done {
            Some(true) => Ok(()),
            Some(false) => Err("không tạo được tệp trong Download".into()),
            None => Err("Android từ chối (xem logcat zl-sv)".into()),
        }
    }

    /// `silent`: on a channel without sound (Android fixes a channel's sound once created).
    pub fn notify(thread: &str, title: &str, body: &str, silent: bool) {
        let id = (thread.bytes().fold(7i32, |h, b| h.wrapping_mul(31).wrapping_add(b as i32))) & 0x7fff_ffff;
        if silent {
            post(id.max(3), "messages_quiet", "Tin nhắn (không âm thanh)", title, body);
        } else {
            post(id.max(3), "messages", "Tin nhắn", title, body);
        }
    }

    pub fn can_request_notification_permission() -> bool {
        sdk_int() >= 33 && !has_permission("android.permission.POST_NOTIFICATIONS")
    }

    /// Why Android will not show our notifications, if it will not.
    pub fn notification_block() -> Option<String> {
        if sdk_int() >= 33 && !has_permission("android.permission.POST_NOTIFICATIONS") {
            return Some("Chưa cho phép Schat gửi thông báo".into());
        }
        let state = with_env(|env, act| {
            let svc = env.new_string("notification")?;
            let nm = env.call_method(act, "getSystemService", "(Ljava/lang/String;)Ljava/lang/Object;", &[JValue::Object(&svc)])?.l()?;
            if !env.call_method(&nm, "areNotificationsEnabled", "()Z", &[])?.z()? {
                return Ok(1);
            }
            let id = env.new_string("messages")?;
            let ch = env.call_method(&nm, "getNotificationChannel", "(Ljava/lang/String;)Landroid/app/NotificationChannel;", &[JValue::Object(&id)])?.l()?;
            if !ch.is_null() && env.call_method(&ch, "getImportance", "()I", &[])?.i()? == 0 {
                return Ok(2);
            }
            Ok(0)
        });
        match state {
            Some(1) => Some("Thông báo của Schat đang bị tắt trong cài đặt Android".into()),
            Some(2) => Some("Loại thông báo \"Tin nhắn\" của Schat đang bị tắt".into()),
            _ => None,
        }
    }

    /// Android's notification settings page for zl-sv.
    pub fn open_notification_settings() {
        with_env(|env, act| {
            let action = env.new_string("android.settings.APP_NOTIFICATION_SETTINGS")?;
            let intent = env.new_object("android/content/Intent", "(Ljava/lang/String;)V", &[JValue::Object(&action)])?;
            let key = env.new_string("android.provider.extra.APP_PACKAGE")?;
            let pkg = env.call_method(act, "getPackageName", "()Ljava/lang/String;", &[])?.l()?;
            env.call_method(&intent, "putExtra", "(Ljava/lang/String;Ljava/lang/String;)Landroid/content/Intent;", &[JValue::Object(&key), JValue::Object(&pkg)])?;
            env.call_method(&intent, "addFlags", "(I)Landroid/content/Intent;", &[JValue::Int(0x1000_0000)])?;
            env.call_method(act, "startActivity", "(Landroid/content/Intent;)V", &[JValue::Object(&intent)])?;
            Ok(())
        });
    }

    /// A high-importance notification on `channel`; tapping it brings the app back.
    fn post(id: i32, channel: &str, channel_name: &str, title: &str, body: &str) {
        let quiet = channel.ends_with("_quiet");
        with_env(|env, act| {
            let svc = env.new_string("notification")?;
            let nm = env.call_method(act, "getSystemService", "(Ljava/lang/String;)Ljava/lang/Object;", &[JValue::Object(&svc)])?.l()?;
            let ch_id = env.new_string(channel)?;
            let ch_name = env.new_string(channel_name)?;
            let channel = env.new_object(
                "android/app/NotificationChannel",
                "(Ljava/lang/String;Ljava/lang/CharSequence;I)V",
                &[JValue::Object(&ch_id), JValue::Object(&ch_name), JValue::Int(4)],
            )?;
            if quiet {
                let null = JObject::null();
                env.call_method(&channel, "setSound", "(Landroid/net/Uri;Landroid/media/AudioAttributes;)V", &[JValue::Object(&null), JValue::Object(&null)])?;
                env.call_method(&channel, "enableVibration", "(Z)V", &[JValue::Bool(0)])?;
            }
            env.call_method(&nm, "createNotificationChannel", "(Landroid/app/NotificationChannel;)V", &[JValue::Object(&channel)])?;
            let b = env.new_object("android/app/Notification$Builder", "(Landroid/content/Context;Ljava/lang/String;)V", &[JValue::Object(act), JValue::Object(&ch_id)])?;
            let icon = env.get_static_field("android/R$drawable", "sym_action_chat", "I")?.i()?;
            env.call_method(&b, "setSmallIcon", "(I)Landroid/app/Notification$Builder;", &[JValue::Int(icon)])?;
            let t = env.new_string(title)?;
            env.call_method(&b, "setContentTitle", "(Ljava/lang/CharSequence;)Landroid/app/Notification$Builder;", &[JValue::Object(&t)])?;
            let x = env.new_string(body)?;
            env.call_method(&b, "setContentText", "(Ljava/lang/CharSequence;)Landroid/app/Notification$Builder;", &[JValue::Object(&x)])?;
            env.call_method(&b, "setAutoCancel", "(Z)Landroid/app/Notification$Builder;", &[JValue::Bool(1)])?;
            // Tap: bring the app back.
            let pm = env.call_method(act, "getPackageManager", "()Landroid/content/pm/PackageManager;", &[])?.l()?;
            let pkg = env.call_method(act, "getPackageName", "()Ljava/lang/String;", &[])?.l()?;
            let launch = env
                .call_method(&pm, "getLaunchIntentForPackage", "(Ljava/lang/String;)Landroid/content/Intent;", &[JValue::Object(&pkg)])?
                .l()?;
            if !launch.is_null() {
                let pi = env
                    .call_static_method(
                        "android/app/PendingIntent",
                        "getActivity",
                        "(Landroid/content/Context;ILandroid/content/Intent;I)Landroid/app/PendingIntent;",
                        &[JValue::Object(act), JValue::Int(0), JValue::Object(&launch), JValue::Int(0x0400_0000 | 0x0800_0000)],
                    )?
                    .l()?;
                env.call_method(&b, "setContentIntent", "(Landroid/app/PendingIntent;)Landroid/app/Notification$Builder;", &[JValue::Object(&pi)])?;
            }
            let n = env.call_method(&b, "build", "()Landroid/app/Notification;", &[])?.l()?;
            env.call_method(&nm, "notify", "(ILandroid/app/Notification;)V", &[JValue::Int(id), JValue::Object(&n)])?;
            Ok(())
        });
    }
}
