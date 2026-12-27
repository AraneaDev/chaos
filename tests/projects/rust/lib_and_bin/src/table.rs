//! Built into the library and into the program.

pub fn width(columns: u32) -> u32 {
    columns * 8
}

pub fn height(rows: u32) -> u32 {
    rows + 2
}
