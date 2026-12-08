//! The element → DuckDB row mapping, shared by `bgpkit_read_mrt` and
//! `bgpkit_search`.
//!
//! Both functions expose the same 13 element columns in the same order;
//! `bgpkit_search` appends `collector` and `file_url`, which are properties of
//! the file the element came from rather than of the record. Keeping one
//! writer means the two functions cannot drift apart in types or NULL handling.

use bgpkit_parser::models::{AsPath, BgpElem, ElemType, NetworkPrefix, Origin};
use duckdb_neo::{
    DuckDBType, Result,
    connection::Context,
    data_chunk::DataChunk,
    error::Error,
    table_function::{BindFunctionHandle, ExecColumnInfo},
    types::List,
};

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
    /// Only `bgpkit_search` declares this one.
    pub const COLLECTOR: usize = 13;
    /// Only `bgpkit_search` declares this one.
    pub const FILE_URL: usize = 14;
    pub const COUNT: usize = 13;
    /// `bgpkit_search` adds the two file-level columns.
    pub const SEARCH_COUNT: usize = 15;
}

/// Where a batch of elements came from, for the two extra search columns.
#[derive(Debug, Clone, Copy)]
pub struct FileSource<'a> {
    pub collector: &'a str,
    pub url: &'a str,
}

/// Declare the 13 element columns. Callers that expose the search surface add
/// `collector` and `file_url` after these.
pub fn declare_columns(bind_handle: &BindFunctionHandle<'_>, context: &Context) -> Result<()> {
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
    Ok(())
}

/// Declare the two file-level columns `bgpkit_search` adds.
pub fn declare_source_columns(
    bind_handle: &BindFunctionHandle<'_>,
    context: &Context,
) -> Result<()> {
    bind_handle.add_result_column("collector", &String::logical_type(context)?)?;
    bind_handle.add_result_column("file_url", &String::logical_type(context)?)?;
    Ok(())
}

/// Write one chunk of elements into the projected output vectors.
///
/// `source` is `Some` for `bgpkit_search`, whose schema has the two extra
/// columns, and `None` for `bgpkit_read_mrt`, whose schema does not.
pub fn write_batch(
    batch: &[BgpElem],
    output: &mut DataChunk<'_>,
    column_info: &ExecColumnInfo<'_>,
    source: Option<FileSource<'_>>,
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
            columns::COLLECTOR => {
                let source = source.ok_or_else(|| {
                    Error::internal("bgpkit_read_mrt: the scan declares no file-level columns")
                })?;
                let mut vector = output.get_vector_at_mut::<String>(position)?;
                vector.set_size(rows)?;
                let mut writer = vector.writer()?;
                for row in 0..rows {
                    writer.set(row, source.collector)?;
                }
            }
            columns::FILE_URL => {
                let source = source.ok_or_else(|| {
                    Error::internal("bgpkit_read_mrt: the scan declares no file-level columns")
                })?;
                let mut vector = output.get_vector_at_mut::<String>(position)?;
                vector.set_size(rows)?;
                let mut writer = vector.writer()?;
                for row in 0..rows {
                    writer.set(row, source.url)?;
                }
            }
            other => {
                return Err(Error::internal(format!("bgpkit: unknown column {other}")));
            }
        }
    }
    Ok(())
}

/// `A` or `W`, the same letters the parser's own `Display` uses.
pub fn elem_type_str(elem_type: ElemType) -> &'static str {
    match elem_type {
        ElemType::ANNOUNCE => "A",
        ElemType::WITHDRAW => "W",
    }
}

/// CIDR text, without the ADD-PATH identifier that `NetworkPrefix`'s `Debug` appends.
pub fn prefix_str(prefix: &NetworkPrefix) -> String {
    prefix.to_string()
}

pub fn origin_str(origin: Origin) -> String {
    origin.to_string()
}

/// ASNs are unsigned 32-bit; BIGINT holds every value without sign tricks.
pub fn asn_i64(asn: u32) -> i64 {
    i64::from(asn)
}

/// Number of ASNs the list form contains, including confederation segments.
pub fn as_path_len(path: &AsPath) -> usize {
    path.iter_segments().flatten().count()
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
