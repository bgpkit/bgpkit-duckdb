//! The fixture is a contract: the DuckDB extension and `bgpkit-parser` must
//! agree on how many elements it contains. `scripts/e2e.sh` asserts that
//! agreement against a real DuckDB process; this test pins the number so a
//! replaced fixture cannot change it silently.

use std::path::PathBuf;

use bgpkit_parser::BgpkitParser;

fn fixture() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/bview.slice.gz")
}

#[test]
fn fixture_parses_to_the_documented_element_count() {
    let path = fixture();
    let path = path.to_str().expect("fixture path is UTF-8");
    let parser = BgpkitParser::new(path).expect("fixture opens");
    assert_eq!(parser.into_elem_iter().count(), 17_331);
}

#[test]
fn fixture_elements_carry_the_columns_the_table_function_exposes() {
    let path = fixture();
    let path = path.to_str().expect("fixture path is UTF-8");
    let parser = BgpkitParser::new(path).expect("fixture opens");
    let elem = parser
        .into_elem_iter()
        .next()
        .expect("fixture is not empty");

    assert!(elem.timestamp > 1_600_000_000.0);
    assert!(!elem.prefix.to_string().is_empty());
    assert!(!elem.peer_ip.to_string().is_empty());
    assert_ne!(elem.peer_asn.to_u32(), 0);
    assert!(elem.as_path.is_some(), "a RIB element carries an AS path");
}
