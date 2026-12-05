//! The append-only activity log and the aggregations the dashboard reads.
//!
//! # Why an event log at all
//!
//! The dashboard must be a **view over what the product actually did**, never
//! a separate tracking system that could disagree with reality. So every
//! meaningful action appends one row to `event`, and the dashboard's charts
//! are SQL aggregates over that table.
//!
//! # What is *not* logged
//!
//! Passive events are deliberately absent. There is no file-system watching
//! and no "atime" tracking, because the Windows `NtfsDisableLastAccessUpdate`
//! policy on this machine makes atime unreliable — logging it would put
//! false data into the analytics. What is logged is only what the user did
//! through the app.

use anyhow::Result;
use rusqlite::Connection;
use serde_json::json;

use crate::schema::EventKind;

/// A single activity record.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Event {
    /// Monotonic identifier.
    pub id: i64,
    /// Unix timestamp in seconds.
    pub ts: i64,
    /// The event kind.
    pub kind: EventKind,
    /// A short human-readable subject (a query text, a URL, a title).
    pub subject: String,
    /// Structured metadata as JSON.
    pub meta: String,
}

/// Append an event to the log.
///
/// The function is deliberately tiny and infallible in spirit: if the event
/// cannot be written, the *action* still succeeded and must not be rolled
/// back. Callers therefore treat a failure as non-fatal.
pub fn append(
    conn: &Connection,
    kind: EventKind,
    subject: &str,
    meta: serde_json::Value,
) -> Result<i64> {
    let ts = now_secs();
    conn.execute(
        "INSERT INTO event(ts, kind, subject, meta) VALUES (?1, ?2, ?3, ?4)",
        rusqlite::params![ts, kind.as_str(), subject, meta.to_string()],
    )?;
    Ok(conn.last_insert_rowid())
}

/// Append an event with no metadata.
pub fn append_simple(conn: &Connection, kind: EventKind, subject: &str) -> Result<i64> {
    append(conn, kind, subject, json!({}))
}

/// The current Unix timestamp in seconds.
pub fn now_secs() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

/// The window a dashboard view covers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Period {
    /// Today only.
    Daily,
    /// The last 7 days, rolling.
    Weekly,
    /// The last 30 days, rolling.
    Monthly,
    /// Everything.
    All,
}

impl Period {
    /// The label shown in the UI.
    pub fn as_str(&self) -> &'static str {
        match self {
            Period::Daily => "daily",
            Period::Weekly => "weekly",
            Period::Monthly => "monthly",
            Period::All => "all",
        }
    }

    /// The number of seconds the window covers, or `None` for `All`.
    ///
    /// The windows are **rolling**, not calendar-bounded: `weekly` is the
    /// last 7 days, not the current calendar week. A personal-activity view
    /// is about recency, and calendar boundaries produce near-empty charts.
    pub fn window_secs(&self) -> Option<i64> {
        match self {
            Period::Daily => Some(86_400),
            Period::Weekly => Some(7 * 86_400),
            Period::Monthly => Some(30 * 86_400),
            Period::All => None,
        }
    }

    /// The Unix timestamp at which the window starts.
    pub fn start(&self) -> Option<i64> {
        self.window_secs().map(|w| now_secs() - w)
    }
}

/// One bucket of the timeline chart.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Bucket {    /// The start of the bucket, as a Unix timestamp.
    pub start: i64,
    /// How many events fall into the bucket.
    pub count: i64,
}

/// One row of the source-mix chart.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SourceCount {
    /// The `kind` or `source` value.
    pub label: String,
    /// How many rows carry that value.
    pub count: i64,
}

/// One cell of the calendar heat map.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DayCount {
    /// The day, as a Unix timestamp at midnight UTC.
    pub day: i64,
    /// How many events happened that day.
    pub count: i64,
}

/// The weekday of a heat-map cell, with **Monday** as the first.
///
/// The order is fixed and explicit rather than derived from the platform's
/// locale, so a heat map laid out on one machine is laid out identically on
/// every other one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Weekday {
    /// Monday.
    Mon,
    /// Tuesday.
    Tue,
    /// Wednesday.
    Wed,
    /// Thursday.
    Thu,
    /// Friday.
    Fri,
    /// Saturday.
    Sat,
    /// Sunday.
    Sun,
}

impl Weekday {
    /// The number of days from Monday, 0..=6.
    pub fn index(&self) -> usize {
        match self {
            Weekday::Mon => 0,
            Weekday::Tue => 1,
            Weekday::Wed => 2,
            Weekday::Thu => 3,
            Weekday::Fri => 4,
            Weekday::Sat => 5,
            Weekday::Sun => 6,
        }
    }

    /// The short label shown in the heat map header.
    pub fn short_label(&self) -> &'static str {
        match self {
            Weekday::Mon => "Mon",
            Weekday::Tue => "Tue",
            Weekday::Wed => "Wed",
            Weekday::Thu => "Thu",
            Weekday::Fri => "Fri",
            Weekday::Sat => "Sat",
            Weekday::Sun => "Sun",
        }
    }

    /// The weekday of a Unix timestamp, in **UTC**.
    ///
    /// The calculation is done on the UTC calendar on purpose. A local-time
    /// weekday would put an event at 23:30 local time on a different weekday
    /// than the same event seen from another machine, and a heat map whose
    /// cells move when the user travels is a heat map that lies.
    pub fn of(ts: i64) -> Weekday {
        use chrono::{DateTime, Datelike, TimeZone, Utc};
        let dt: DateTime<Utc> = Utc
            .timestamp_opt(ts, 0)
            .single()
            .unwrap_or_else(|| Utc.timestamp_opt(0, 0).unwrap());
        match dt.weekday().num_days_from_monday() {
            0 => Weekday::Mon,
            1 => Weekday::Tue,
            2 => Weekday::Wed,
            3 => Weekday::Thu,
            4 => Weekday::Fri,
            5 => Weekday::Sat,
            _ => Weekday::Sun,
        }
    }
}

/// The hour of a day, in **UTC**, 0..=23.
pub fn utc_hour(ts: i64) -> usize {
    use chrono::{DateTime, TimeZone, Timelike, Utc};
    let dt: DateTime<Utc> = Utc
        .timestamp_opt(ts, 0)
        .single()
        .unwrap_or_else(|| Utc.timestamp_opt(0, 0).unwrap());
    dt.hour() as usize
}

/// The hour of a day, in **UTC**, as a zero-padded `HH` string.
pub fn utc_hour_label(ts: i64) -> String {
    format!("{:02}", utc_hour(ts))
}

/// One cell of the hourly × weekday heat map.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HourWeekdayCell {
    /// The weekday of the cell.
    pub weekday: Weekday,
    /// The hour of the cell, in UTC, 0..=23.
    pub hour: usize,
    /// How many events fall into the cell.
    pub count: i64,
}

/// The hourly × weekday heat map.
///
/// The array is a **dense** 7 × 24 grid: every cell is present, including the
/// empty ones. A sparse representation would make "no activity at 03:00 on
/// Tuesday" indistinguishable from "not measured", and a heat map that has
/// to guess is a heat map that lies.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HourWeekdayHeatmap {
    /// The 168 cells, indexed by `weekday * 24 + hour`.
    pub cells: Vec<HourWeekdayCell>,
    /// The largest cell count, for scaling the colour.
    pub max: i64,
}

impl HourWeekdayHeatmap {
    /// Build the grid from the events in a period.
    pub fn build(conn: &Connection, period: Period) -> Result<HourWeekdayHeatmap> {
        let mut stmt = conn.prepare("SELECT ts FROM event WHERE ts >= ?1 ORDER BY ts")?;
        let timestamps = stmt
            .query_map([period.start().unwrap_or(0)], |r| r.get::<_, i64>(0))?
            .collect::<std::result::Result<Vec<_>, _>>()?;

        let mut counts = vec![0i64; 7 * 24];
        for ts in timestamps {
            let idx = Weekday::of(ts).index() * 24 + utc_hour(ts);
            counts[idx] += 1;
        }

        let cells = (0..7)
            .flat_map(|w| {
                let counts = &counts;
                (0..24).map(move |h| {
                    let weekday = match w {
                        0 => Weekday::Mon,
                        1 => Weekday::Tue,
                        2 => Weekday::Wed,
                        3 => Weekday::Thu,
                        4 => Weekday::Fri,
                        5 => Weekday::Sat,
                        _ => Weekday::Sun,
                    };
                    HourWeekdayCell {
                        weekday,
                        hour: h,
                        count: counts[w * 24 + h],
                    }
                })
            })
            .collect();

        let max = counts.iter().copied().max().unwrap_or(0);
        Ok(HourWeekdayHeatmap { cells, max })
    }

    /// The count of a single cell.
    pub fn count_at(&self, weekday: Weekday, hour: usize) -> i64 {
        self.cells
            .get(weekday.index() * 24 + hour)
            .map(|c| c.count)
            .unwrap_or(0)
    }

    /// The grid as a flat array of counts, row-major by weekday then hour.
    pub fn as_counts(&self) -> Vec<i64> {
        self.cells.iter().map(|c| c.count).collect()
    }
}

/// The state of a *day* in the engine-date heat map.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum DayState {
    /// The engine reported no date for this day.
    ///
    /// This is **not** the same as a day with zero activity: "the engine did
    /// not say when the page was published" is a *missing measurement*, and
    /// a chart that renders it as a zero claims the page was published on
    /// the epoch. The two are kept apart on purpose.
    Unknown,
    /// The engine reported a date, and the day had no activity.
    Zero,
    /// The engine reported a date, and the day had this much activity.
    Counted(i64),
}

/// One cell of the engine-date heat map.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EngineDateCell {
    /// The day, as a Unix timestamp at midnight UTC.
    pub day: i64,
    /// The state of the day.
    pub state: DayState,
}

/// The engine-date heat map.
///
/// This is the heat map of *when the pages were published*, as opposed to
/// when Ultron captured them. The two can be very different: a page written
/// in 2019 is captured today.
///
/// The map keeps three states apart:
///
/// * **Counted** — the engine told us the date and there was activity.
/// * **Zero** — the engine told us the date and there was no activity.
/// * **Unknown** — the engine never told us the date.
///
/// Merging `Unknown` into `Zero` would silently claim that every undated
/// page was published on 1 January 1970.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EngineDateHeatmap {
    /// The cells, ordered by day.
    pub cells: Vec<EngineDateCell>,
    /// The largest counted cell, for scaling the colour.
    pub max: i64,
    /// How many cells are in the `Unknown` state.
    pub unknown: usize,
}

impl EngineDateHeatmap {
    /// Build the map from the corpus.
    ///
    /// A unit counts towards the day its engine reported (`origin_at`), and
    /// towards the day it was captured (`created_at`) when the engine
    /// reported nothing. The `origin_at` column is nullable precisely so
    /// that "we do not know" stays distinguishable from "it was published
    /// then".
    pub fn build(conn: &Connection, period: Period) -> Result<EngineDateHeatmap> {
        let start = period.start().unwrap_or(0);
        let mut stmt = conn.prepare(
            "SELECT created_at, origin_at FROM unit WHERE created_at >= ?1 ORDER BY created_at",
        )?;
        let rows = stmt
            .query_map([start], |r| {
                Ok((r.get::<_, i64>(0)?, r.get::<_, Option<i64>>(1)?))
            })?
            .collect::<std::result::Result<Vec<_>, _>>()?;

        // A day can be reached twice: once through a reported publication
        // date and once through a capture date.
        let mut counted: std::collections::BTreeMap<i64, i64> =
            std::collections::BTreeMap::new();
        let mut unknown_days: std::collections::BTreeSet<i64> =
            std::collections::BTreeSet::new();

        for (created_at, origin_at) in rows {
            match origin_at {
                Some(origin) => {
                    *counted.entry(Granularity::Day.bucket_start(origin)).or_insert(0) += 1;
                }
                None => {
                    // The publication date is unknown. The day itself is
                    // known — the capture happened — but whether the page
                    // was written that day is not. The day is therefore
                    // *unknown*, not *zero*.
                    unknown_days.insert(Granularity::Day.bucket_start(created_at));
                }
            }
        }

        let mut cells = Vec::new();
        let mut max = 0i64;
        let mut unknown = 0usize;

        let mut days: std::collections::BTreeSet<i64> = counted.keys().copied().collect();
        days.extend(unknown_days.iter().copied());

        for day in days {
            let count = counted.get(&day).copied().unwrap_or(0);
            if count > 0 {
                max = max.max(count);
                cells.push(EngineDateCell {
                    day,
                    state: DayState::Counted(count),
                });
            } else if unknown_days.contains(&day) {
                unknown += 1;
                cells.push(EngineDateCell {
                    day,
                    state: DayState::Unknown,
                });
            } else {
                cells.push(EngineDateCell {
                    day,
                    state: DayState::Zero,
                });
            }
        }

        Ok(EngineDateHeatmap {
            cells,
            max,
            unknown,
        })
    }

    /// The number of days in each state.
    pub fn state_counts(&self) -> (usize, usize, usize) {
        let mut unknown = 0;
        let mut zero = 0;
        let mut counted = 0;
        for cell in &self.cells {
            match cell.state {
                DayState::Unknown => unknown += 1,
                DayState::Zero => zero += 1,
                DayState::Counted(_) => counted += 1,
            }
        }
        (unknown, zero, counted)
    }
}

/// The label of the time zone every heat map is computed in.
///
/// The heat maps are computed in **UTC**, and this constant says so out
/// loud, so a consumer of the JSON export never has to guess whether the
/// grid is local or UTC.
pub const HEATMAP_TIMEZONE: &str = "UTC";

/// How the timeline is bucketed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Granularity {
    /// One bucket per hour.
    Hour,
    /// One bucket per day.
    Day,
    /// One bucket per week (weeks start on Monday).
    Week,
    /// One bucket per month.
    Month,
}

impl Granularity {
    /// The label of the granularity, as shown in the UI.
    pub fn as_str(&self) -> &'static str {
        match self {
            Granularity::Hour => "hour",
            Granularity::Day => "day",
            Granularity::Week => "week",
            Granularity::Month => "month",
        }
    }

    /// The start of the bucket a timestamp belongs to.
    ///
    /// The bucketing is done in Rust with `chrono` rather than in SQL
    /// because SQLite's `strftime` modifiers are error-prone: the modifier
    /// must come *after* `'unixepoch'`, and `CAST(strftime('%Y-%m-%d', …) AS
    /// INTEGER)` does not produce a date at all — it produces `20261130`,
    /// which is a number that looks like a date but is not one.
    ///
    /// All buckets are computed in **UTC**, so the calendar heat map lays the
    /// days out on a stable grid regardless of the machine's time zone.
    pub fn bucket_start(&self, ts: i64) -> i64 {
        use chrono::{DateTime, Datelike, TimeZone, Timelike, Utc};
        let dt: DateTime<Utc> = Utc
            .timestamp_opt(ts, 0)
            .single()
            .unwrap_or_else(|| Utc.timestamp_opt(0, 0).unwrap());
        let truncated = match self {
            Granularity::Hour => dt
                .with_minute(0)
                .and_then(|d| d.with_second(0))
                .unwrap_or(dt),
            Granularity::Day => dt
                .with_hour(0)
                .and_then(|d| d.with_minute(0))
                .and_then(|d| d.with_second(0))
                .unwrap_or(dt),
            // Weeks start on Monday: shift back by the weekday offset.
            Granularity::Week => {
                let offset = (dt.weekday().num_days_from_monday()) as i64;
                let midnight = dt
                    .with_hour(0)
                    .and_then(|d| d.with_minute(0))
                    .and_then(|d| d.with_second(0))
                    .unwrap_or(dt);
                midnight - chrono::Duration::days(offset)
            }
            Granularity::Month => dt
                .with_day(1)
                .and_then(|d| d.with_hour(0))
                .and_then(|d| d.with_minute(0))
                .and_then(|d| d.with_second(0))
                .unwrap_or(dt),
        };
        truncated.timestamp()
    }
}

/// Count the events in the given period.
pub fn count_events(conn: &Connection, period: Period) -> Result<i64> {
    let count = match period.start() {
        Some(start) => conn.query_row(
            "SELECT count(*) FROM event WHERE ts >= ?1",
            [start],
            |r| r.get(0),
        )?,
        None => conn.query_row("SELECT count(*) FROM event", [], |r| r.get(0))?,
    };
    Ok(count)
}

/// Bucket the events in the given period for the timeline chart.
///
/// The bucket start is computed in Rust (see [`Granularity::bucket_start`])
/// because SQLite's date modifiers cannot express a week boundary and the
/// `CAST(... AS INTEGER)` of a formatted date is not a timestamp.
pub fn timeline(conn: &Connection, period: Period, granularity: Granularity) -> Result<Vec<Bucket>> {
    let start = period.start().unwrap_or(0);
    let mut stmt = conn.prepare("SELECT ts FROM event WHERE ts >= ?1 ORDER BY ts")?;
    let timestamps = stmt
        .query_map([start], |r| r.get::<_, i64>(0))?
        .collect::<std::result::Result<Vec<_>, _>>()?;

    // Bucket in a BTreeMap so the result is ordered by time.
    let mut counts: std::collections::BTreeMap<i64, i64> = std::collections::BTreeMap::new();
    for ts in timestamps {
        *counts.entry(granularity.bucket_start(ts)).or_insert(0) += 1;
    }
    Ok(counts
        .into_iter()
        .map(|(start, count)| Bucket { start, count })
        .collect())
}

/// Count the corpus units per `kind` in the given period.
///
/// The period is applied to `unit.created_at`, so the mix reflects what was
/// *collected* in the window.
pub fn source_mix(conn: &Connection, period: Period) -> Result<Vec<SourceCount>> {
    let mut stmt = conn.prepare(
        "SELECT kind, count(*) FROM unit WHERE created_at >= ?1 GROUP BY kind ORDER BY count(*) DESC",
    )?;
    let rows = stmt
        .query_map([period.start().unwrap_or(0)], |r| {
            Ok(SourceCount {
                label: r.get(0)?,
                count: r.get(1)?,
            })
        })?
        .collect::<std::result::Result<Vec<_>, _>>()?;
    Ok(rows)
}

/// Count the corpus units per **engine** (`bing`, `wikipedia`, …).
pub fn engine_mix(conn: &Connection, period: Period) -> Result<Vec<SourceCount>> {
    let mut stmt = conn.prepare(
        "SELECT source, count(*) FROM unit WHERE created_at >= ?1 AND source <> ''
         GROUP BY source ORDER BY count(*) DESC",
    )?;
    let rows = stmt
        .query_map([period.start().unwrap_or(0)], |r| {
            Ok(SourceCount {
                label: r.get(0)?,
                count: r.get(1)?,
            })
        })?
        .collect::<std::result::Result<Vec<_>, _>>()?;
    Ok(rows)
}

/// Count the events per calendar day, for the heat map.
///
/// The day is truncated to midnight UTC so that the heat map can lay the
/// days out in a calendar grid.
pub fn daily_counts(conn: &Connection, period: Period) -> Result<Vec<DayCount>> {
    let mut stmt = conn.prepare("SELECT ts FROM event WHERE ts >= ?1 ORDER BY ts")?;
    let timestamps = stmt
        .query_map([period.start().unwrap_or(0)], |r| r.get::<_, i64>(0))?
        .collect::<std::result::Result<Vec<_>, _>>()?;

    let mut counts: std::collections::BTreeMap<i64, i64> = std::collections::BTreeMap::new();
    for ts in timestamps {
        *counts.entry(Granularity::Day.bucket_start(ts)).or_insert(0) += 1;
    }
    Ok(counts
        .into_iter()
        .map(|(day, count)| DayCount { day, count })
        .collect())
}

/// The queries the user made in the given period.
pub fn queries_in_period(conn: &Connection, period: Period) -> Result<Vec<String>> {
    let mut stmt = conn.prepare("SELECT text FROM query_log WHERE at >= ?1 ORDER BY at DESC")?;
    let rows = stmt
        .query_map([period.start().unwrap_or(0)], |r| r.get::<_, String>(0))?
        .collect::<std::result::Result<Vec<_>, _>>()?;
    Ok(rows)
}

/// The most frequent queries in the given period.
pub fn top_queries(conn: &Connection, period: Period, limit: usize) -> Result<Vec<SourceCount>> {
    let mut stmt = conn.prepare(
        "SELECT text, count(*) FROM query_log WHERE at >= ?1
         GROUP BY text ORDER BY count(*) DESC, text LIMIT ?2",
    )?;
    let rows = stmt
        .query_map(rusqlite::params![period.start().unwrap_or(0), limit as i64], |r| {
            Ok(SourceCount {
                label: r.get(0)?,
                count: r.get(1)?,
            })
        })?
        .collect::<std::result::Result<Vec<_>, _>>()?;
    Ok(rows)
}

/// The overall corpus statistics, printed by `--stats`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Stats {
    /// Total number of corpus units.
    pub units: i64,
    /// Units per kind.
    pub units_by_kind: Vec<SourceCount>,
    /// Number of recorded queries.
    pub queries: i64,
    /// Number of embedded units.
    pub embedded_units: i64,
    /// Total number of events.
    pub events: i64,
    /// Size of the database file in bytes.
    pub db_bytes: u64,
}

impl Stats {
    /// Compute the statistics from an open connection.
    pub fn collect(conn: &Connection, db_bytes: u64) -> Result<Stats> {
        let units: i64 = conn.query_row("SELECT count(*) FROM unit", [], |r| r.get(0))?;
        let queries: i64 = conn.query_row("SELECT count(*) FROM query_log", [], |r| r.get(0))?;
        let embedded: i64 =
            conn.query_row("SELECT count(DISTINCT unit_id) FROM unit_embedding", [], |r| {
                r.get(0)
            })?;
        let events: i64 = conn.query_row("SELECT count(*) FROM event", [], |r| r.get(0))?;
        Ok(Stats {
            units,
            units_by_kind: source_mix(conn, Period::All)?,
            queries,
            embedded_units: embedded,
            events,
            db_bytes,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db;

    fn seeded() -> Connection {
        let conn = db::open_in_memory().unwrap();
        for (kind, source, age_days) in [
            ("web", "bing", 1),
            ("web", "bing", 2),
            ("web", "mojeek", 3),
            ("note", "user", 1),
        ] {
            let ts = now_secs() - age_days * 86_400;
            conn.execute(
                "INSERT INTO unit(kind, title, url, body, source, created_at, content_hash)
                 VALUES (?1, 't', 'u', 'b', ?2, ?3, ?4)",
                rusqlite::params![kind, source, ts, format!("h{age_days}{kind}{source}")],
            )
            .unwrap();
            append(&conn, EventKind::Capture, "t", json!({})).unwrap();
            conn.execute(
                "INSERT INTO event(ts, kind, subject, meta) VALUES (?1, 'capture', 't', '{}')",
                [ts],
            )
            .unwrap();
        }
        conn
    }

    #[test]
    fn append_stores_a_row() {
        let conn = db::open_in_memory().unwrap();
        let id = append(&conn, EventKind::Search, "rust borrow checker", json!({"n": 3})).unwrap();
        assert!(id > 0);
        let (kind, subject) = conn
            .query_row("SELECT kind, subject FROM event WHERE id = ?1", [id], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
            })
            .unwrap();
        assert_eq!(EventKind::parse_kind(&kind), EventKind::Search);
        assert_eq!(subject, "rust borrow checker");
    }

    #[test]
    fn periods_have_rolling_windows() {
        assert_eq!(Period::Daily.window_secs(), Some(86_400));
        assert_eq!(Period::Weekly.window_secs(), Some(7 * 86_400));
        assert_eq!(Period::Monthly.window_secs(), Some(30 * 86_400));
        assert_eq!(Period::All.window_secs(), None);
        assert!(Period::All.start().is_none());
    }

    #[test]
    fn count_events_respects_the_period() {
        let conn = seeded();
        let all = count_events(&conn, Period::All).unwrap();
        assert!(all >= 4);
        let daily = count_events(&conn, Period::Daily).unwrap();
        assert!(daily < all, "the daily window must be narrower than all-time");
    }

    #[test]
    fn source_mix_counts_by_kind() {
        let conn = seeded();
        let mix = source_mix(&conn, Period::All).unwrap();
        let web = mix.iter().find(|s| s.label == "web").unwrap();
        let note = mix.iter().find(|s| s.label == "note").unwrap();
        assert_eq!(web.count, 3);
        assert_eq!(note.count, 1);
    }

    #[test]
    fn engine_mix_counts_by_source() {
        let conn = seeded();
        let mix = engine_mix(&conn, Period::All).unwrap();
        assert_eq!(mix.iter().find(|s| s.label == "bing").unwrap().count, 2);
        assert_eq!(mix.iter().find(|s| s.label == "mojeek").unwrap().count, 1);
        assert!(mix.iter().all(|s| s.label != "user" || s.count == 1));
    }

    #[test]
    fn daily_counts_truncate_to_midnight() {
        let conn = seeded();
        let days = daily_counts(&conn, Period::All).unwrap();
        assert!(!days.is_empty());
        for d in &days {
            assert_eq!(
                d.day % 86_400,
                0,
                "the day bucket must be midnight-aligned, got {}",
                d.day
            );
        }
    }

    #[test]
    fn timeline_buckets_by_granularity() {
        let conn = seeded();
        let hourly = timeline(&conn, Period::All, Granularity::Hour).unwrap();
        let daily = timeline(&conn, Period::All, Granularity::Day).unwrap();
        let monthly = timeline(&conn, Period::All, Granularity::Month).unwrap();
        assert!(hourly.len() >= daily.len());
        assert!(daily.len() >= monthly.len());
        assert!(monthly.len() >= 1);
    }

    #[test]
    fn top_queries_ranks_by_frequency() {
        let conn = db::open_in_memory().unwrap();
        for _ in 0..3 {
            conn.execute(
                "INSERT INTO query_log(text, at, mode) VALUES ('rust', ?1, 'web')",
                [now_secs()],
            )
            .unwrap();
        }
        conn.execute(
            "INSERT INTO query_log(text, at, mode) VALUES ('python', ?1, 'web')",
            [now_secs()],
        )
        .unwrap();
        let top = top_queries(&conn, Period::All, 5).unwrap();
        assert_eq!(top[0].label, "rust");
        assert_eq!(top[0].count, 3);
    }

    #[test]
    fn stats_summarise_the_database() {
        let conn = seeded();
        let stats = Stats::collect(&conn, 1234).unwrap();
        assert_eq!(stats.units, 4);
        assert_eq!(stats.db_bytes, 1234);
        assert!(stats.events >= 4);
    }

    // --- The heat maps ----------------------------------------------------
    //
    // The heat maps are the part of the dashboard that is easiest to get
    // subtly wrong, and a subtly wrong heat map is worse than no heat map:
    // it looks like data.

    /// A timestamp at a given UTC hour on a given UTC weekday.
    ///
    /// 2024-01-01 was a Monday, so the weekday of an offset from that day
    /// is known without consulting a calendar.
    fn ts_at(weekday: usize, hour: i64) -> i64 {
        // 2024-01-01T00:00:00Z == 1704067200
        1_704_067_200 + (weekday as i64) * 86_400 + hour * 3_600
    }

    #[test]
    fn the_weekday_is_computed_in_utc() {
        // 2024-01-01 is a Monday.
        assert_eq!(Weekday::of(ts_at(0, 0)), Weekday::Mon);
        assert_eq!(Weekday::of(ts_at(1, 0)), Weekday::Tue);
        assert_eq!(Weekday::of(ts_at(5, 0)), Weekday::Sat);
        assert_eq!(Weekday::of(ts_at(6, 0)), Weekday::Sun);
        // A Sunday at 23:00 UTC is still a Sunday, even though in many
        // local zones it is already Monday.
        assert_eq!(Weekday::of(ts_at(6, 23)), Weekday::Sun);
    }

    #[test]
    fn the_hour_is_computed_in_utc() {
        assert_eq!(utc_hour(ts_at(0, 0)), 0);
        assert_eq!(utc_hour(ts_at(0, 13)), 13);
        assert_eq!(utc_hour(ts_at(0, 23)), 23);
        assert_eq!(utc_hour_label(ts_at(0, 7)), "07");
    }

    #[test]
    fn the_hour_weekday_heatmap_is_a_dense_grid() {
        let conn = db::open_in_memory().unwrap();
        conn.execute(
            "INSERT INTO event(ts, kind, subject, meta) VALUES (?1, 'search', 'q', '{}')",
            [ts_at(0, 9)],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO event(ts, kind, subject, meta) VALUES (?1, 'search', 'q', '{}')",
            [ts_at(0, 9)],
        )
        .unwrap();

        let map = HourWeekdayHeatmap::build(&conn, Period::All).unwrap();

        // 7 weekdays x 24 hours, always.
        assert_eq!(map.cells.len(), 168);
        assert_eq!(map.as_counts().len(), 168);

        // The two events landed on Monday 09:00.
        assert_eq!(map.count_at(Weekday::Mon, 9), 2);
        assert_eq!(map.count_at(Weekday::Mon, 10), 0);
        assert_eq!(map.count_at(Weekday::Tue, 9), 0);
        assert_eq!(map.max, 2);
    }

    #[test]
    fn the_hour_weekday_heatmap_is_empty_but_still_dense() {
        let conn = db::open_in_memory().unwrap();
        let map = HourWeekdayHeatmap::build(&conn, Period::All).unwrap();
        assert_eq!(map.cells.len(), 168);
        assert!(map.cells.iter().all(|c| c.count == 0));
        assert_eq!(map.max, 0);
    }

    #[test]
    fn the_engine_date_heatmap_separates_unknown_from_zero() {
        let conn = db::open_in_memory().unwrap();
        let base = ts_at(0, 12);

        // One unit whose engine date is known.
        conn.execute(
            "INSERT INTO unit(kind, title, url, body, source, created_at, origin_at, content_hash)
             VALUES ('web', 't', 'u', 'b', 'bing', ?1, ?2, 'h1')",
            rusqlite::params![base, ts_at(3, 0)],
        )
        .unwrap();
        // One unit whose engine date is unknown.
        conn.execute(
            "INSERT INTO unit(kind, title, url, body, source, created_at, origin_at, content_hash)
             VALUES ('web', 't', 'u', 'b', 'bing', ?1, NULL, 'h2')",
            [base + 86_400],
        )
        .unwrap();

        let map = EngineDateHeatmap::build(&conn, Period::All).unwrap();

        let counted: Vec<_> = map
            .cells
            .iter()
            .filter(|c| matches!(c.state, DayState::Counted(_)))
            .collect();
        let unknown: Vec<_> = map
            .cells
            .iter()
            .filter(|c| c.state == DayState::Unknown)
            .collect();

        assert_eq!(counted.len(), 1, "the dated unit must be counted");
        assert_eq!(counted[0].day, ts_at(3, 0), "it lands on its origin day");
        assert_eq!(counted[0].state, DayState::Counted(1));

        assert_eq!(unknown.len(), 1, "the undated unit must be unknown");
        assert_eq!(unknown[0].day, ts_at(1, 0), "it lands on its capture day");
        assert_eq!(unknown[0].state, DayState::Unknown);

        // The two states are counted separately.
        let (u, z, c) = map.state_counts();
        assert_eq!((u, z, c), (1, 0, 1));
    }

    #[test]
    fn the_engine_date_heatmap_reports_the_maximum() {
        let conn = db::open_in_memory().unwrap();
        let base = ts_at(0, 12);
        for i in 0..3 {
            conn.execute(
                "INSERT INTO unit(kind, title, url, body, source, created_at, origin_at, content_hash)
                 VALUES ('web', 't', 'u', 'b', 'bing', ?1, ?2, ?3)",
                rusqlite::params![base + i, ts_at(2, 0), format!("h{i}")],
            )
            .unwrap();
        }
        let map = EngineDateHeatmap::build(&conn, Period::All).unwrap();
        assert_eq!(map.max, 3);
        assert_eq!(map.state_counts().2, 1);
    }
}
