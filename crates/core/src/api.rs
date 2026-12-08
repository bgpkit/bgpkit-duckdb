//! HTTP client for the BGPKIT API file listing.
//!
//! Only one route is used: `GET /v4/mrt/files`, which lists MRT files for a
//! collector, project, data type and time window. The API has no element-level
//! search route, so `bgpkit_search` fetches files through this listing and
//! filters elements locally.
//!
//! Requests are sequential: one page at a time, at most one retry per page, and
//! every failure names the URL it failed on. The client knows nothing about
//! DuckDB vectors; it returns plain rows so the table functions stay thin.

use std::time::Duration;

use duckdb_neo::{Result, error::Error};
use serde_json::{Map, Value};

/// Base URL used when the caller does not pass `api_url`.
pub const DEFAULT_API_URL: &str = "https://api.bgpkit.com";

/// Rows requested per listing call. The API caps `page_size` at 1000.
pub const PAGE_SIZE: u64 = 1000;

/// `bgpkit-duckdb/<version>`, the same version `bgpkit_version()` prints.
const USER_AGENT: &str = concat!("bgpkit-duckdb/", env!("CARGO_PKG_VERSION"));

/// A 1000-row page is roughly 300 kB of JSON; this ceiling only exists so a
/// misdirected `api_url` cannot stream an unbounded body into memory.
const BODY_LIMIT: u64 = 32 * 1024 * 1024;

/// How much of an error response body is quoted back in the message.
const ERROR_BODY_LIMIT: u64 = 4096;

const TIMEOUT: Duration = Duration::from_secs(30);

/// The listing filters. `since` and `until` are microseconds since the Unix
/// epoch, UTC, matching how the extension stores TIMESTAMP values.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileQuery {
    pub collector: Option<String>,
    pub project: Option<String>,
    pub data_type: Option<String>,
    pub since: i64,
    pub until: i64,
}

impl FileQuery {
    /// The window as it is sent to the API and shown in error messages.
    pub fn window(&self) -> String {
        format!(
            "{} to {}",
            message_time(self.since),
            message_time(self.until)
        )
    }

    /// The non-time filters, for error messages that must say what was asked.
    pub fn filters(&self) -> String {
        let mut parts = Vec::new();
        if let Some(collector) = &self.collector {
            parts.push(format!("collector {collector}"));
        }
        if let Some(project) = &self.project {
            parts.push(format!("project {project}"));
        }
        if let Some(data_type) = &self.data_type {
            parts.push(format!("data_type {data_type}"));
        }
        if parts.is_empty() {
            "all collectors".to_string()
        } else {
            parts.join(", ")
        }
    }
}

/// One row of `/v4/mrt/files`. `ts_start`, `ts_end` and `first_seen` are
/// optional because a RIB file that has not been measured yet can lack them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileRow {
    /// NULL for files the catalogue has not indexed yet: RouteViews RIB rows can
    /// arrive with a null id, and refusing the whole page for that would make every
    /// RIB search fail.
    pub file_id: Option<i64>,
    pub collector: String,
    pub project: String,
    pub data_type: String,
    pub ts_start: Option<i64>,
    pub ts_end: Option<i64>,
    pub first_seen: Option<i64>,
    pub url: String,
    pub rough_size: Option<i64>,
    pub exact_size: Option<i64>,
}

/// One page of the listing, with the server's own accounting. The page size is
/// read back from the response because a server may cap it below `PAGE_SIZE`;
/// pagination must follow the number the server reports, not the number asked
/// for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Page {
    pub rows: Vec<FileRow>,
    pub total: u64,
    pub page: u64,
    pub page_size: u64,
}

/// A listing client bound to one base URL.
pub struct Client {
    agent: ureq::Agent,
    base: String,
}

impl Client {
    pub fn new(base: &str) -> Result<Self> {
        let base = base.trim().trim_end_matches('/').to_string();
        if base.is_empty() {
            return Err(Error::invalid_input("bgpkit: api_url must not be empty"));
        }
        if !base.starts_with("http://") && !base.starts_with("https://") {
            return Err(Error::invalid_input(format!(
                "bgpkit: api_url must start with http:// or https://, got {base}"
            )));
        }
        let agent: ureq::Agent = ureq::Agent::config_builder()
            // Status codes are inspected by hand so the error can name the URL
            // and quote the body; ureq's own StatusCode error does not.
            .http_status_as_error(false)
            .timeout_global(Some(TIMEOUT))
            .user_agent(USER_AGENT)
            .build()
            .into();
        Ok(Self { agent, base })
    }

    fn listing_url(&self) -> String {
        format!("{}/v4/mrt/files", self.base)
    }

    /// Fetch one page. One retry, and only for failures a retry can fix: a
    /// transport error, HTTP 429, or a 5xx. A 4xx is reported immediately.
    pub fn fetch_page(&self, query: &FileQuery, page: u64) -> Result<Page> {
        let url = self.listing_url();
        let mut failure = String::new();
        for attempt in 0..2 {
            let mut request = self
                .agent
                .get(&url)
                .query("page", page.to_string())
                .query("page_size", PAGE_SIZE.to_string())
                .query("since", api_time(query.since))
                .query("until", api_time(query.until));
            if let Some(collector) = &query.collector {
                request = request.query("collector", collector.clone());
            }
            if let Some(project) = &query.project {
                request = request.query("project", project.clone());
            }
            if let Some(data_type) = &query.data_type {
                request = request.query("data_type", data_type.clone());
            }

            match request.call() {
                Ok(mut response) => {
                    let status = response.status();
                    if status == 200 {
                        let body = match response
                            .body_mut()
                            .with_config()
                            .limit(BODY_LIMIT)
                            .read_to_string()
                        {
                            Ok(body) => body,
                            Err(error) => {
                                failure =
                                    format!("{url} (page {page}): unreadable response: {error}");
                                continue;
                            }
                        };
                        let parsed = parse_page(&body, page, &url)?;
                        // A server that does not echo the page it was asked for
                        // would make pagination either loop or duplicate rows.
                        if parsed.page != page {
                            return Err(Error::api_error(format!(
                                "{url} (page {page}): the response reports page {}",
                                parsed.page
                            )));
                        }
                        return Ok(parsed);
                    }
                    let detail = response
                        .body_mut()
                        .with_config()
                        .limit(ERROR_BODY_LIMIT)
                        .read_to_string()
                        .unwrap_or_default();
                    failure = format!(
                        "{url} (page {page}) returned HTTP {status}: {}",
                        detail.trim()
                    );
                    let code = status.as_u16();
                    let retryable = code == 429 || code >= 500;
                    if !retryable {
                        break;
                    }
                }
                Err(error) => {
                    failure = format!("{url} (page {page}) failed: {error}");
                }
            }
            if attempt == 1 {
                break;
            }
        }
        Err(Error::api_error(format!("bgpkit: {failure}")))
    }

    /// Fetch page 1 and return it unchanged. A caller that has a row cap reads
    /// the total from this page and can refuse before any further request.
    pub fn first_page(&self, query: &FileQuery) -> Result<Page> {
        self.fetch_page(query, 1)
    }

    /// Page through the whole listing and return every row with the total the
    /// API reported on the first page, continuing from an already fetched first
    /// page. Split this way so a capped caller costs one request when it is
    /// going to refuse anyway.
    pub fn collect_from(&self, query: &FileQuery, first: Page) -> Result<(Vec<FileRow>, u64)> {
        let total = first.total;
        let page_size = first.page_size;
        if page_size == 0 {
            return Err(Error::api_error(format!(
                "bgpkit: {} (page 1) reported page_size 0; cannot paginate the file listing",
                self.listing_url()
            )));
        }
        let mut page = first.page;
        let mut rows: Vec<FileRow> = Vec::new();
        rows.extend(first.rows);
        while has_more_page(page, page_size, rows.len() as u64, total) {
            page += 1;
            let response = self.fetch_page(query, page)?;
            let fetched = response.rows.len() as u64;
            rows.extend(response.rows);
            if fetched == 0 {
                break;
            }
        }
        if (rows.len() as u64) < total {
            return Err(Error::api_error(format!(
                "bgpkit: {} returned {} of {} files for {}; refusing to search a partial listing",
                self.listing_url(),
                rows.len(),
                total,
                query.window()
            )));
        }
        Ok((rows, total))
    }
}

/// Continue paging while the server's own page size has not yet covered its
/// total. Kept as a function so the arithmetic is unit tested.
pub fn has_more_page(page: u64, page_size: u64, fetched: u64, total: u64) -> bool {
    if page_size == 0 {
        return false;
    }
    page.saturating_mul(page_size) < total && fetched < total
}

/// Parse a `/v4/mrt/files` response body.
pub fn parse_page(body: &str, requested_page: u64, url: &str) -> Result<Page> {
    let value: Value = serde_json::from_str(body).map_err(|error| {
        Error::api_error(format!(
            "bgpkit: {url} (page {requested_page}): response is not JSON: {error}"
        ))
    })?;
    let object = value.as_object().ok_or_else(|| {
        Error::api_error(format!(
            "bgpkit: {url} (page {requested_page}): response is not a JSON object"
        ))
    })?;

    let total = u64_field(object, "total", url)?;
    let page = u64_field(object, "page", url)?;
    let page_size = u64_field(object, "page_size", url)?;

    let data = object.get("data").ok_or_else(|| missing(url, "data"))?;
    let entries = data
        .as_array()
        .ok_or_else(|| Error::api_error(format!("bgpkit: {url}: field data is not an array")))?;

    let mut rows = Vec::with_capacity(entries.len());
    for entry in entries {
        let row = parse_row(entry, url).map_err(|error| {
            Error::api_error(format!("{error}; response begins: {}", excerpt(body)))
        })?;
        rows.push(row);
    }

    Ok(Page {
        rows,
        total,
        page,
        page_size,
    })
}

fn parse_row(entry: &Value, url: &str) -> Result<FileRow> {
    let row = entry.as_object().ok_or_else(|| {
        Error::api_error(format!("bgpkit: {url}: an entry of data is not an object"))
    })?;
    Ok(FileRow {
        file_id: optional_i64_field(row, "file_id", url)?,
        collector: string_field(row, "collector", url)?,
        project: string_field(row, "project", url)?,
        data_type: string_field(row, "data_type", url)?,
        ts_start: timestamp_field(row, "ts_start", url)?,
        ts_end: timestamp_field(row, "ts_end", url)?,
        first_seen: timestamp_field(row, "first_seen", url)?,
        url: string_field(row, "url", url)?,
        rough_size: optional_i64_field(row, "rough_size", url)?,
        exact_size: optional_i64_field(row, "exact_size", url)?,
    })
}

/// The first characters of a response, quoted in an error so a schema change
/// on the API side can be diagnosed from the message alone.
fn excerpt(body: &str) -> String {
    const LIMIT: usize = 200;
    let mut text: String = body.chars().take(LIMIT).collect();
    if body.chars().count() > LIMIT {
        text.push_str("...");
    }
    text.replace('\n', " ")
}

fn missing(url: &str, key: &str) -> Error {
    Error::api_error(format!("bgpkit: {url}: response is missing field {key}"))
}

fn string_field(object: &Map<String, Value>, key: &str, url: &str) -> Result<String> {
    match object.get(key) {
        Some(Value::String(value)) => Ok(value.clone()),
        Some(Value::Null) | None => Err(missing(url, key)),
        Some(_) => Err(Error::api_error(format!(
            "bgpkit: {url}: field {key} is not a string"
        ))),
    }
}

fn u64_field(object: &Map<String, Value>, key: &str, url: &str) -> Result<u64> {
    match object.get(key) {
        Some(Value::Number(number)) => number.as_u64().ok_or_else(|| {
            Error::api_error(format!(
                "bgpkit: {url}: field {key} is not a positive integer"
            ))
        }),
        Some(Value::Null) | None => Err(missing(url, key)),
        Some(_) => Err(Error::api_error(format!(
            "bgpkit: {url}: field {key} is not an integer"
        ))),
    }
}

fn optional_i64_field(object: &Map<String, Value>, key: &str, url: &str) -> Result<Option<i64>> {
    match object.get(key) {
        Some(Value::Null) | None => Ok(None),
        Some(Value::Number(number)) => number.as_i64().map(Some).ok_or_else(|| {
            Error::api_error(format!(
                "bgpkit: {url}: field {key} is not a 64-bit integer"
            ))
        }),
        Some(_) => Err(Error::api_error(format!(
            "bgpkit: {url}: field {key} is not an integer"
        ))),
    }
}

/// API timestamps are zone-less UTC (`2026-12-07T00:55:00`). RFC 3339 input is
/// accepted too, so a mirror that appends `Z` or an offset still parses.
fn timestamp_field(object: &Map<String, Value>, key: &str, url: &str) -> Result<Option<i64>> {
    match object.get(key) {
        Some(Value::Null) | None => Ok(None),
        Some(Value::String(text)) => parse_timestamp(text).map(Some).ok_or_else(|| {
            Error::api_error(format!(
                "bgpkit: {url}: field {key} is not an ISO-8601 timestamp: {text}"
            ))
        }),
        Some(_) => Err(Error::api_error(format!(
            "bgpkit: {url}: field {key} is not a timestamp"
        ))),
    }
}

/// Parse an ISO-8601 timestamp into microseconds since the Unix epoch. A value
/// without an offset is UTC, which is what the API documents.
pub fn parse_timestamp(text: &str) -> Option<i64> {
    let text = text.trim();
    if let Ok(value) = chrono::DateTime::parse_from_rfc3339(text) {
        return Some(value.timestamp_micros());
    }
    for format in [
        "%Y-%m-%dT%H:%M:%S%.f",
        "%Y-%m-%d %H:%M:%S%.f",
        "%Y-%m-%dT%H:%M",
        "%Y-%m-%d %H:%M",
    ] {
        if let Ok(value) = chrono::NaiveDateTime::parse_from_str(text, format) {
            return Some(value.and_utc().timestamp_micros());
        }
    }
    None
}

/// The form the API accepts for `since` and `until`: zone-less UTC.
pub fn api_time(micros: i64) -> String {
    chrono::DateTime::<chrono::Utc>::from_timestamp_micros(micros)
        .map(|value| value.format("%Y-%m-%dT%H:%M:%S").to_string())
        .unwrap_or_else(|| micros.to_string())
}

/// The form error messages use: the same instant, with an explicit `Z` so a
/// reader cannot mistake it for local time.
pub fn message_time(micros: i64) -> String {
    chrono::DateTime::<chrono::Utc>::from_timestamp_micros(micros)
        .map(|value| value.format("%Y-%m-%dT%H:%M:%SZ").to_string())
        .unwrap_or_else(|| micros.to_string())
}

/// Microseconds since the Unix epoch, UTC.
pub fn now_micros() -> i64 {
    chrono::Utc::now().timestamp_micros()
}

#[cfg(test)]
mod tests {
    use super::*;

    const PAGE: &str = r#"{
        "total": 3,
        "count": 2,
        "page": 1,
        "page_size": 2,
        "error": null,
        "data": [
            {"file_id": 11, "collector": "rrc00", "project": "ripe-ris",
             "data_type": "updates", "ts_start": "2026-12-07T00:55:00",
             "ts_end": "2026-12-07T01:00:00", "first_seen": "2026-12-07T01:06:32",
             "url": "https://example.invalid/a.gz", "rough_size": 4194304,
             "exact_size": 4361942},
            {"file_id": 12, "collector": "rrc00", "project": "ripe-ris",
             "data_type": "rib", "ts_start": "2026-12-07T00:00:00",
             "ts_end": null, "first_seen": null, "url": "https://example.invalid/b.bz2",
             "rough_size": null, "exact_size": null}
        ]
    }"#;

    #[test]
    fn parses_rows_and_server_accounting() {
        let page = parse_page(PAGE, 1, "http://test/v4/mrt/files").expect("valid page");
        assert_eq!(page.total, 3);
        assert_eq!(page.page, 1);
        assert_eq!(page.page_size, 2);
        assert_eq!(page.rows.len(), 2);
        assert_eq!(page.rows[0].file_id, Some(11));
        assert_eq!(page.rows[0].ts_start, Some(1_796_604_900_000_000));
        assert_eq!(page.rows[0].exact_size, Some(4_361_942));
        assert_eq!(page.rows[1].ts_end, None);
        assert_eq!(page.rows[1].exact_size, None);
    }

    #[test]
    fn a_null_file_id_is_not_an_error() {
        // RouteViews RIB rows can reach the catalogue before they are indexed, and the
        // page carries a null id for them. Refusing the page would fail every RIB search.
        const PAGE_WITH_NULL_ID: &str = r#"{
            "total": 1, "count": 1, "page": 1, "page_size": 1000, "error": null,
            "data": [
                {"file_id": null, "collector": "amsix.ams", "project": "route-views",
                 "data_type": "rib", "ts_start": "2026-12-08T20:00:00",
                 "ts_end": "2026-12-08T22:00:00", "first_seen": null,
                 "url": "https://example.invalid/rib.bz2", "rough_size": null,
                 "exact_size": null}
            ]
        }"#;
        let page = parse_page(PAGE_WITH_NULL_ID, 1, "http://test/v4/mrt/files")
            .expect("a null file_id must parse");
        assert_eq!(page.rows[0].file_id, None);
        assert_eq!(page.rows[0].collector, "amsix.ams");
    }

    #[test]
    fn pagination_follows_the_server_page_size() {
        // Server cap of 2 with total 3: page 1 covers 2 rows, page 2 is needed.
        assert!(has_more_page(1, 2, 2, 3));
        assert!(!has_more_page(2, 2, 3, 3));
        // A full-size page that already covers the total stops.
        assert!(!has_more_page(1, 1000, 12, 12));
        // Defensive: a zero page size never loops.
        assert!(!has_more_page(1, 0, 0, 10));
    }

    #[test]
    fn zone_less_timestamps_are_utc() {
        assert_eq!(
            parse_timestamp("2026-12-07T00:55:00"),
            Some(1_796_604_900_000_000)
        );
        assert_eq!(
            parse_timestamp("2026-12-07T00:55:00Z"),
            parse_timestamp("2026-12-07T00:55:00")
        );
        assert_eq!(
            parse_timestamp("2026-12-07 00:55:00"),
            parse_timestamp("2026-12-07T00:55:00")
        );
        assert!(parse_timestamp("yesterday").is_none());
    }

    #[test]
    fn api_time_round_trips_through_the_parser() {
        let micros = parse_timestamp("2026-12-07T00:55:00").expect("valid timestamp");
        assert_eq!(api_time(micros), "2026-12-07T00:55:00");
        assert_eq!(message_time(micros), "2026-12-07T00:55:00Z");
        assert_eq!(parse_timestamp(&api_time(micros)), Some(micros));
    }

    #[test]
    fn query_describes_its_window_and_filters() {
        let query = FileQuery {
            collector: Some("rrc00".to_string()),
            project: Some("ripe-ris".to_string()),
            data_type: Some("updates".to_string()),
            since: 0,
            until: 3_600_000_000,
        };
        assert_eq!(
            query.window(),
            "1970-01-01T00:00:00Z to 1970-01-01T01:00:00Z"
        );
        assert_eq!(
            query.filters(),
            "collector rrc00, project ripe-ris, data_type updates"
        );
    }

    #[test]
    fn a_non_json_body_names_the_url() {
        let error =
            parse_page("<html>", 2, "http://test/v4/mrt/files").expect_err("html is not a page");
        let message = error.to_string();
        assert!(message.contains("http://test/v4/mrt/files"));
        assert!(message.contains("page 2"));
    }
}
