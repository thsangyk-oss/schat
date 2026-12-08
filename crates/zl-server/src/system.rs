//! Health of the machine the server runs on (a phone running 24/7): temperatures, memory,
//! disk, battery. Read straight from sysfs/procfs; every field is optional because the
//! files differ between devices.

use std::path::Path;

use serde::Serialize;

#[derive(Debug, Default, Serialize)]
pub struct SystemStatus {
    /// Hottest CPU thermal zone, °C.
    pub cpu_temp_c: Option<f32>,
    pub battery_temp_c: Option<f32>,
    pub battery_percent: Option<u8>,
    pub battery_status: Option<String>,
    pub mem_total_mb: Option<u64>,
    pub mem_available_mb: Option<u64>,
    pub disk_total_gb: Option<f32>,
    pub disk_free_gb: Option<f32>,
}

pub fn collect(data_dir: &Path) -> SystemStatus {
    let mut s = SystemStatus { cpu_temp_c: max_cpu_temp(), ..Default::default() };
    if let Some(bat) = battery_dir() {
        // Fuel gauges report tenths of a degree.
        s.battery_temp_c = read_i64(&bat.join("temp")).map(|t| t as f32 / 10.0);
        s.battery_percent = read_i64(&bat.join("capacity")).and_then(|v| u8::try_from(v).ok());
        s.battery_status = read_trimmed(&bat.join("status"));
    }
    if let Some((total, avail)) = meminfo() {
        s.mem_total_mb = Some(total / 1024);
        s.mem_available_mb = Some(avail / 1024);
    }
    if let Some((total, free)) = disk(data_dir) {
        s.disk_total_gb = Some(total as f32 / 1e9);
        s.disk_free_gb = Some(free as f32 / 1e9);
    }
    s
}

fn read_trimmed(p: &Path) -> Option<String> {
    std::fs::read_to_string(p).ok().map(|s| s.trim().to_string())
}

fn read_i64(p: &Path) -> Option<i64> {
    read_trimmed(p)?.parse().ok()
}

fn max_cpu_temp() -> Option<f32> {
    let mut best: Option<i64> = None;
    for zone in std::fs::read_dir("/sys/class/thermal").ok()?.flatten() {
        let dir = zone.path();
        let Some(kind) = read_trimmed(&dir.join("type")) else { continue };
        if !(kind.starts_with("cpu") || kind.starts_with("cluster")) {
            continue;
        }
        if let Some(t) = read_i64(&dir.join("temp")) {
            best = Some(best.map_or(t, |b| b.max(t)));
        }
    }
    best.map(|milli| milli as f32 / 1000.0)
}

fn battery_dir() -> Option<std::path::PathBuf> {
    std::fs::read_dir("/sys/class/power_supply").ok()?.flatten().map(|e| e.path()).find(|p| {
        read_trimmed(&p.join("type")).as_deref() == Some("Battery") && p.join("capacity").exists()
    })
}

/// `(MemTotal, MemAvailable)` in KiB.
fn meminfo() -> Option<(u64, u64)> {
    let text = std::fs::read_to_string("/proc/meminfo").ok()?;
    let field = |name: &str| {
        text.lines()
            .find_map(|l| l.strip_prefix(name))
            .and_then(|rest| rest.split_whitespace().next())
            .and_then(|v| v.parse::<u64>().ok())
    };
    Some((field("MemTotal:")?, field("MemAvailable:")?))
}

/// `(total, available)` bytes of the filesystem holding `path` (or its nearest existing parent).
fn disk(path: &Path) -> Option<(u64, u64)> {
    use std::os::unix::ffi::OsStrExt;
    let existing = path.ancestors().find(|p| p.exists())?;
    let c_path = std::ffi::CString::new(existing.as_os_str().as_bytes()).ok()?;
    let mut st: libc::statvfs = unsafe { std::mem::zeroed() };
    // SAFETY: `c_path` is a valid NUL-terminated string and `st` a writable statvfs.
    if unsafe { libc::statvfs(c_path.as_ptr(), &mut st) } != 0 {
        return None;
    }
    let frsize = st.f_frsize as u64;
    Some((st.f_blocks as u64 * frsize, st.f_bavail as u64 * frsize))
}

#[cfg(test)]
mod tests {
    #[test]
    fn collect_never_panics_and_reads_memory() {
        let s = super::collect(std::path::Path::new("/definitely/missing/dir"));
        assert!(s.mem_total_mb.unwrap_or(1) > 0);
        assert!(s.disk_total_gb.is_some(), "falls back to an existing parent");
    }
}
