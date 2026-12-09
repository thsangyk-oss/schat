//! Advanced search (`from:`, `in:`, `after:`, `before:`, `has:`) and group statistics.

use std::collections::HashMap;

use serde::Deserialize;
use serde_json::{json, Value};

use super::args;
use crate::db_ext::SearchFilter;
use crate::send::{internal, ApiResult, Sender};

/// `search.adv {query, thread?, limit?}` → `{messages, filter}`.
///
/// Query words plus filters: `from:lan` (sender name contains), `in:<thread id>`,
/// `after:2026-01-31` / `before:2026-02-01` (local dates), `has:photo|file|link|voice|video`.
pub async fn advanced(sender: &Sender, a: &Value) -> ApiResult<Value> {
    #[derive(Deserialize)]
    struct Q {
        query: String,
        #[serde(default)]
        thread: Option<String>,
        #[serde(default)]
        limit: Option<usize>,
    }
    let q: Q = args(a)?;
    let mut f = parse(&q.query);
    if f.thread.is_none() {
        f.thread = q.thread.filter(|t| !t.is_empty());
    }
    f.limit = q.limit.unwrap_or(100);
    let shown = json!({
        "words": f.words, "from": f.sender, "after_ms": f.after_ms, "before_ms": f.before_ms, "has": f.has,
    });
    if f.words.is_empty() && f.sender.is_none() && f.has.is_none() && f.after_ms.is_none() && f.before_ms.is_none() {
        return Ok(json!({ "messages": [], "filter": shown }));
    }
    let msgs = sender.hub.db.run(move |db| db.search_filtered(&f)).await.map_err(internal)?;
    Ok(json!({ "messages": msgs, "filter": shown }))
}

/// Split a query into words and filters.
pub fn parse(query: &str) -> SearchFilter {
    let mut f = SearchFilter::default();
    for tok in query.split_whitespace() {
        let (k, v) = tok.split_once(':').unwrap_or(("", tok));
        match k.to_lowercase().as_str() {
            "from" | "tu" | "từ" if !v.is_empty() => {
                let s = zl_proto::fold(v);
                f.sender = Some(match f.sender.take() {
                    Some(prev) => format!("{prev} {s}"),
                    None => s,
                });
            }
            "in" | "trong" if !v.is_empty() => f.thread = Some(v.to_string()),
            "after" | "sau" => f.after_ms = date_ms(v),
            "before" | "truoc" | "trước" => f.before_ms = date_ms(v),
            "has" | "co" | "có" => {
                f.has = Some(
                    match zl_proto::fold(v).as_str() {
                        "anh" | "photo" | "image" => "photo",
                        "tep" | "file" => "file",
                        "link" | "lienket" => "link",
                        "thoai" | "voice" => "voice",
                        "video" => "video",
                        other => return_other(other),
                    }
                    .to_string(),
                )
            }
            _ => f.words.push(zl_proto::fold(tok)),
        }
    }
    f
}

fn return_other(s: &str) -> &'static str {
    match s {
        "photos" => "photo",
        _ => "file",
    }
}

/// "2026-01-31" or "31/01/2026" → local midnight in Unix ms (Vietnam time, UTC+7).
fn date_ms(s: &str) -> Option<i64> {
    let parts: Vec<i64> = s.split(['-', '/', '.']).filter_map(|p| p.parse().ok()).collect();
    let (y, m, d) = match parts.as_slice() {
        [y, m, d] if *y > 1000 => (*y, *m, *d),
        [d, m, y] if *y > 1000 => (*y, *m, *d),
        _ => return None,
    };
    if !(1..=12).contains(&m) || !(1..=31).contains(&d) {
        return None;
    }
    Some((days_from_civil(y, m, d) * 86_400 - 7 * 3600) * 1000)
}

/// Days since 1970-01-01 (Howard Hinnant's algorithm).
fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let mp = (m + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// `stats.group {thread, days?}` → who talks most, when, how much.
pub async fn group_stats(sender: &Sender, a: &Value) -> ApiResult<Value> {
    #[derive(Deserialize)]
    struct S {
        thread: String,
        #[serde(default)]
        days: Option<i64>,
    }
    let s: S = args(a)?;
    let days = s.days.unwrap_or(30).clamp(1, 3650);
    let since = crate::db::now_ms() - days * 86_400_000;
    let rows = sender.hub.db.run(move |db| db.thread_activity(&s.thread, since)).await.map_err(internal)?;
    let mut by_sender: HashMap<String, (u32, usize)> = HashMap::new();
    let mut hours = [0u32; 24];
    let mut weekdays = [0u32; 7];
    let mut per_day: HashMap<i64, u32> = HashMap::new();
    let mut mine = 0u32;
    for (name, outgoing, ts, len) in &rows {
        let e = by_sender.entry(if *outgoing { "Bạn".to_string() } else { name.clone() }).or_default();
        e.0 += 1;
        e.1 += len;
        if *outgoing {
            mine += 1;
        }
        let local = ts / 1000 + 7 * 3600;
        hours[((local / 3600) % 24) as usize] += 1;
        let day = local.div_euclid(86_400);
        weekdays[((day + 4).rem_euclid(7)) as usize] += 1; // 1970-01-01 was a Thursday
        *per_day.entry(day).or_default() += 1;
    }
    let mut top: Vec<(String, (u32, usize))> = by_sender.into_iter().collect();
    top.sort_by(|a, b| b.1 .0.cmp(&a.1 .0));
    let busiest = per_day.iter().max_by_key(|(_, n)| **n).map(|(d, n)| json!({ "day_ms": (d * 86_400 - 7 * 3600) * 1000, "count": n }));
    Ok(json!({
        "days": days,
        "total": rows.len(),
        "mine": mine,
        "people": top.len(),
        "top": top.iter().take(15).map(|(n, (c, l))| json!({ "name": n, "count": c, "chars": l })).collect::<Vec<_>>(),
        "hours": hours,
        "weekdays": weekdays,
        "busiest_day": busiest,
    }))
}

#[cfg(test)]
mod tests {
    #[test]
    fn parses_filters() {
        let f = super::parse("họp from:Lan has:ảnh after:2026-01-31 before:01/02/2026");
        assert_eq!(f.words, vec!["hop"]);
        assert_eq!(f.sender.as_deref(), Some("lan"));
        assert_eq!(f.has.as_deref(), Some("photo"));
        // 2026-01-31 00:00 +07:00
        assert_eq!(f.after_ms, Some(1_769_792_400_000));
        assert_eq!(f.before_ms.unwrap() - f.after_ms.unwrap(), 86_400_000);
    }
}
