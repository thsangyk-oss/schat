//! Package `libzl_app.so` into a signed APK (v2 signature) with pure Rust: no aapt2/zipalign/
//! apksigner, which Google ships for x86_64 hosts only.
//!
//! zl-apk --lib <libzl_app.so> [--lib <extra.so>…] --android-jar <android.jar> --icon <icon.svg>
//!        --key <key+cert.pem> --version-code N --version-name X --out <app.apk> [--arch aarch64|x86_64]

use std::path::{Path, PathBuf};

use anyhow::{bail, Context, Result};
use apk::manifest::{Activity, IntentFilter, MetaData, Permission};
use apk::{AndroidManifest, Apk, Signer, Target};

const PACKAGE: &str = "dev.zlsv.app";
const MIN_SDK: u32 = 28;
// 34, not 35: API 35 forces edge-to-edge and the UI would sit under the status bar.
const TARGET_SDK: u32 = 34;

struct Args {
    libs: Vec<PathBuf>,
    android_jar: PathBuf,
    icon: PathBuf,
    key: PathBuf,
    version_code: u32,
    version_name: String,
    out: PathBuf,
    target: Target,
    /// classes.dex with our Java part (the KeepAlive foreground service).
    dex: Option<PathBuf>,
}

fn parse() -> Result<Args> {
    let mut a = std::env::args().skip(1);
    let (mut libs, mut jar, mut icon, mut key, mut code, mut name, mut out) = (vec![], None, None, None, 1, "0.1.0".to_string(), None);
    let mut target = Target::Arm64V8a;
    let mut dex = None;
    while let Some(flag) = a.next() {
        let mut v = || a.next().with_context(|| format!("{flag} cần giá trị"));
        match flag.as_str() {
            "--lib" => libs.push(PathBuf::from(v()?)),
            "--android-jar" => jar = Some(PathBuf::from(v()?)),
            "--icon" => icon = Some(PathBuf::from(v()?)),
            "--key" => key = Some(PathBuf::from(v()?)),
            "--version-code" => code = v()?.parse()?,
            "--version-name" => name = v()?,
            "--out" => out = Some(PathBuf::from(v()?)),
            "--dex" => dex = Some(PathBuf::from(v()?)),
            "--arch" => {
                target = match v()?.as_str() {
                    "aarch64" => Target::Arm64V8a,
                    "x86_64" => Target::X86_64,
                    other => bail!("kiến trúc không hỗ trợ: {other}"),
                }
            }
            other => bail!("không hiểu tham số {other}"),
        }
    }
    if libs.is_empty() {
        bail!("thiếu --lib");
    }
    Ok(Args {
        libs,
        android_jar: jar.context("thiếu --android-jar")?,
        icon: icon.context("thiếu --icon")?,
        key: key.context("thiếu --key")?,
        version_code: code,
        version_name: name,
        out: out.context("thiếu --out")?,
        target,
        dex,
    })
}

fn manifest(a: &Args) -> AndroidManifest {
    let mut m = AndroidManifest::default();
    m.package = Some(PACKAGE.into());
    m.version_code = Some(a.version_code);
    m.version_name = Some(a.version_name.clone());
    m.sdk.min_sdk_version = Some(MIN_SDK);
    m.sdk.target_sdk_version = Some(TARGET_SDK);
    m.uses_permission = [
        ("android.permission.INTERNET", None),
        ("android.permission.ACCESS_NETWORK_STATE", None),
        // New-message notifications (asked at run time on Android 13+).
        ("android.permission.POST_NOTIFICATIONS", None),
        // Calls: microphone (asked when answering/dialing) and speaker routing.
        ("android.permission.RECORD_AUDIO", None),
        ("android.permission.MODIFY_AUDIO_SETTINGS", None),
        // Auto-update: open downloaded APKs with the system installer.
        ("android.permission.REQUEST_INSTALL_PACKAGES", None),
        // Stay connected in the background: a foreground service (dev.zlsv.KeepAlive) and
        // asking to be left out of battery optimisation.
        ("android.permission.FOREGROUND_SERVICE", None),
        ("android.permission.FOREGROUND_SERVICE_DATA_SYNC", None),
        ("android.permission.REQUEST_IGNORE_BATTERY_OPTIMIZATIONS", None),
        // Photo/video picker inside the app (Android 13+ / older).
        ("android.permission.READ_MEDIA_IMAGES", None),
        ("android.permission.READ_MEDIA_VIDEO", None),
        // Android 14+ "select photos" (partial access).
        ("android.permission.READ_MEDIA_VISUAL_USER_SELECTED", None),
        ("android.permission.READ_EXTERNAL_STORAGE", Some(32)),
        // Saving files to Download/ on Android 9.
        ("android.permission.WRITE_EXTERNAL_STORAGE", Some(28)),
    ]
    .into_iter()
    .map(|(n, max)| Permission { name: n.into(), max_sdk_version: max })
    .collect();
    m.application.label = Some("Schat".into());
    m.application.has_code = Some(a.dex.is_some());
    if a.dex.is_some() {
        m.application.services = vec![apk::manifest::Service {
            name: "dev.zlsv.KeepAlive".into(),
            exported: Some(false),
            foreground_service_type: Some("dataSync".into()),
        }];
    }
    m.application.theme = Some("@android:style/Theme.Material.Light.NoActionBar".into());
    m.application.activities = vec![Activity {
        name: Some("android.app.NativeActivity".into()),
        label: Some("Schat".into()),
        exported: Some(true),
        launch_mode: Some("singleTask".into()),
        config_changes: Some("orientation|screenSize|screenLayout|smallestScreenSize|keyboard|keyboardHidden|navigation|density|uiMode".into()),
        window_soft_input_mode: Some("adjustResize".into()),
        hardware_accelerated: Some(true),
        meta_data: vec![MetaData { name: "android.app.lib_name".into(), value: "zl_app".into() }],
        intent_filters: vec![IntentFilter {
            actions: vec!["android.intent.action.MAIN".into()],
            categories: vec!["android.intent.category.LAUNCHER".into()],
            data: vec![],
        }],
        ..Default::default()
    }];
    m
}

/// The 512×512 PNG `apk` scales mipmaps from: a PNG icon as is, an SVG rendered.
fn render_icon(svg: &Path, png: &Path) -> Result<()> {
    if svg.extension().is_some_and(|e| e.eq_ignore_ascii_case("png")) {
        std::fs::copy(svg, png)?;
        return Ok(());
    }
    let mut opt = resvg::usvg::Options::default();
    opt.fontdb_mut().load_system_fonts();
    let tree = resvg::usvg::Tree::from_data(&std::fs::read(svg)?, &opt)?;
    let size = 512;
    let mut pixmap = resvg::tiny_skia::Pixmap::new(size, size).context("pixmap")?;
    let s = size as f32 / tree.size().width().max(tree.size().height());
    resvg::render(&tree, resvg::tiny_skia::Transform::from_scale(s, s), &mut pixmap.as_mut());
    pixmap.save_png(png)?;
    Ok(())
}

fn main() -> Result<()> {
    let a = parse()?;
    let png = a.out.with_extension("icon.png");
    render_icon(&a.icon, &png)?;
    let signer = Signer::from_path(&a.key).context("đọc khóa ký")?;

    let unsigned = a.out.with_extension("apk.tmp");
    let mut apk = Apk::new(unsigned.clone(), manifest(&a), true)?;
    apk.add_res(Some(&png), &a.android_jar)?;
    for lib in &a.libs {
        apk.add_lib(a.target, lib)?;
    }
    if let Some(dex) = &a.dex {
        apk.add_dex(dex)?;
    }
    apk.finish(Some(signer))?;
    std::fs::rename(&unsigned, &a.out)?;
    let _ = std::fs::remove_file(&png);
    let certs = Apk::verify(&a.out)?;
    println!("{} ({} chứng chỉ, {} KB)", a.out.display(), certs.len(), std::fs::metadata(&a.out)?.len() / 1024);
    Ok(())
}
