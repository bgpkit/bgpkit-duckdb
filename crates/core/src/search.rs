//! `bgpkit_search(...)`: filter BGP elements from a window of MRT files.
//!
//! The API has no element-level search, so this function lists the files that
//! cover the window, then scans each of them with `bgpkit-parser` and keeps the
//! elements that match. Filtering happens inside the scan: only matching
//! elements are ever written to a DuckDB vector, so a narrow filter over a wide
//! window costs I/O but not memory.
//!
//! ## Parallelism
//!
//! Measured on this host: parsing a 4 MB RIS updates file takes 0.24 s; fetching
//! it takes 4-9 s. The scan is download bound, so the file, not the element, is
//! the unit of parallelism. `max_threads` is the `threads` argument and the
//! output order is [`OrderPreservation::None`], which lets DuckDB run workers
//! concurrently without a partition-data callback.
//!
//! The global state is a `Mutex` over the pending file queue plus the filter.
//! Each exec call takes one file into its own local state, parses on that
//! thread, and returns chunks until the file is exhausted, then takes the next
//! file. The queue lock is held only while popping a file or (once per worker)
//! copying the filter, never while a file is parsed or a chunk is written. One
//! parser is never shared between workers: `BgpkitParser`'s iterator is `Send`
//! but not `Sync`.

use std::collections::VecDeque;
use std::num::NonZeroUsize;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use bgpkit_parser::BgpkitParser;
use bgpkit_parser::models::{BgpElem, ElemType, NetworkPrefix};
use duckdb_neo::{
    Result,
    bind_arguments::BindArguments,
    connection::Context,
    data_chunk::DataChunk,
    error::Error,
    extension::Extension,
    signature::{
        FunctionDocumentationBuilder, FunctionParameter, FunctionParameterKind, SignatureBuilder,
    },
    table_function::{
        BindFunctionHandle, ExecColumnInfo, InitColumnData, OrderPreservation,
        TableFunctionBuilder, TableFunctionCallbacks,
    },
    types::TimestampValue,
};

use crate::CATEGORY;
use crate::api::{Client, DEFAULT_API_URL, FileQuery, FileRow};
use crate::args::{self, check_data_type, resolve_window};
use crate::elem_columns::{self, FileSource};

/// Elements per parser step are owned by the parser; this only bounds the
/// chunk that is handed to DuckDB.
type Parser = bgpkit_parser::parser::ElemIterator<Box<dyn std::io::Read + Send>>;

/// Which elements a scan keeps. Built once at bind time, copied once per
/// worker, and evaluated per element without taking any lock.
#[derive(Debug, Clone)]
pub struct Filter {
    prefix: Option<NetworkPrefix>,
    include_super: bool,
    include_sub: bool,
    origin_asn: Option<u32>,
    peer_asn: Option<u32>,
    elem_type: Option<ElemType>,
    since: f64,
    until: f64,
}

impl Filter {
    fn matches(&self, elem: &BgpElem) -> bool {
        // The window filters elements as well as files: a file can straddle
        // the edge of the window, and RIB timestamps are the dump's own time.
        if elem.timestamp < self.since || elem.timestamp > self.until {
            return false;
        }
        if let Some(elem_type) = self.elem_type
            && elem.elem_type != elem_type
        {
            return false;
        }
        if let Some(peer_asn) = self.peer_asn
            && elem.peer_asn.to_u32() != peer_asn
        {
            return false;
        }
        if let Some(origin_asn) = self.origin_asn {
            // A withdrawal carries no origin, so it cannot match an origin
            // filter even though it may match on prefix and peer.
            match &elem.origin_asns {
                Some(origins) if origins.iter().any(|asn| asn.to_u32() == origin_asn) => {}
                _ => return false,
            }
        }
        self.prefix_matches(&elem.prefix)
    }

    fn prefix_matches(&self, candidate: &NetworkPrefix) -> bool {
        let Some(query) = &self.prefix else {
            return true;
        };
        // Compare networks, not wire bytes: a prefix decoded from an MRT record
        // keeps any bits set after its length, and `10.0.15.0/20` names the same
        // network as `10.0.0.0/20`.
        let candidate = candidate.prefix.trunc();
        let query = query.prefix.trunc();
        if candidate == query {
            return true;
        }
        if self.include_sub && query.contains(&candidate) {
            return true;
        }
        if self.include_super && candidate.contains(&query) {
            return true;
        }
        false
    }
}

struct Search;

struct SearchBind {
    query: FileQuery,
    api_url: String,
    filter: Filter,
    max_files: u64,
    threads: usize,
    /// Where downloaded MRT files are cached. `None` falls back to handing the
    /// URL to the parser, which has no timeout and no reuse.
    cache: Option<PathBuf>,
    /// Optional path-preserving proxy, e.g. `https://m.bgpkit.com`.
    proxy: Option<String>,
}

/// The pending work: files not yet claimed by a worker, plus the filter the
/// workers copy at init.
struct Queue {
    pending: VecDeque<FileRow>,
    filter: Filter,
    cache: Option<PathBuf>,
    proxy: Option<String>,
}

/// One file owned by one worker.
struct ActiveFile {
    parser: Parser,
    collector: String,
    url: String,
    done: bool,
}

struct Work {
    filter: Filter,
    file: Option<ActiveFile>,
}

impl TableFunctionCallbacks for Search {
    type BindData = SearchBind;
    type GlobalState = Mutex<Queue>;
    type LocalState = Work;

    fn bind(
        &self,
        context: &Context,
        arguments: BindArguments<'_>,
        bind_handle: BindFunctionHandle<'_>,
    ) -> Result<Self::BindData> {
        let prefix = match args::text(&arguments, "prefix")? {
            Some(text) => {
                let parsed: NetworkPrefix = text.parse().map_err(|_| {
                    Error::invalid_input(format!(
                        "bgpkit_search: prefix must be CIDR text such as 203.0.113.0/24, got '{text}'"
                    ))
                })?;
                Some(parsed)
            }
            None => None,
        };
        let origin_asn = asn_arg(&arguments, "origin_asn")?;
        let peer_asn = asn_arg(&arguments, "peer_asn")?;
        let elem_type = match args::text(&arguments, "elem_type")? {
            Some(text) => Some(match text.to_ascii_uppercase().as_str() {
                "A" => ElemType::ANNOUNCE,
                "W" => ElemType::WITHDRAW,
                _ => {
                    return Err(Error::invalid_input(format!(
                        "bgpkit_search: elem_type must be 'A' or 'W', got '{text}'"
                    )));
                }
            }),
            None => None,
        };
        let collector = args::text(&arguments, "collector")?;
        let since = args::timestamp(&arguments, "since")?;
        let until = args::timestamp(&arguments, "until")?;
        let data_type =
            args::text(&arguments, "data_type")?.unwrap_or_else(|| "updates".to_string());
        let include_super = args::boolean(&arguments, "include_super")?.unwrap_or(false);
        let include_sub = args::boolean(&arguments, "include_sub")?.unwrap_or(false);
        let max_files = args::integer(&arguments, "max_files")?.unwrap_or(10_000);
        let api_url =
            args::text(&arguments, "api_url")?.unwrap_or_else(|| DEFAULT_API_URL.to_string());
        let threads = args::integer(&arguments, "threads")?.unwrap_or(8);
        let proxy = args::text(&arguments, "proxy")?.filter(|value| !value.is_empty());

        if include_super && prefix.is_none() {
            return Err(Error::invalid_input(
                "bgpkit_search: include_super needs a prefix to widen",
            ));
        }
        if include_sub && prefix.is_none() {
            return Err(Error::invalid_input(
                "bgpkit_search: include_sub needs a prefix to narrow",
            ));
        }
        if let Some(collector) = &collector
            && collector.is_empty()
        {
            return Err(Error::invalid_input(
                "bgpkit_search: collector must not be empty",
            ));
        }
        check_data_type(&data_type)?;
        let max_files = u64::try_from(max_files).map_err(|_| {
            Error::invalid_input(format!(
                "bgpkit_search: max_files must be positive, got {max_files}"
            ))
        })?;
        if max_files == 0 {
            return Err(Error::invalid_input(
                "bgpkit_search: max_files must be positive",
            ));
        }
        let threads = usize::try_from(threads)
            .ok()
            .filter(|threads| *threads > 0)
            .ok_or_else(|| {
                Error::invalid_input(format!(
                    "bgpkit_search: threads must be positive, got {threads}"
                ))
            })?;
        let (since, until) = resolve_window(since, until)?;
        Client::new(&api_url)?;

        elem_columns::declare_columns(&bind_handle, context)?;
        elem_columns::declare_source_columns(&bind_handle, context)?;
        // Rows from different files interleave; a caller that needs an order
        // asks for one with ORDER BY.
        bind_handle.set_order(OrderPreservation::None)?;

        Ok(SearchBind {
            query: FileQuery {
                collector,
                project: None,
                data_type: Some(data_type),
                since,
                until,
            },
            api_url,
            filter: Filter {
                prefix,
                include_super,
                include_sub,
                origin_asn,
                peer_asn,
                elem_type,
                since: since as f64 / 1_000_000.0,
                until: until as f64 / 1_000_000.0,
            },
            max_files,
            threads,
            cache: crate::fetch::default_cache_dir(),
            proxy,
        })
    }

    /// Lists every file in the window, then refuses to start if there are more
    /// than `max_files`. This is the pre-flight guard: the scan either covers
    /// the whole window or fails before the first MRT download, never a silent
    /// prefix of the window.
    fn init_global_state(
        &self,
        _context: &Context,
        bind_data: &Self::BindData,
        _column_data: InitColumnData<'_>,
    ) -> Result<Option<Self::GlobalState>> {
        let client = Client::new(&bind_data.api_url)?;
        // One request decides whether this scan is allowed at all. Paginating
        // the whole listing first would hammer the API for a window the guard
        // is about to reject.
        let first = client.first_page(&bind_data.query)?;
        let count = first.total.max(first.rows.len() as u64);
        if count > bind_data.max_files {
            return Err(too_many_files(count, &bind_data.query, bind_data.max_files));
        }
        let (rows, _) = client.collect_from(&bind_data.query, first)?;
        Ok(Some(Mutex::new(Queue {
            pending: rows.into(),
            filter: bind_data.filter.clone(),
            cache: bind_data.cache.clone(),
            proxy: bind_data.proxy.clone(),
        })))
    }

    fn max_threads(
        &self,
        _context: &Context,
        bind_data: &Self::BindData,
        _global_state: Option<&Self::GlobalState>,
        _column_data: InitColumnData<'_>,
    ) -> Result<Option<NonZeroUsize>> {
        Ok(NonZeroUsize::new(bind_data.threads))
    }

    fn init_local_state(
        &self,
        _context: &Context,
        bind_data: &Self::BindData,
        global_state: Option<&Self::GlobalState>,
        _column_data: InitColumnData<'_>,
    ) -> Result<Option<Self::LocalState>> {
        // One copy per worker: matching an element must not take the queue lock.
        let filter = match global_state {
            Some(queue) => queue
                .lock()
                .map_err(|_| Error::internal("bgpkit_search: queue lock poisoned"))?
                .filter
                .clone(),
            None => bind_data.filter.clone(),
        };
        Ok(Some(Work { filter, file: None }))
    }

    fn exec(
        &self,
        _context: &Context,
        _bind_data: &Self::BindData,
        local_state: Option<&mut Self::LocalState>,
        global_state: Option<&Self::GlobalState>,
        output: &mut DataChunk<'_>,
        column_info: ExecColumnInfo<'_>,
    ) -> Result<()> {
        let queue =
            global_state.ok_or_else(|| Error::internal("bgpkit_search: missing global state"))?;
        let work =
            local_state.ok_or_else(|| Error::internal("bgpkit_search: missing local state"))?;
        let (cache, proxy) = {
            let queue = queue
                .lock()
                .map_err(|_| Error::internal("bgpkit_search: queue lock poisoned"))?;
            (queue.cache.clone(), queue.proxy.clone())
        };
        let capacity = output.capacity()?;
        let mut batch: Vec<BgpElem> = Vec::with_capacity(capacity.min(2048));

        loop {
            if batch.len() >= capacity {
                break;
            }
            // A finished file is kept only long enough to label the rows it
            // produced; the next iteration replaces it.
            if work.file.as_ref().is_some_and(|file| file.done) {
                work.file = None;
            }
            if work.file.is_none() {
                let next = {
                    let mut queue = queue
                        .lock()
                        .map_err(|_| Error::internal("bgpkit_search: queue lock poisoned"))?;
                    queue.pending.pop_front()
                };
                match next {
                    Some(row) => {
                        work.file = Some(open_file(&row, cache.as_deref(), proxy.as_deref())?)
                    }
                    None => break,
                }
            }

            let file = work
                .file
                .as_mut()
                .ok_or_else(|| Error::internal("bgpkit_search: no file after opening one"))?;
            while batch.len() < capacity {
                match file.parser.next() {
                    Some(elem) => {
                        if work.filter.matches(&elem) {
                            batch.push(elem);
                        }
                    }
                    None => {
                        file.done = true;
                        break;
                    }
                }
            }
            // Stop at a file boundary when rows are in hand: a chunk has one
            // collector and one file_url, so it must not mix files.
            if file.done && !batch.is_empty() {
                break;
            }
        }

        if batch.is_empty() {
            // Leaving every vector at size 0 ends this worker; the queue is
            // empty and this worker owns no file, so no rows remain anywhere.
            return Ok(());
        }
        let file = work
            .file
            .as_ref()
            .ok_or_else(|| Error::internal("bgpkit_search: rows without a source file"))?;
        elem_columns::write_batch(
            &batch,
            output,
            &column_info,
            Some(FileSource {
                collector: &file.collector,
                url: &file.url,
            }),
        )?;
        Ok(())
    }
}

fn open_file(row: &FileRow, cache: Option<&Path>, proxy: Option<&str>) -> Result<ActiveFile> {
    let location = crate::fetch::resolve(&row.url, cache, proxy)?;
    let parser = BgpkitParser::new(&location).map_err(|error| {
        Error::api_error(format!(
            "bgpkit_search: cannot open {} for collector {}: {error}",
            row.url, row.collector
        ))
    })?;
    Ok(ActiveFile {
        parser: parser.into_elem_iter(),
        collector: row.collector.clone(),
        url: row.url.clone(),
        done: false,
    })
}

/// The pre-flight refusal. It names the total the API reported, the window that
/// produced it, and the limit, because the fix is one of those three.
pub fn too_many_files(total: u64, query: &FileQuery, max_files: u64) -> Error {
    Error::invalid_input(format!(
        "bgpkit_search: the API reports total {} MRT files for {} in the window {} which exceeds max_files {}; narrow the window, raise max_files deliberately, or add a collector",
        total,
        query.filters(),
        query.window(),
        max_files
    ))
}

fn asn_arg(arguments: &BindArguments<'_>, name: &str) -> Result<Option<u32>> {
    match args::integer(arguments, name)? {
        None => Ok(None),
        Some(value) => u32::try_from(value).map(Some).map_err(|_| {
            Error::invalid_input(format!(
                "bgpkit_search: {name} must be an ASN in 0..=4294967295, got {value}"
            ))
        }),
    }
}

pub fn register(extension: &Extension) -> Result<()> {
    TableFunctionBuilder::new(
        "bgpkit_search",
        SignatureBuilder::new()
            .param(
                FunctionParameter::with_default("prefix", Option::<String>::None)
                    .kind(FunctionParameterKind::Named),
            )
            .param(
                FunctionParameter::with_default("origin_asn", Option::<i64>::None)
                    .kind(FunctionParameterKind::Named),
            )
            .param(
                FunctionParameter::with_default("peer_asn", Option::<i64>::None)
                    .kind(FunctionParameterKind::Named),
            )
            .param(
                FunctionParameter::with_default("elem_type", Option::<String>::None)
                    .kind(FunctionParameterKind::Named),
            )
            .param(
                FunctionParameter::with_default("collector", Option::<String>::None)
                    .kind(FunctionParameterKind::Named),
            )
            .param(
                FunctionParameter::with_default("since", Option::<TimestampValue>::None)
                    .kind(FunctionParameterKind::Named),
            )
            .param(
                FunctionParameter::with_default("until", Option::<TimestampValue>::None)
                    .kind(FunctionParameterKind::Named),
            )
            .param(
                FunctionParameter::with_default("data_type", "updates".to_string())
                    .kind(FunctionParameterKind::Named),
            )
            .param(
                FunctionParameter::with_default("include_super", false)
                    .kind(FunctionParameterKind::Named),
            )
            .param(
                FunctionParameter::with_default("include_sub", false)
                    .kind(FunctionParameterKind::Named),
            )
            .param(
                FunctionParameter::with_default("max_files", 10_000_i64)
                    .kind(FunctionParameterKind::Named),
            )
            .param(
                FunctionParameter::with_default("api_url", DEFAULT_API_URL.to_string())
                    .kind(FunctionParameterKind::Named),
            )
            .param(
                FunctionParameter::with_default("threads", 8_i64)
                    .kind(FunctionParameterKind::Named),
            )
            .param(
                FunctionParameter::with_default("proxy", Option::<String>::None)
                    .kind(FunctionParameterKind::Named),
            )
            .documentation(
                FunctionDocumentationBuilder::new()
                    .description(
                        "BGP elements matching a prefix, origin ASN, peer ASN or element type, fetched from a window of MRT files listed by the BGPKIT API. The 13 bgpkit_read_mrt columns plus collector and file_url. Parallel across files with unordered output: add ORDER BY when the order matters.",
                    )
                    .add_example(
                        "One prefix, last hour, rrc00",
                        "SELECT timestamp, elem_type, peer_asn, as_path FROM bgpkit_search(prefix := '203.0.113.0/24', collector := 'rrc00')",
                    )
                    .add_example(
                        "Everything inside a /16",
                        "SELECT count(*) FROM bgpkit_search(prefix := '203.0.0.0/16', include_sub := true, since := '2026-12-07 00:00:00', until := '2026-12-07 01:00:00')",
                    )
                    .add_category(CATEGORY),
            ),
        Search,
    )
    .register(extension)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::api;
    use bgpkit_parser::models::Asn;
    use std::str::FromStr;

    fn elem(prefix: &str, peer_asn: u32, timestamp: f64) -> BgpElem {
        BgpElem {
            timestamp,
            prefix: NetworkPrefix::from_str(prefix).expect("valid prefix"),
            peer_asn: Asn::from(peer_asn),
            ..BgpElem::default()
        }
    }

    fn filter(prefix: Option<&str>, include_sub: bool, include_super: bool) -> Filter {
        Filter {
            prefix: prefix.map(|text| NetworkPrefix::from_str(text).expect("valid prefix")),
            include_super,
            include_sub,
            origin_asn: None,
            peer_asn: None,
            elem_type: None,
            since: 0.0,
            until: 1_000.0,
        }
    }

    fn with_prefix(p: &str) -> Filter {
        filter(Some(p), false, false)
    }

    #[test]
    fn the_default_is_an_exact_prefix_match() {
        let f = with_prefix("10.0.0.0/8");
        assert!(f.matches(&elem("10.0.0.0/8", 64500, 10.0)));
        assert!(
            !f.matches(&elem("10.1.0.0/16", 64500, 10.0)),
            "more specific"
        );
        assert!(!f.matches(&elem("0.0.0.0/0", 64500, 10.0)), "less specific");
        assert!(!f.matches(&elem("11.0.0.0/8", 64500, 10.0)), "disjoint");
    }

    #[test]
    fn include_sub_adds_more_specific_prefixes_only() {
        let f = filter(Some("10.0.0.0/8"), true, false);
        assert!(
            f.matches(&elem("10.0.0.0/8", 64500, 10.0)),
            "exact still matches"
        );
        assert!(f.matches(&elem("10.1.0.0/16", 64500, 10.0)));
        assert!(!f.matches(&elem("0.0.0.0/0", 64500, 10.0)));
        assert!(!f.matches(&elem("10.0.0.0/7", 64500, 10.0)));
    }

    #[test]
    fn include_super_adds_shorter_covering_prefixes_only() {
        let f = filter(Some("10.1.0.0/16"), false, true);
        assert!(f.matches(&elem("10.1.0.0/16", 64500, 10.0)));
        assert!(f.matches(&elem("10.0.0.0/8", 64500, 10.0)));
        assert!(f.matches(&elem("0.0.0.0/0", 64500, 10.0)));
        assert!(!f.matches(&elem("10.1.1.0/24", 64500, 10.0)));
    }

    #[test]
    fn both_directions_do_not_cross_address_families() {
        let f = filter(Some("10.0.0.0/8"), true, true);
        assert!(!f.matches(&elem("2001:db8::/32", 64500, 10.0)));
        let f = filter(Some("2001:db8::/32"), true, true);
        assert!(!f.matches(&elem("10.0.0.0/8", 64500, 10.0)));
    }

    #[test]
    fn host_bits_do_not_defeat_the_match() {
        // A record can carry bits set after the prefix length; the network is
        // what the filter compares.
        let f = with_prefix("10.0.15.0/20");
        assert!(f.matches(&elem("10.0.0.0/20", 64500, 10.0)));
        assert!(f.matches(&elem("10.0.15.0/20", 64500, 10.0)));
    }

    #[test]
    fn the_window_is_inclusive() {
        let mut f = filter(None, false, false);
        f.since = 100.0;
        f.until = 200.0;
        assert!(f.matches(&elem("10.0.0.0/8", 64500, 100.0)));
        assert!(f.matches(&elem("10.0.0.0/8", 64500, 200.0)));
        assert!(!f.matches(&elem("10.0.0.0/8", 64500, 99.999)));
        assert!(!f.matches(&elem("10.0.0.0/8", 64500, 200.001)));
    }

    #[test]
    fn origin_and_peer_and_type_narrow_the_same_element() {
        let mut f = filter(None, false, false);
        f.origin_asn = Some(64501);
        f.peer_asn = Some(64500);
        f.elem_type = Some(ElemType::ANNOUNCE);

        let mut announce = elem("10.0.0.0/8", 64500, 10.0);
        announce.origin_asns = Some(vec![Asn::from(64500), Asn::from(64501)]);
        assert!(f.matches(&announce), "the second origin ASN counts");

        let mut other_origin = announce.clone();
        other_origin.origin_asns = Some(vec![Asn::from(64500)]);
        assert!(!f.matches(&other_origin));

        let mut withdraw = announce.clone();
        withdraw.elem_type = ElemType::WITHDRAW;
        assert!(!f.matches(&withdraw), "elem_type filters a matching prefix");

        let mut withdraw_with_no_origin = withdraw;
        withdraw_with_no_origin.origin_asns = None;
        assert!(!f.matches(&withdraw_with_no_origin));

        let mut other_peer = announce;
        other_peer.peer_asn = Asn::from(64502);
        assert!(!f.matches(&other_peer));
    }

    #[test]
    fn the_preflight_error_names_total_window_and_limit() {
        let query = FileQuery {
            collector: Some("rrc00".to_string()),
            project: Some("ripe-ris".to_string()),
            data_type: Some("updates".to_string()),
            since: api::parse_timestamp("2026-12-07T00:00:00").expect("valid"),
            until: api::parse_timestamp("2026-12-07T01:00:00").expect("valid"),
        };
        let message = too_many_files(12_345, &query, 10_000).to_string();
        assert!(message.contains("total 12345"), "{message}");
        assert!(message.contains("2026-12-07T00:00:00Z"), "{message}");
        assert!(message.contains("2026-12-07T01:00:00Z"), "{message}");
        assert!(message.contains("max_files 10000"), "{message}");
    }
}
