//! `bgpkit_version()`: the version string of the extension and the parser it carries.

use duckdb_neo::{
    DuckDBType, Result,
    connection::Context,
    data_chunk::VectorCollection,
    extension::Extension,
    scalar::{ScalarCallbacks, ScalarFunctionBuilder},
    signature::{FunctionDocumentationBuilder, SignatureBuilder},
    vector::{Unknown, Vector},
};

use crate::CATEGORY;

/// The `bgpkit-parser` revision this build resolves against. The workspace pins
/// the parser by git revision, so the version number alone does not identify it.
pub const PARSER_VERSION: &str = "0.25.0";

/// The string `bgpkit_version()` returns, also shown by `SELECT bgpkit_version()`.
pub fn version_string() -> String {
    format!(
        "bgpkit {} (bgpkit-parser {})",
        env!("CARGO_PKG_VERSION"),
        PARSER_VERSION
    )
}

struct Version;

impl ScalarCallbacks for Version {
    type BindData = ();
    type InitData = ();

    /// Writes the same constant into every row of the chunk.
    fn exec(
        &self,
        _context: &Context,
        _bind_data: Option<&Self::BindData>,
        _init_data: Option<&mut Self::InitData>,
        vectors: &mut VectorCollection,
        output: Vector<'_, Unknown>,
    ) -> Result<()> {
        let mut output = output.cast::<String>()?;
        let rows = vectors.row_count()?;
        output.set_size(rows)?;
        let mut writer = output.writer()?;
        let version = version_string();
        for row in 0..rows {
            writer.set(row, &version)?;
        }
        Ok(())
    }
}

pub fn register(extension: &Extension) -> Result<()> {
    ScalarFunctionBuilder::new(
        "bgpkit_version",
        SignatureBuilder::new()
            .return_type(String::logical_type(extension)?)
            .documentation(
                FunctionDocumentationBuilder::new()
                    .description("Version of the bgpkit extension and of the bgpkit-parser it was built against.")
                    .add_example("Version", "SELECT bgpkit_version()")
                    .add_category(CATEGORY),
            ),
        Version,
    )
    .register(extension)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn version_string_names_both_crates() {
        let version = version_string();
        assert!(version.starts_with("bgpkit "));
        assert!(version.contains(env!("CARGO_PKG_VERSION")));
        assert!(version.contains(PARSER_VERSION));
    }
}
