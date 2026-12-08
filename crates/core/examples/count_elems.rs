//! Count the elements bgpkit-parser yields for one MRT file.
//!
//! Used as the reference number for `bgpkit_read_mrt`: both walk the same
//! iterator, so the counts must agree. Usage:
//!
//! ```sh
//! cargo run -p bgpkit-duckdb-core --example count_elems -- tests/fixtures/bview.slice.gz
//! ```

use bgpkit_parser::BgpkitParser;

fn main() {
    let path = match std::env::args().nth(1) {
        Some(path) => path,
        None => {
            eprintln!("usage: count_elems <mrt-file>");
            std::process::exit(2);
        }
    };

    let parser = match BgpkitParser::new(&path) {
        Ok(parser) => parser,
        Err(error) => {
            eprintln!("cannot open {path}: {error}");
            std::process::exit(1);
        }
    };

    let mut count: u64 = 0;
    for _elem in parser.into_elem_iter() {
        count += 1;
    }
    println!("{count}");
}
