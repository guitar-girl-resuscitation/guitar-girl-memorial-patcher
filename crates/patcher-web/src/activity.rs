//! Aggregate opt-out launch counts only. Deduplication lives on the installation.
//! The stable gateway already accepts /api/v1/update. GET never counts a launch.
use super::*;
use std::io::{self, Write};
use subtle::ConstantTimeEq;
use time::{Date, Month, OffsetDateTime};

const PAGE: usize = 366;

#[derive(Default, Deserialize, Serialize)]
struct Counts {
    starts: u64,
    upgrades: BTreeMap<u32, u64>,
}

#[derive(Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct Timing {
    first_at: Option<String>,
    last_at: Option<String>,
    hourly: [u64; 24],
}

impl Timing {
    fn observe(&mut self, now: OffsetDateTime) {
        let stamp = format!(
            "{}T{:02}:{:02}:{:02}Z",
            now.date(),
            now.hour(),
            now.minute(),
            now.second()
        );
        if self.first_at.as_ref().is_none_or(|s| &stamp < s) {
            self.first_at = Some(stamp.clone());
        }
        if self.last_at.as_ref().is_none_or(|s| &stamp > s) {
            self.last_at = Some(stamp);
        }
        let count = &mut self.hourly[usize::from(now.hour())];
        *count = count.saturating_add(1);
    }
}

#[derive(Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct Daily {
    starts: u64,
    upgrades: BTreeMap<u32, u64>,
    start_times: Timing,
    upgrade_times: BTreeMap<u32, Timing>,
}

fn increment(root: &Path, received: OffsetDateTime, upgraded_to: Option<u32>) -> io::Result<()> {
    let now = received.to_offset(time::UtcOffset::UTC);
    let dir = root.join("activity");
    fs::create_dir_all(&dir)?;
    // Overlapping blue/green workers share the private cache directory.
    let lock = fs::File::options()
        .create(true)
        .truncate(false)
        .write(true)
        .open(root.join("daily-starts.lock"))?;
    lock.lock()?;
    let path = dir.join(format!("{}.json", now.date()));
    let mut row: Daily = match fs::read(&path) {
        Ok(data) => serde_json::from_slice(&data)?,
        Err(e) if e.kind() == io::ErrorKind::NotFound => Daily::default(),
        Err(e) => return Err(e),
    };
    let (count, times) = match upgraded_to {
        Some(code) => (
            row.upgrades.entry(code).or_default(),
            row.upgrade_times.entry(code).or_default(),
        ),
        None => (&mut row.starts, &mut row.start_times),
    };
    *count = count.saturating_add(1);
    times.observe(now);
    let mut tmp = tempfile::NamedTempFile::new_in(dir)?;
    serde_json::to_writer(&mut tmp, &row)?;
    tmp.flush()?;
    tmp.as_file().sync_data()?;
    tmp.persist(path).map_err(|e| e.error)?;
    Ok(())
}

fn date(s: &str) -> Option<Date> {
    if s.len() != 10 || !s.is_ascii() {
        return None;
    }
    let mut fields = s.split('-');
    let year = fields.next()?.parse().ok()?;
    let month = Month::try_from(fields.next()?.parse::<u8>().ok()?).ok()?;
    let day = fields.next()?.parse().ok()?;
    let d = Date::from_calendar_date(year, month, day).ok()?;
    (year >= 1970 && d.to_string() == s).then_some(d)
}

#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct Range {
    stats: String,
    from: Option<String>,
    to: Option<String>,
}

fn report(root: &Path, from: Date, to: Date) -> io::Result<serde_json::Value> {
    let dir = root.join("activity");
    let mut dates = std::collections::BTreeSet::new();
    if dir.try_exists()? {
        for entry in fs::read_dir(&dir)? {
            let entry = entry?;
            if !entry.file_type()?.is_file() {
                continue;
            }
            if let Some(d) = entry
                .file_name()
                .to_str()
                .and_then(|s| s.strip_suffix(".json"))
                .and_then(date)
            {
                dates.insert(d);
            }
        }
    }
    // Never rewrite the legacy snapshot. It predates timing fields.
    let mut legacy = BTreeMap::new();
    let path = root.join("daily-starts.json");
    if path.try_exists()? {
        for (day, counts) in serde_json::from_slice::<BTreeMap<i64, Counts>>(&fs::read(path)?)? {
            let day = day
                .checked_mul(86400)
                .and_then(|n| OffsetDateTime::from_unix_timestamp(n).ok())
                .ok_or_else(|| io::Error::other("invalid historical day"))?
                .date();
            dates.insert(day);
            legacy.insert(day, counts);
        }
    }
    let mut selected = dates.range(from..=to).rev();
    let mut days = Vec::new();
    for d in selected.by_ref().take(PAGE) {
        let path = dir.join(format!("{d}.json"));
        let mut row: Daily = if path.try_exists()? {
            serde_json::from_slice(&fs::read(path)?)?
        } else {
            Daily::default()
        };
        let old = legacy.remove(d);
        let partial = old.is_some();
        if let Some(old) = old {
            row.starts = row.starts.saturating_add(old.starts);
            for (code, n) in old.upgrades {
                let v = row.upgrades.entry(code).or_default();
                *v = v.saturating_add(n);
            }
        }
        let mut value = serde_json::to_value(row)?;
        value["date"] = d.to_string().into();
        value["partialTiming"] = partial.into();
        days.push(value);
    }
    Ok(
        serde_json::json!({"timezone":"UTC","days":days,"nextTo":selected.next().map(ToString::to_string)}),
    )
}

// No secret is ever embedded in an APK. The file can be rotated without restart.
pub(super) fn ensure_key(root: &Path) -> io::Result<()> {
    let path = root.join("stats-read.token");
    if path.try_exists()? {
        return Ok(());
    }
    let mut key = [0u8; 32];
    getrandom::fill(&mut key).map_err(|_| io::Error::other("stats key unavailable"))?;
    let mut tmp = tempfile::NamedTempFile::new_in(root)?;
    writeln!(tmp, "{}", hex::encode(key))?;
    tmp.flush()?;
    if let Err(err) = tmp.persist_noclobber(path)
        && err.error.kind() != io::ErrorKind::AlreadyExists
    {
        return Err(err.error);
    }
    Ok(())
}

fn authorized(root: &Path, headers: &HeaderMap) -> bool {
    let Some(value) = headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
    else {
        return false;
    };
    let Ok(key) = fs::read_to_string(root.join("stats-read.token")) else {
        return false;
    };
    let key = key.trim();
    key.len() == 64
        && key.bytes().all(|b| b.is_ascii_hexdigit())
        && bool::from(value.as_bytes().ct_eq(key.as_bytes()))
}

pub(super) async fn query(
    State(state): State<AppState>,
    uri: axum::http::Uri,
    headers: HeaderMap,
) -> Response {
    if !uri
        .query()
        .is_some_and(|q| q.split('&').any(|v| v.split('=').next() == Some("stats")))
    {
        return update_info(State(state)).await.into_response();
    }
    let root = state.config.cache_root.clone();
    if !authorized(&root, &headers) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    let Ok(axum::extract::Query(range)) = axum::extract::Query::<Range>::try_from_uri(&uri) else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    let Some(from) = date(range.from.as_deref().unwrap_or("1970-01-01")) else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    let Some(to) = date(range.to.as_deref().unwrap_or("9999-12-31")) else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    if range.stats != "1" || from > to {
        return StatusCode::BAD_REQUEST.into_response();
    }
    match tokio::task::spawn_blocking(move || report(&root, from, to)).await {
        Ok(Ok(value)) => {
            ([(header::CACHE_CONTROL, "private, no-store")], Json(value)).into_response()
        }
        _ => StatusCode::SERVICE_UNAVAILABLE.into_response(),
    }
}

pub(super) async fn record(State(state): State<AppState>, request: Request) -> StatusCode {
    let received = OffsetDateTime::now_utc();
    let upgraded_to = match request
        .headers()
        .get("x-ggfm-event")
        .and_then(|v| v.to_str().ok())
    {
        Some("daily-start") => None,
        Some("upgrade") => {
            let Some(code) = request
                .headers()
                .get("x-ggfm-version")
                .and_then(|v| v.to_str().ok())
                .and_then(|s| s.parse::<u32>().ok())
            else {
                return StatusCode::BAD_REQUEST;
            };
            let v = &state.config.versions;
            let current =
                ggfm_patcher_core::AndroidVersion::deployment(v.revision, v.deployment_revision)
                    .expect("validated at startup")
                    .version_code;
            if code <= 800000 || code > current || current - code > 32 {
                return StatusCode::BAD_REQUEST;
            }
            Some(code)
        }
        _ => return StatusCode::BAD_REQUEST,
    };
    if request.uri().query().is_some()
        || axum::body::to_bytes(request.into_body(), 0).await.is_err()
    {
        return StatusCode::BAD_REQUEST;
    }
    let root = state.config.cache_root.clone();
    match tokio::task::spawn_blocking(move || increment(&root, received, upgraded_to)).await {
        Ok(Ok(())) => StatusCode::NO_CONTENT,
        _ => StatusCode::SERVICE_UNAVAILABLE,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn instant(day: &str, h: u8, m: u8) -> OffsetDateTime {
        date(day).unwrap().with_hms(h, m, 0).unwrap().assume_utc()
    }

    #[test]
    fn keeps_history_and_groups_by_received_time_even_out_of_order() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        for time in [
            instant("2024-02-29", 23, 59),
            instant("2024-02-29", 0, 1),
            instant("2024-03-01", 0, 0),
            instant("2027-01-01", 0, 0),
        ] {
            increment(root, time, None).unwrap();
        }
        for code in [800061, 800062, 800061] {
            increment(root, instant("2024-02-29", 15, 5), Some(code)).unwrap();
        }
        let first = date("2024-02-29").unwrap();
        let data = report(root, first, date("2024-03-01").unwrap()).unwrap();
        let rows = data["days"].as_array().unwrap();
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0]["starts"], 1);
        assert_eq!(rows[1]["starts"], 2);
        assert_eq!(rows[1]["startTimes"]["firstAt"], "2024-02-29T00:01:00Z");
        assert_eq!(rows[1]["startTimes"]["lastAt"], "2024-02-29T23:59:00Z");
        assert_eq!(rows[1]["upgradeTimes"]["800061"]["hourly"][15], 2);
        assert_eq!(rows[1]["upgrades"]["800062"], 1);
        assert!(date("2025-02-29").is_none());
    }

    #[test]
    fn paginates_and_preserves_legacy_counts_without_inventing_timestamps() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let counts: BTreeMap<_, _> = (0..=PAGE)
            .map(|day| {
                (
                    day,
                    Counts {
                        starts: 1,
                        ..Default::default()
                    },
                )
            })
            .collect();
        fs::write(
            root.join("daily-starts.json"),
            serde_json::to_vec(&counts).unwrap(),
        )
        .unwrap();
        increment(root, instant("1970-01-01", 12, 0), None).unwrap();
        let first = date("1970-01-01").unwrap();
        let page = report(root, first, date("2026-01-01").unwrap()).unwrap();
        assert_eq!(page["days"].as_array().unwrap().len(), PAGE);
        assert_eq!(page["nextTo"], "1970-01-01");
        assert!(page["days"][0]["startTimes"]["firstAt"].is_null());
        let tail = report(root, first, first).unwrap();
        assert_eq!(tail["days"][0]["starts"], 2);
        assert_eq!(tail["days"][0]["partialTiming"], true);
        assert!(tail["nextTo"].is_null());
    }
}
