// Test-first boundary checks for roster::row_fits_wire. The row has an
// 8-byte message header, five uint/object words and five string length words
// (48 bytes), followed by five individually aligned UTF-8/C-string payloads.
use super::roster::row_fits_wire;

#[test]
fn roster_wire_row_fits_exact_message_limit_but_not_next_word() {
    let at_limit = "x".repeat(4031);
    let over_limit = "x".repeat(4032);
    // 48 + round_up(4031+1,4) + 4*4 == 4096.
    assert!(row_fits_wire([&at_limit, "", "", "", ""]));
    // One more byte crosses the alignment boundary: 4100.
    assert!(!row_fits_wire([&over_limit, "", "", "", ""]));
    assert!(row_fits_wire(["", "", "", "", ""]));
}

#[test]
fn roster_wire_aligns_each_utf8_string_in_bytes_without_truncation() {
    let largest = "x".repeat(4031);
    // A three-byte UTF-8 string still takes a single aligned word with its
    // trailing NUL. A four-byte string takes two, exceeding the limit.
    assert!(row_fits_wire([&largest, "éx", "", "", ""]));
    assert!(!row_fits_wire([&largest, "éé", "", "", ""]));
    let multibyte_at_limit = "é".repeat(2015) + "x";
    let multibyte_over_limit = "é".repeat(2016);
    assert!(row_fits_wire(["", "", "", &multibyte_at_limit, ""]));
    assert!(!row_fits_wire(["", "", "", &multibyte_over_limit, ""]));
    assert!(!row_fits_wire(["", "not\0a wire string", "", "", ""]));
}
