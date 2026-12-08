//! Entry point of the loadable extension.
//!
//! The extension name is `bgpkit`: the resulting binary is
//! `bgpkit.duckdb_extension`, and every SQL function it registers is named
//! `bgpkit_*`. See `README.md` for why there is no other name surface.

use duckdb_neo::{Result, duckdb_entrypoint_c_api_v2, extension::Extension};

#[duckdb_entrypoint_c_api_v2(extension_name = "bgpkit", api_version = "2.0.1")]
pub fn entrypoint(extension: &Extension) -> Result<()> {
    bgpkit_duckdb_core::register(extension)
}
