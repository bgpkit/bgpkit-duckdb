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

use std::sync::Mutex;

use bgpkit_parser::BgpkitParser;
use bgpkit_parser::models::{AsPath, BgpElem, ElemType, NetworkPrefix, Origin};
use duckdb_neo::{
    DuckDBType, Result,
    bind_arguments::BindArguments,
    connection::Context,
    data_chunk::DataChunk,
    error::Error,
    extension::Extension,
    signature::{FunctionDocumentationBuilder, FunctionParameter, SignatureBuilder},
    table_function::{
        BindFunctionHandle, ExecColumnInfo, InitColumnData, TableFunctionBuilder,
        TableFunctionCallbacks,
    },
    types::List,
};

use crate::CATEGORY;

/// Declared column positions, in declaration order. `exec` maps the positions
/// it is handed back to these constants.
pub mod columns {
    pub const TIMESTAMP: usize = 0;
    pub const ELEM_TYPE: usize = 1;
    pub const PREFIX: usize = 2;
    pub const PEER_IP: usize = 3;
    pub const PEER_ASN: usize = 4;
    pub const PEER_BGP_ID: usize = 5;
    pub const NEXT_HOP: usize = 6;
    pub const AS_PATH: usize = 7;
    pub const ORIGIN_ASNS: usize = 8;
    pub const ORIGIN: usize = 9;
    pub const LOCAL_PREF: usize = 10;
    pub const MED: usize = 11;
    pub const COMMUNITIES: usize = 12;
    pub const COUNT: usize = 13;
}

/// The parser yields owned elements, so the iterator needs no borrow of the bind data.
type Parser = bgpkit_parser::parser::ElemIterator<Box<dyn std::io::Read + Send>>;

struct ReadMrt;

struct ReadMrtBind {
    path: String,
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
        if path.is_empty() {
            return Err(Error::invalid_input(
                "bgpkit_read_mrt: path must not be empty",
            ));
        }

        bind_handle.add_result_column("timestamp", &f64::logical_type(context)?)?;
        bind_handle.add_result_column("elem_type", &String::logical_type(context)?)?;
        bind_handle.add_result_column("prefix", &String::logical_type(context)?)?;
        bind_handle.add_result_column("peer_ip", &String::logical_type(context)?)?;
        bind_handle.add_result_column("peer_asn", &i64::logical_type(context)?)?;
        bind_handle.add_result_column("peer_bgp_id", &String::logical_type(context)?)?;
        bind_handle.add_result_column("next_hop", &String::logical_type(context)?)?;
        bind_handle.add_result_column("as_path", &List::<i64>::logical_type(context)?)?;
        bind_handle.add_result_column("origin_asns", &List::<i64>::logical_type(context)?)?;
        bind_handle.add_result_column("origin", &String::logical_type(context)?)?;
        bind_handle.add_result_column("local_pref", &i64::logical_type(context)?)?;
        bind_handle.add_result_column("med", &i64::logical_type(context)?)?;
        bind_handle.add_result_column("communities", &List::<String>::logical_type(context)?)?;

        Ok(ReadMrtBind { path })
    }

    /// Opens the MRT file once per scan. Errors surface here, before any chunk.
    fn init_global_state(
        &self,
        _context: &Context,
        bind_data: &Self::BindData,
        _column_data: InitColumnData<'_>,
    ) -> Result<Option<Self::GlobalState>> {
        let parser = BgpkitParser::new(&bind_data.path).map_err(|error| {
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

        write_batch(&batch, output, &column_info)
    }
}

/// Write one chunk of elements into the projected output vectors.
fn write_batch(
    batch: &[BgpElem],
    output: &mut DataChunk<'_>,
    column_info: &ExecColumnInfo<'_>,
) -> Result<()> {
    let rows = batch.len();
    // Reused per chunk so a row pays for no allocation in the common case.
    let mut asns: Vec<i64> = Vec::new();
    let mut communities: Vec<String> = Vec::new();

    for position in 0..column_info.count()? {
        match column_info.get_column_index(position)? {
            columns::TIMESTAMP => {
                let mut vector = output.get_vector_at_mut::<f64>(position)?;
                vector.set_size(rows)?;
                let mut writer = vector.writer()?;
                for (row, elem) in batch.iter().enumerate() {
                    writer.set(row, &elem.timestamp)?;
                }
            }
            columns::ELEM_TYPE => {
                let mut vector = output.get_vector_at_mut::<String>(position)?;
                vector.set_size(rows)?;
                let mut writer = vector.writer()?;
                for (row, elem) in batch.iter().enumerate() {
                    writer.set(row, elem_type_str(elem.elem_type))?;
                }
            }
            columns::PREFIX => {
                let mut vector = output.get_vector_at_mut::<String>(position)?;
                vector.set_size(rows)?;
                let mut writer = vector.writer()?;
                for (row, elem) in batch.iter().enumerate() {
                    writer.set(row, &prefix_str(&elem.prefix))?;
                }
            }
            columns::PEER_IP => {
                let mut vector = output.get_vector_at_mut::<String>(position)?;
                vector.set_size(rows)?;
                let mut writer = vector.writer()?;
                for (row, elem) in batch.iter().enumerate() {
                    writer.set(row, &elem.peer_ip.to_string())?;
                }
            }
            columns::PEER_ASN => {
                let mut vector = output.get_vector_at_mut::<i64>(position)?;
                vector.set_size(rows)?;
                let mut writer = vector.writer()?;
                for (row, elem) in batch.iter().enumerate() {
                    writer.set(row, &asn_i64(elem.peer_asn.to_u32()))?;
                }
            }
            columns::PEER_BGP_ID => {
                let mut vector = output.get_vector_at_mut::<String>(position)?;
                vector.set_size(rows)?;
                let mut writer = vector.writer()?;
                for (row, elem) in batch.iter().enumerate() {
                    match elem.peer_bgp_id {
                        Some(id) => writer.set(row, &id.to_string())?,
                        None => writer.set_null(row)?,
                    }
                }
            }
            columns::NEXT_HOP => {
                let mut vector = output.get_vector_at_mut::<String>(position)?;
                vector.set_size(rows)?;
                let mut writer = vector.writer()?;
                for (row, elem) in batch.iter().enumerate() {
                    match elem.next_hop {
                        Some(next_hop) => writer.set(row, &next_hop.to_string())?,
                        None => writer.set_null(row)?,
                    }
                }
            }
            columns::AS_PATH => {
                let mut vector = output.get_vector_at_mut::<List<i64>>(position)?;
                vector.set_size(rows)?;
                let total = batch
                    .iter()
                    .map(|elem| elem.as_path.as_ref().map_or(0, as_path_len))
                    .sum();
                vector.set_child_size(total)?;
                let mut writer = vector.list_writer()?;
                for (row, elem) in batch.iter().enumerate() {
                    match &elem.as_path {
                        Some(path) => {
                            asns.clear();
                            asns.extend(
                                path.iter_segments()
                                    .flatten()
                                    .map(|asn| asn_i64(asn.to_u32())),
                            );
                            writer.set_elements(row, asns.iter().map(Some))?;
                        }
                        None => writer.set_null(row)?,
                    }
                }
            }
            columns::ORIGIN_ASNS => {
                let mut vector = output.get_vector_at_mut::<List<i64>>(position)?;
                vector.set_size(rows)?;
                let total = batch
                    .iter()
                    .map(|elem| elem.origin_asns.as_ref().map_or(0, Vec::len))
                    .sum();
                vector.set_child_size(total)?;
                let mut writer = vector.list_writer()?;
                for (row, elem) in batch.iter().enumerate() {
                    match &elem.origin_asns {
                        Some(origin_asns) => {
                            asns.clear();
                            asns.extend(origin_asns.iter().map(|asn| asn_i64(asn.to_u32())));
                            writer.set_elements(row, asns.iter().map(Some))?;
                        }
                        None => writer.set_null(row)?,
                    }
                }
            }
            columns::ORIGIN => {
                let mut vector = output.get_vector_at_mut::<String>(position)?;
                vector.set_size(rows)?;
                let mut writer = vector.writer()?;
                for (row, elem) in batch.iter().enumerate() {
                    match elem.origin {
                        Some(origin) => writer.set(row, &origin_str(origin))?,
                        None => writer.set_null(row)?,
                    }
                }
            }
            columns::LOCAL_PREF => {
                let mut vector = output.get_vector_at_mut::<i64>(position)?;
                vector.set_size(rows)?;
                let mut writer = vector.writer()?;
                for (row, elem) in batch.iter().enumerate() {
                    match elem.local_pref {
                        Some(local_pref) => writer.set(row, &i64::from(local_pref))?,
                        None => writer.set_null(row)?,
                    }
                }
            }
            columns::MED => {
                let mut vector = output.get_vector_at_mut::<i64>(position)?;
                vector.set_size(rows)?;
                let mut writer = vector.writer()?;
                for (row, elem) in batch.iter().enumerate() {
                    match elem.med {
                        Some(med) => writer.set(row, &i64::from(med))?,
                        None => writer.set_null(row)?,
                    }
                }
            }
            columns::COMMUNITIES => {
                let mut vector = output.get_vector_at_mut::<List<String>>(position)?;
                vector.set_size(rows)?;
                let total = batch
                    .iter()
                    .map(|elem| elem.communities.as_ref().map_or(0, Vec::len))
                    .sum();
                vector.set_child_size(total)?;
                let mut writer = vector.list_writer()?;
                for (row, elem) in batch.iter().enumerate() {
                    match &elem.communities {
                        Some(values) => {
                            communities.clear();
                            communities.extend(values.iter().map(|value| value.to_string()));
                            writer.set_elements(
                                row,
                                communities.iter().map(|value| Some(value.as_str())),
                            )?;
                        }
                        None => writer.set_null(row)?,
                    }
                }
            }
            other => {
                return Err(Error::internal(format!(
                    "bgpkit_read_mrt: unknown column {other}"
                )));
            }
        }
    }
    Ok(())
}

/// `A` or `W`, the same letters the parser's own `Display` uses.
fn elem_type_str(elem_type: ElemType) -> &'static str {
    match elem_type {
        ElemType::ANNOUNCE => "A",
        ElemType::WITHDRAW => "W",
    }
}

/// CIDR text, without the ADD-PATH identifier that `NetworkPrefix`'s `Debug` appends.
fn prefix_str(prefix: &NetworkPrefix) -> String {
    prefix.to_string()
}

fn origin_str(origin: Origin) -> String {
    origin.to_string()
}

/// ASNs are unsigned 32-bit; BIGINT holds every value without sign tricks.
fn asn_i64(asn: u32) -> i64 {
    i64::from(asn)
}

/// Number of ASNs the list form contains, including confederation segments.
fn as_path_len(path: &AsPath) -> usize {
    path.iter_segments().flatten().count()
}

pub fn register(extension: &Extension) -> Result<()> {
    TableFunctionBuilder::new(
        "bgpkit_read_mrt",
        SignatureBuilder::new()
            .param(FunctionParameter::new::<String>("path"))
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

#[cfg(test)]
mod tests {
    use super::*;
    use bgpkit_parser::models::{AsPath, AsPathSegment};
    use std::net::IpAddr;

    #[test]
    fn element_types_use_the_parser_letters() {
        assert_eq!(elem_type_str(ElemType::ANNOUNCE), "A");
        assert_eq!(elem_type_str(ElemType::WITHDRAW), "W");
    }

    #[test]
    fn as_path_flattens_segments_including_sets() {
        let path = AsPath::from_segments(vec![
            AsPathSegment::sequence([64500, 64501]),
            AsPathSegment::set([64502, 64503]),
        ]);
        let asns: Vec<i64> = path
            .iter_segments()
            .flatten()
            .map(|asn| asn_i64(asn.to_u32()))
            .collect();
        assert_eq!(asns, vec![64500, 64501, 64502, 64503]);
        assert_eq!(as_path_len(&path), asns.len());
    }

    #[test]
    fn asns_above_the_16_bit_range_survive() {
        assert_eq!(asn_i64(4_200_000_000), 4_200_000_000_i64);
    }

    #[test]
    fn prefixes_print_as_cidr() {
        let prefix: NetworkPrefix = "203.0.113.0/24".parse().expect("valid prefix");
        assert_eq!(prefix_str(&prefix), "203.0.113.0/24");
    }

    #[test]
    fn peer_addresses_print_as_text() {
        let ip: IpAddr = "192.0.2.1".parse().expect("valid address");
        assert_eq!(ip.to_string(), "192.0.2.1");
    }
}
