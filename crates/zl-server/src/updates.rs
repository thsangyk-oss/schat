//! App updates: the newest build per platform, published by `tools/publish-update.sh` into
//! `updates/<platform>/` (inside the data folder) as the installer file plus `latest.json`.
//! Apps ask with `Command::CheckUpdate` and download with `GET /api/update/{platform}`.
//! Windows can also update just its exe: `GET /api/update/windows/patch?from=<build>` serves a
//! zstd `--patch-from` patch turning that build's exe into the newest one (publish-update.sh
//! makes them from the last few exes it keeps).

use std::collections::HashMap;
use std::path::PathBuf;

use serde::Deserialize;
use zl_proto::{ApiError, RespData, UpdateInfo};

const UPDATE_DIR: &str = "updates";

#[derive(Debug, Deserialize)]
struct Manifest {
    build: u64,
    version: String,
    /// File name inside the platform folder.
    file: String,
    size: u64,
    sha256: String,
    #[serde(default)]
    notes: String,
    /// Windows: SHA-256 and size of the newest exe, and patches to it by old build number.
    #[serde(default)]
    exe_sha256: String,
    #[serde(default)]
    exe_size: u64,
    #[serde(default)]
    patches: HashMap<String, String>,
}

/// A patch from an older exe to the newest one.
pub struct Patch {
    pub path: PathBuf,
    pub build: u64,
    pub exe_sha256: String,
    pub exe_size: u64,
}

fn known(platform: &str) -> bool {
    matches!(platform, "android" | "windows")
}

/// `latest.json` and the file it names, if both are there.
async fn latest(platform: &str) -> Option<(Manifest, PathBuf)> {
    if !known(platform) {
        return None;
    }
    let dir = PathBuf::from(UPDATE_DIR).join(platform);
    let json = tokio::fs::read_to_string(dir.join("latest.json")).await.ok()?;
    let m: Manifest = serde_json::from_str(&json).ok()?;
    // Only a plain file name: never leave the folder.
    if m.file.is_empty() || m.file.contains(['/', '\\']) || m.file.starts_with('.') {
        return None;
    }
    let path = dir.join(&m.file);
    tokio::fs::metadata(&path).await.ok().filter(|md| md.is_file())?;
    Some((m, path))
}

pub async fn check(platform: &str) -> Result<RespData, ApiError> {
    Ok(RespData::Update(latest(platform).await.map(|(m, _)| UpdateInfo {
        build: m.build,
        version: m.version,
        size: m.size,
        sha256: m.sha256,
        notes: m.notes,
    })))
}

/// The installer file to serve for `platform`: build `build` if it is still kept
/// (`<build>-<file>`, see tools/publish-update.sh), else the newest.
pub async fn file(platform: &str, build: Option<u64>) -> Option<PathBuf> {
    let (m, newest) = latest(platform).await?;
    if let Some(b) = build.filter(|b| *b != m.build) {
        let kept = PathBuf::from(UPDATE_DIR).join(platform).join(format!("{b}-{}", m.file));
        if tokio::fs::metadata(&kept).await.is_ok_and(|md| md.is_file()) {
            return Some(kept);
        }
    }
    Some(newest)
}

/// The patch from build `from` to the newest exe, if publish-update.sh made one.
pub async fn patch(platform: &str, from: u64) -> Option<Patch> {
    let (m, _) = latest(platform).await?;
    if m.exe_sha256.is_empty() || from >= m.build {
        return None;
    }
    let file = m.patches.get(&from.to_string())?;
    if file.is_empty() || file.contains(['/', '\\']) || file.starts_with('.') {
        return None;
    }
    let path = PathBuf::from(UPDATE_DIR).join(platform).join(file);
    tokio::fs::metadata(&path).await.ok().filter(|md| md.is_file())?;
    Some(Patch { path, build: m.build, exe_sha256: m.exe_sha256, exe_size: m.exe_size })
}
