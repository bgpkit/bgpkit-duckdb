//! `bgpkit_read_mrt(path)`: one row per BGP element in an MRT file.
//!
//! The scan pulls [`bgpkit_parser::BgpkitParser::into_elem_iter`] one DuckDB
//! chunk at a time and holds only that chunk. A RIB dump larger than memory
//! therefore streams through in bounded space: the parser retains one MRT
//! record's worth of elements at most, and this function retains one output
//! chunk of them.
//!
//! Projection pushdown is deliberately off. The DuckDB 2.0.1 C API v2 has no
//! `data_chunk_set_size`, so a scan that projects zero columns could not report
//! a row count, and `SELECT count(*)` would silently return 0. Producing all
//! columns on every scan keeps `count(*)` correct; see `docs/decisions.md`.
//!
//! This function stays single-threaded: one MRT file is one ordered byte
//! stream, and the parser has no record-offset index to split it. Across files
//! parallelism lives in `bgpkit_search`.

use std::sync::Mutex;

use bgpkit_parser::BgpkitParser;
use bgpkit_parser::models::BgpElem;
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
        BindFunctionHandle, ExecColumnInfo, InitColumnData, TableFunctionBuilder,
        TableFunctionCallbacks,
    },
};

use crate::CATEGORY;
use crate::elem_columns;

/// The parser yields owned elements, so the iterator needs no borrow of the bind data.
type Parser = bgpkit_parser::parser::ElemIterator<Box<dyn std::io::Read + Send>>;

struct ReadMrt;

struct ReadMrtBind {
    path: String,
    /// Optional path-preserving proxy for http(s) sources.
    proxy: Option<String>,
}

impl TableFunctionCallbacks for ReadMrt {
    type BindData = ReadMrtBind;
    /// The element iterator, shared by every worker of the scan. It is not
    /// `Sync`, so the `Mutex` both protects it and makes the state `Sync`.
    type GlobalState = Mutex<Parser>;
    type LocalState = ();

    fn bind(
        &self,
        context: &Context,
        arguments: BindArguments<'_>,
        bind_handle: BindFunctionHandle<'_>,
    ) -> Result<Self::BindData> {
        let path = arguments
            .arg(0)?
            .resolved_value::<String>()?
            .flatten()
            .ok_or_else(|| Error::invalid_input("bgpkit_read_mrt: path must not be NULL"))?;
        let proxy = crate::args::text(&arguments, "proxy")?.filter(|value| !value.is_empty());
        if path.is_empty() {
            return Err(Error::invalid_input(
                "bgpkit_read_mrt: path must not be empty",
            ));
        }

        elem_columns::declare_columns(&bind_handle, context)?;

        Ok(ReadMrtBind { path, proxy })
    }

    /// Opens the MRT file once per scan. Errors surface here, before any chunk.
    fn init_global_state(
        &self,
        _context: &Context,
        bind_data: &Self::BindData,
        _column_data: InitColumnData<'_>,
    ) -> Result<Option<Self::GlobalState>> {
        // An http(s) source is downloaded through the bounded, cached fetcher;
        // a local path is passed through unchanged.
        let cache = crate::fetch::default_cache_dir();
        let location = crate::fetch::resolve(
            &bind_data.path,
            cache.as_deref(),
            bind_data.proxy.as_deref(),
        )?;
        let parser = BgpkitParser::new(&location).map_err(|error| {
            Error::invalid_input(format!(
                "bgpkit_read_mrt: cannot open {}: {error}",
                bind_data.path
            ))
        })?;
        Ok(Some(Mutex::new(parser.into_elem_iter())))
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
        let parser =
            global_state.ok_or_else(|| Error::internal("bgpkit_read_mrt: missing global state"))?;
        let mut parser = parser
            .lock()
            .map_err(|_| Error::internal("bgpkit_read_mrt: parser lock poisoned"))?;

        // One chunk of elements; never the whole file.
        let capacity = output.capacity()?;
        let mut batch: Vec<BgpElem> = Vec::with_capacity(capacity.min(2048));
        while batch.len() < capacity {
            match parser.next() {
                Some(elem) => batch.push(elem),
                None => break,
            }
        }
        if batch.is_empty() {
            // Leaving every vector at size 0 ends the scan.
            return Ok(());
        }
        // Release the parser before writing: other workers of a future parallel scan
        // would otherwise wait for the whole chunk to be formatted.
        drop(parser);

        elem_columns::write_batch(&batch, output, &column_info, None)
    }
}

pub fn register(extension: &Extension) -> Result<()> {
    TableFunctionBuilder::new(
        "bgpkit_read_mrt",
        SignatureBuilder::new()
            .param(FunctionParameter::new::<String>("path"))
            .param(
                FunctionParameter::with_default("proxy", Option::<String>::None)
                    .kind(FunctionParameterKind::Named),
            )
            .documentation(
                FunctionDocumentationBuilder::new()
                    .description(
                        "One row per BGP element in an MRT file (RIB dump or BGP updates), parsed in process by bgpkit-parser. as_path is a BIGINT list of ASNs, AS_SET members flattened in stored order.",
                    )
                    .add_example(
                        "Count the elements of a RIB dump",
                        "SELECT count(*) FROM bgpkit_read_mrt('rib.20261201.0000.bz2')",
                    )
                    .add_example(
                        "First announcements from one peer",
                        "SELECT prefix, as_path FROM bgpkit_read_mrt('rib.gz') WHERE peer_asn = 13335 LIMIT 5",
                    )
                    .add_category(CATEGORY),
            ),
        ReadMrt,
    )
    .register(extension)
}
