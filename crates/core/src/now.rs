//! `bgpkit_now()`: the current UTC instant as a zone-less `TIMESTAMP`.
//!
//! `since` and `until` are plain `TIMESTAMP` values so a zone-less literal is
//! read as UTC and can never be shifted by the session time zone. That made
//! every relative window spell out `now() AT TIME ZONE 'UTC'`. This function
//! returns exactly the value those arguments want, so a window reads
//! `since := bgpkit_now() - INTERVAL 1 HOUR, until := bgpkit_now()`.

use duckdb_neo::{
    DuckDBType, Result,
    connection::Context,
    data_chunk::VectorCollection,
    extension::Extension,
    scalar::{ScalarCallbacks, ScalarFunctionBuilder},
    signature::{FunctionDocumentationBuilder, SignatureBuilder},
    types::TimestampValue,
    vector::{Unknown, Vector},
};

use crate::CATEGORY;
use crate::api::now_micros;

struct Now;

impl ScalarCallbacks for Now {
    type BindData = ();
    type InitData = ();

    fn exec(
        &self,
        _context: &Context,
        _bind_data: Option<&Self::BindData>,
        _init_data: Option<&mut Self::InitData>,
        vectors: &mut VectorCollection,
        output: Vector<'_, Unknown>,
    ) -> Result<()> {
        let mut output = output.cast::<TimestampValue>()?;
        let rows = vectors.row_count()?;
        output.set_size(rows)?;
        let mut writer = output.writer()?;
        let now = TimestampValue(now_micros());
        for row in 0..rows {
            writer.set(row, &now)?;
        }
        Ok(())
    }
}

pub fn register(extension: &Extension) -> Result<()> {
    ScalarFunctionBuilder::new(
        "bgpkit_now",
        SignatureBuilder::new()
            .return_type(TimestampValue::logical_type(extension)?)
            .documentation(
                FunctionDocumentationBuilder::new()
                    .description(
                        "Current UTC instant as a zone-less TIMESTAMP, the type since and until take.",
                    )
                    .add_example(
                        "Last hour",
                        "SELECT count(*) FROM bgpkit_search(prefix := '1.1.1.0/24', since := bgpkit_now() - INTERVAL 1 HOUR, until := bgpkit_now())",
                    )
                    .add_category(CATEGORY),
            ),
        Now,
    )
    .register(extension)
}
