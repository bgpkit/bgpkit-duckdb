//! `bgpkit_mrt_files(...)`: the BGPKIT API file listing as a table.
//!
//! One row per MRT file the API knows about for a collector, project, data type
//! and time window. The scan asks for 1000 rows per request and streams them
//! out as they arrive: page `n+1` is fetched only when page `n` is exhausted, so
//! a two-hour window costs one request and a two-month window costs one request
//! per thousand files, never one request for the whole list.
//!
//! Pagination is sequential on purpose. The listing is a single ordered
//! response; the parallelism that pays for itself is in `bgpkit_search`, where
//! each MRT file is a separate download.

use std::collections::VecDeque;
use std::sync::Mutex;

use duckdb_neo::{
    DuckDBType, Result,
    bind_arguments::BindArguments,
    connection::Context,
    data_chunk::DataChunk,
    error::Error,
    extension::Extension,
    signature::{
        FunctionDocumentationBuilder, FunctionParameter, FunctionParameterKind, SignatureBuilder,
    },
    table_function::{
        BindFunctionHandle, ExecColumnInfo, InitColumnData, TableFunctionBuilder,
        TableFunctionCallbacks,
    },
    types::TimestampValue,
};

use crate::CATEGORY;
use crate::api::{Client, DEFAULT_API_URL, FileQuery, FileRow, Page, has_more_page};
use crate::args::{self, check_data_type, resolve_window};

/// Declared column positions, in declaration order.
mod columns {
    pub const FILE_ID: usize = 0;
    pub const COLLECTOR: usize = 1;
    pub const PROJECT: usize = 2;
    pub const DATA_TYPE: usize = 3;
    pub const TS_START: usize = 4;
    pub const TS_END: usize = 5;
    pub const FIRST_SEEN: usize = 6;
    pub const URL: usize = 7;
    pub const ROUGH_SIZE: usize = 8;
    pub const EXACT_SIZE: usize = 9;
}

struct MrtFiles;

struct MrtFilesBind {
    query: FileQuery,
    api_url: String,
}

/// The listing cursor: the next page to ask for plus the rows of the page that
/// is being drained. The whole cursor sits behind one `Mutex`, because a scan
/// must present one consistent page order to DuckDB.
struct Cursor {
    client: Client,
    query: FileQuery,
    rows: VecDeque<FileRow>,
    next_page: u64,
    fetched: u64,
    total: u64,
    done: bool,
}

impl Cursor {
    fn from_page(client: Client, query: FileQuery, page: Page) -> Self {
        let fetched = page.rows.len() as u64;
        let done =
            page.rows.is_empty() || !has_more_page(page.page, page.page_size, fetched, page.total);
        Self {
            client,
            query,
            rows: page.rows.into(),
            next_page: page.page + 1,
            fetched,
            total: page.total,
            done,
        }
    }
}

impl TableFunctionCallbacks for MrtFiles {
    type BindData = MrtFilesBind;
    type GlobalState = Mutex<Cursor>;
    type LocalState = ();

    fn bind(
        &self,
        context: &Context,
        arguments: BindArguments<'_>,
        bind_handle: BindFunctionHandle<'_>,
    ) -> Result<Self::BindData> {
        let collector = args::text(&arguments, "collector")?;
        let project = args::text(&arguments, "project")?;
        let data_type = args::text(&arguments, "data_type")?;
        let since = args::timestamp(&arguments, "since")?;
        let until = args::timestamp(&arguments, "until")?;
        let api_url =
            args::text(&arguments, "api_url")?.unwrap_or_else(|| DEFAULT_API_URL.to_string());

        if let Some(collector) = &collector
            && collector.is_empty()
        {
            return Err(Error::invalid_input(
                "bgpkit_mrt_files: collector must not be empty",
            ));
        }
        if let Some(project) = &project
            && project.is_empty()
        {
            return Err(Error::invalid_input(
                "bgpkit_mrt_files: project must not be empty",
            ));
        }
        if let Some(data_type) = &data_type {
            check_data_type(data_type)?;
        }
        let (since, until) = resolve_window(since, until)?;
        // Validates the base URL before the first request is attempted.
        Client::new(&api_url)?;

        bind_handle.add_result_column("file_id", &i64::logical_type(context)?)?;
        bind_handle.add_result_column("collector", &String::logical_type(context)?)?;
        bind_handle.add_result_column("project", &String::logical_type(context)?)?;
        bind_handle.add_result_column("data_type", &String::logical_type(context)?)?;
        bind_handle.add_result_column("ts_start", &TimestampValue::logical_type(context)?)?;
        bind_handle.add_result_column("ts_end", &TimestampValue::logical_type(context)?)?;
        bind_handle.add_result_column("first_seen", &TimestampValue::logical_type(context)?)?;
        bind_handle.add_result_column("url", &String::logical_type(context)?)?;
        bind_handle.add_result_column("rough_size", &i64::logical_type(context)?)?;
        bind_handle.add_result_column("exact_size", &i64::logical_type(context)?)?;

        Ok(MrtFilesBind {
            query: FileQuery {
                collector,
                project,
                data_type,
                since,
                until,
            },
            api_url,
        })
    }

    /// Fetches page 1 so an unreachable API or a rejected query fails here,
    /// before DuckDB starts pulling chunks.
    fn init_global_state(
        &self,
        _context: &Context,
        bind_data: &Self::BindData,
        _column_data: InitColumnData<'_>,
    ) -> Result<Option<Self::GlobalState>> {
        let client = Client::new(&bind_data.api_url)?;
        let page = client.fetch_page(&bind_data.query, 1)?;
        Ok(Some(Mutex::new(Cursor::from_page(
            client,
            bind_data.query.clone(),
            page,
        ))))
    }

    fn exec(
        &self,
        _context: &Context,
        _bind_data: &Self::BindData,
        _local_state: Option<&mut Self::LocalState>,
        global_state: Option<&Self::GlobalState>,
        output: &mut DataChunk<'_>,
        column_info: ExecColumnInfo<'_>,
    ) -> Result<()> {
        let cursor = global_state
            .ok_or_else(|| Error::internal("bgpkit_mrt_files: missing global state"))?;
        let capacity = output.capacity()?;
        let mut batch: Vec<FileRow> = Vec::with_capacity(capacity.min(2048));
        {
            let mut cursor = cursor
                .lock()
                .map_err(|_| Error::internal("bgpkit_mrt_files: listing lock poisoned"))?;
            while batch.len() < capacity {
                if let Some(row) = cursor.rows.pop_front() {
                    batch.push(row);
                    continue;
                }
                if cursor.done {
                    break;
                }
                // Page n+1 is requested only once page n is fully consumed.
                let page_number = cursor.next_page;
                let page = cursor
                    .client
                    .fetch_page(&cursor.query, page_number)
                    .map_err(|error| {
                        Error::api_error(format!(
                            "bgpkit_mrt_files: listing stopped after {} of {} files: {error}",
                            cursor.fetched, cursor.total
                        ))
                    })?;
                cursor.next_page = page.page + 1;
                cursor.fetched += page.rows.len() as u64;
                cursor.done = page.rows.is_empty()
                    || !has_more_page(page.page, page.page_size, cursor.fetched, cursor.total);
                cursor.rows.extend(page.rows);
            }
        }
        if batch.is_empty() {
            // Leaving every vector at size 0 ends the scan.
            return Ok(());
        }
        write_rows(&batch, output, &column_info)
    }
}

fn write_rows(
    rows: &[FileRow],
    output: &mut DataChunk<'_>,
    column_info: &ExecColumnInfo<'_>,
) -> Result<()> {
    let count = rows.len();
    for position in 0..column_info.count()? {
        match column_info.get_column_index(position)? {
            columns::FILE_ID => {
                let mut vector = output.get_vector_at_mut::<i64>(position)?;
                vector.set_size(count)?;
                let mut writer = vector.writer()?;
                for (index, row) in rows.iter().enumerate() {
                    match row.file_id {
                        Some(file_id) => writer.set(index, &file_id)?,
                        None => writer.set_null(index)?,
                    }
                }
            }
            columns::COLLECTOR => {
                let mut vector = output.get_vector_at_mut::<String>(position)?;
                vector.set_size(count)?;
                let mut writer = vector.writer()?;
                for (index, row) in rows.iter().enumerate() {
                    writer.set(index, &row.collector)?;
                }
            }
            columns::PROJECT => {
                let mut vector = output.get_vector_at_mut::<String>(position)?;
                vector.set_size(count)?;
                let mut writer = vector.writer()?;
                for (index, row) in rows.iter().enumerate() {
                    writer.set(index, &row.project)?;
                }
            }
            columns::DATA_TYPE => {
                let mut vector = output.get_vector_at_mut::<String>(position)?;
                vector.set_size(count)?;
                let mut writer = vector.writer()?;
                for (index, row) in rows.iter().enumerate() {
                    writer.set(index, &row.data_type)?;
                }
            }
            columns::TS_START | columns::TS_END | columns::FIRST_SEEN => {
                let field = column_info.get_column_index(position)?;
                let mut vector = output.get_vector_at_mut::<TimestampValue>(position)?;
                vector.set_size(count)?;
                let mut writer = vector.writer()?;
                for (index, row) in rows.iter().enumerate() {
                    let value = match field {
                        columns::TS_START => row.ts_start,
                        columns::TS_END => row.ts_end,
                        _ => row.first_seen,
                    };
                    match value {
                        Some(micros) => writer.set(index, &TimestampValue(micros))?,
                        None => writer.set_null(index)?,
                    }
                }
            }
            columns::URL => {
                let mut vector = output.get_vector_at_mut::<String>(position)?;
                vector.set_size(count)?;
                let mut writer = vector.writer()?;
                for (index, row) in rows.iter().enumerate() {
                    writer.set(index, &row.url)?;
                }
            }
            columns::ROUGH_SIZE | columns::EXACT_SIZE => {
                let field = column_info.get_column_index(position)?;
                let mut vector = output.get_vector_at_mut::<i64>(position)?;
                vector.set_size(count)?;
                let mut writer = vector.writer()?;
                for (index, row) in rows.iter().enumerate() {
                    let value = if field == columns::ROUGH_SIZE {
                        row.rough_size
                    } else {
                        row.exact_size
                    };
                    match value {
                        Some(size) => writer.set(index, &size)?,
                        None => writer.set_null(index)?,
                    }
                }
            }
            other => {
                return Err(Error::internal(format!(
                    "bgpkit_mrt_files: unknown column {other}"
                )));
            }
        }
    }
    Ok(())
}

pub fn register(extension: &Extension) -> Result<()> {
    TableFunctionBuilder::new(
        "bgpkit_mrt_files",
        SignatureBuilder::new()
            .param(
                FunctionParameter::with_default("collector", Option::<String>::None)
                    .kind(FunctionParameterKind::Named),
            )
            .param(
                FunctionParameter::with_default("project", Option::<String>::None)
                    .kind(FunctionParameterKind::Named),
            )
            .param(
                FunctionParameter::with_default("data_type", Option::<String>::None)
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
                FunctionParameter::with_default("api_url", DEFAULT_API_URL.to_string())
                    .kind(FunctionParameterKind::Named),
            )
            .documentation(
                FunctionDocumentationBuilder::new()
                    .description(
                        "MRT files listed by the BGPKIT API for a collector, project, data type and time window. Named-only arguments; since defaults to one hour before until, until defaults to now (UTC).",
                    )
                    .add_example(
                        "Files from the last hour of rrc00",
                        "SELECT file_id, url FROM bgpkit_mrt_files(collector := 'rrc00', project := 'ripe-ris', data_type := 'updates')",
                    )
                    .add_example(
                        "Files in an explicit window",
                        "SELECT count(*) FROM bgpkit_mrt_files(collector := 'rrc00', since := '2026-12-07 00:00:00', until := '2026-12-07 06:00:00')",
                    )
                    .add_category(CATEGORY),
            ),
        MrtFiles,
    )
    .register(extension)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::api::parse_timestamp;

    #[test]
    fn the_first_page_decides_whether_to_continue() {
        let page = Page {
            rows: vec![],
            total: 4,
            page: 1,
            page_size: 2,
        };
        let cursor = Cursor::from_page(
            Client::new("http://127.0.0.1:1").expect("valid url"),
            FileQuery {
                collector: None,
                project: None,
                data_type: None,
                since: 0,
                until: 1,
            },
            page,
        );
        assert!(cursor.done, "an empty page ends the listing");
        assert_eq!(cursor.next_page, 2);
    }

    #[test]
    fn a_full_page_of_a_longer_listing_continues() {
        let page = Page {
            rows: vec![FileRow {
                file_id: Some(1),
                collector: "rrc00".to_string(),
                project: "ripe-ris".to_string(),
                data_type: "updates".to_string(),
                ts_start: parse_timestamp("2026-12-07T00:00:00"),
                ts_end: parse_timestamp("2026-12-07T00:05:00"),
                first_seen: None,
                url: "http://127.0.0.1:1/fixture.gz".to_string(),
                rough_size: Some(1),
                exact_size: None,
            }],
            total: 2,
            page: 1,
            page_size: 1,
        };
        let cursor = Cursor::from_page(
            Client::new("http://127.0.0.1:1").expect("valid url"),
            FileQuery {
                collector: None,
                project: None,
                data_type: None,
                since: 0,
                until: 1,
            },
            page,
        );
        assert!(!cursor.done);
        assert_eq!(cursor.fetched, 1);
        assert_eq!(cursor.total, 2);
    }
}
