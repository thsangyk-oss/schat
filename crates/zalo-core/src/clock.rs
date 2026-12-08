//! Shared timestamp presentation in the OS timezone; wire epochs stay unchanged.
use chrono::{Local, TimeZone};

pub fn normalize_ts_ms(ts: i64) -> i64 {
    if ts <= 0 {
        0
    } else if ts < 10_000_000_000 {
        ts.saturating_mul(1000)
    } else {
        ts
    }
}

pub fn message_time(ts: i64) -> String {
    message_time_in(ts, &Local)
}

fn message_time_in<T: TimeZone>(ts: i64, timezone: &T) -> String
where
    T::Offset: std::fmt::Display,
{
    let ms = normalize_ts_ms(ts);
    (ms > 0)
        .then(|| timezone.timestamp_millis_opt(ms).single())
        .flatten()
        .map(|date| date.format("%H:%M").to_string())
        .unwrap_or_default()
}

pub fn now_clock() -> String {
    Local::now().format("%H:%M:%S").to_string()
}
