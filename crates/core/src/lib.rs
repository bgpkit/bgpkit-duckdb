//! Functions registered by the `bgpkit` DuckDB extension.
//!
//! Everything this crate registers is named `bgpkit_*` and lives in the `main`
//! schema: DuckDB 2.0.1 has no per-extension schema in the C API v2. See
//! `README.md` for the naming policy and `docs/decisions.md` for the tradeoffs.

use duckdb_neo::{Result, extension::Extension};

pub mod api;
pub mod args;
pub mod elem_columns;
pub mod fetch;
pub mod mrt_files;
pub mod now;
pub mod read_mrt;
pub mod search;
pub mod version;

/// The category every function is documented under in `duckdb_functions()`.
pub const CATEGORY: &str = "bgpkit";

/// Sent on every request the extension makes, so the catalogue and the MRT hosts
/// can tell which client is asking.
pub const USER_AGENT: &str = concat!("bgpkit-duckdb/", env!("CARGO_PKG_VERSION"));

/// Register every function of the extension.
pub fn register(extension: &Extension) -> Result<()> {
    version::register(extension)?;
    now::register(extension)?;
    read_mrt::register(extension)?;
    mrt_files::register(extension)?;
    search::register(extension)
}
