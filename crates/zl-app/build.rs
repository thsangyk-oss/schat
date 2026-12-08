fn main() {
    // One look on every platform: our own widgets, std-widgets only for spinners/lists (material).
    let config = slint_build::CompilerConfiguration::new().with_style("material".into());
    slint_build::compile_with_config("ui/app.slint", config).expect("compile ui/app.slint");

    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        windows_icon();
    }
}

/// Windows: link the icon and version info as the exe's resources (Explorer, taskbar, tray,
/// shortcuts). Needs the mingw `windres`.
fn windows_icon() {
    // The Schat icon set (data/brand, made from the brand master): small sizes are a tighter
    // crop so the tray and title bar stay legible.
    let ico = "data/brand/schat.ico";
    println!("cargo:rerun-if-changed={ico}");
    let out = std::path::PathBuf::from(std::env::var("OUT_DIR").unwrap());
    let ico_path = std::fs::canonicalize(ico).expect("data/brand/schat.ico");
    let rc = out.join("zl-sv.rc");
    // Version resource: the MSI replaces an older exe only when this is newer (and always
    // replaces the unversioned exe that install.ps1 copied). Set by tools/windows/build-msi.sh.
    println!("cargo:rerun-if-env-changed=ZL_BUILD_VERSION");
    let ver = std::env::var("ZL_BUILD_VERSION").unwrap_or_else(|_| "0.1.0".into());
    let mut parts: Vec<u32> = ver.split('.').map(|p| p.parse().unwrap_or(0)).collect();
    parts.resize(4, 0);
    let commas = parts.iter().map(|p| p.to_string()).collect::<Vec<_>>().join(",");
    let dotted = parts.iter().map(|p| p.to_string()).collect::<Vec<_>>().join(".");
    let rc_text = format!(
        "1 ICON \"{ico}\"\n\
         1 VERSIONINFO\nFILEVERSION {commas}\nPRODUCTVERSION {commas}\nFILEOS 0x40004\nFILETYPE 0x1\n\
         BEGIN\n BLOCK \"StringFileInfo\"\n BEGIN\n  BLOCK \"040904b0\"\n  BEGIN\n\
           VALUE \"CompanyName\", \"Schat\"\n\
           VALUE \"FileDescription\", \"Schat\"\n\
           VALUE \"FileVersion\", \"{dotted}\"\n\
           VALUE \"InternalName\", \"zl-app\"\n\
           VALUE \"OriginalFilename\", \"zl-app.exe\"\n\
           VALUE \"ProductName\", \"Schat\"\n\
           VALUE \"ProductVersion\", \"{dotted}\"\n\
          END\n END\n BLOCK \"VarFileInfo\"\n BEGIN\n  VALUE \"Translation\", 0x409, 1200\n END\nEND\n",
        ico = ico_path.display().to_string().replace('\\', "/"),
    );
    std::fs::write(&rc, rc_text).unwrap();
    let res = out.join("zl-sv-res.o");
    let windres = std::env::var("WINDRES").unwrap_or_else(|_| "x86_64-w64-mingw32-windres".into());
    let ok = std::process::Command::new(&windres)
        .arg(&rc)
        .args(["-O", "coff", "-o"])
        .arg(&res)
        .status()
        .map(|s| s.success())
        .unwrap_or(false);
    if ok {
        println!("cargo:rustc-link-arg-bins={}", res.display());
    } else {
        println!("cargo:warning=không có {windres}: exe sẽ không có icon");
    }
}
