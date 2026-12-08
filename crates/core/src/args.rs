//! Reading named-only SQL arguments.
//!
//! Both table functions take named-only parameters with defaults. DuckDB may
//! fill omitted defaults into the call site or leave them out entirely, so a
//! missing argument and an argument that is SQL NULL both mean "use the
//! default here". A non-constant argument is rejected: both functions resolve
//! their whole query at bind time, before any rows exist to evaluate against.

use duckdb_neo::{Result, bind_arguments::BindArguments, error::Error, types::TimestampValue};

use crate::api::{self, message_time};

/// A `VARCHAR` argument. `Ok(None)` means omitted or NULL.
pub fn text(arguments: &BindArguments<'_>, name: &str) -> Result<Option<String>> {
    let Some(argument) = arguments.arg_by_name(name)? else {
        return Ok(None);
    };
    match argument.resolved_value::<String>()? {
        None => Err(not_constant(name)),
        Some(None) => Ok(None),
        Some(Some(value)) => Ok(Some(value)),
    }
}

/// A `BIGINT` argument.
pub fn integer(arguments: &BindArguments<'_>, name: &str) -> Result<Option<i64>> {
    let Some(argument) = arguments.arg_by_name(name)? else {
        return Ok(None);
    };
    match argument.resolved_value::<i64>()? {
        None => Err(not_constant(name)),
        Some(None) => Ok(None),
        Some(Some(value)) => Ok(Some(value)),
    }
}

/// A `BOOLEAN` argument.
pub fn boolean(arguments: &BindArguments<'_>, name: &str) -> Result<Option<bool>> {
    let Some(argument) = arguments.arg_by_name(name)? else {
        return Ok(None);
    };
    match argument.resolved_value::<bool>()? {
        None => Err(not_constant(name)),
        Some(None) => Ok(None),
        Some(Some(value)) => Ok(Some(value)),
    }
}

/// A `TIMESTAMP` argument, returned as microseconds since the Unix epoch.
///
/// The parameter is the zone-less type on purpose. With `TIMESTAMPTZ`, a literal
/// such as '2026-12-08 15:00:00' would be read in the session time zone, so a
/// reader who meant UTC would get a silently shifted window. Requiring a plain
/// TIMESTAMP makes the zone explicit at the call site: either a literal that is
/// already UTC, or `now() AT TIME ZONE 'UTC' - INTERVAL 1 HOUR`. A TIMESTAMPTZ
/// argument is refused by the binder, which is the loud failure we want.
pub fn timestamp(arguments: &BindArguments<'_>, name: &str) -> Result<Option<i64>> {
    let Some(argument) = arguments.arg_by_name(name)? else {
        return Ok(None);
    };
    match argument.resolved_value::<TimestampValue>()? {
        None => Err(not_constant(name)),
        Some(None) => Ok(None),
        Some(Some(value)) => Ok(Some(value.0)),
    }
}

fn not_constant(name: &str) -> Error {
    Error::invalid_input(format!(
        "bgpkit: argument {name} must be a constant; pass a literal or a parameter"
    ))
}

/// Default window length when `since` is NULL and `until` is NULL or given:
/// one hour. A NULL `until` is "now", a NULL `since` is one hour before it.
pub const DEFAULT_WINDOW_MICROS: i64 = 3_600 * 1_000_000;

/// Resolve the time window. `until` defaults to now, `since` to one hour
/// before `until`; the result is inclusive at both ends.
pub fn resolve_window(since: Option<i64>, until: Option<i64>) -> Result<(i64, i64)> {
    let now = api::now_micros();
    let until = until.unwrap_or(now);
    let since = since.unwrap_or(until - DEFAULT_WINDOW_MICROS);
    if since >= until {
        return Err(Error::invalid_input(format!(
            "bgpkit: since ({}) must be earlier than until ({}); the window is [since, until]",
            message_time(since),
            message_time(until)
        )));
    }
    Ok((since, until))
}

/// `data_type` is a closed set on the API; reject a typo at bind time instead of
/// turning it into an empty listing.
pub fn check_data_type(data_type: &str) -> Result<()> {
    match data_type {
        "updates" | "rib" => Ok(()),
        other => Err(Error::invalid_input(format!(
            "bgpkit: data_type must be 'updates' or 'rib', got '{other}'"
        ))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_null_since_is_one_hour_before_until() {
        let until = 10 * DEFAULT_WINDOW_MICROS;
        let (since, resolved_until) = resolve_window(None, Some(until)).expect("valid window");
        assert_eq!(resolved_until, until);
        assert_eq!(since, until - DEFAULT_WINDOW_MICROS);
    }

    #[test]
    fn a_null_until_is_now() {
        let before = api::now_micros();
        let (since, until) = resolve_window(None, None).expect("valid window");
        let after = api::now_micros();
        assert!((before..=after).contains(&until));
        assert_eq!(until - since, DEFAULT_WINDOW_MICROS);
    }

    #[test]
    fn an_empty_window_is_an_error() {
        let error = resolve_window(Some(10), Some(10)).expect_err("empty window");
        assert!(error.to_string().contains("must be earlier than"));
    }

    #[test]
    fn data_type_is_a_closed_set() {
        assert!(check_data_type("updates").is_ok());
        assert!(check_data_type("rib").is_ok());
        assert!(check_data_type("update").is_err());
    }
}
