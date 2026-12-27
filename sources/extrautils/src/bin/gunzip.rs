extern crate libflate;

#[path = "../gzip_common.rs"]
mod gzip_common;

fn main() {
    gzip_common::main(gzip_common::Mode::Decompress, "gunzip");
}
