//! App updates: the newest build per platform, published by `tools/publish-update.sh` into
//! `updates/<platform>/` (inside the data folder) as the installer file plus `latest.json`.
//! Apps ask with `Command::CheckUpdate` and download with `GET /api/update/{platform}`.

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
