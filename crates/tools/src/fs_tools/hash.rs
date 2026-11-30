use qioqio_core::fnv1a_hex;

pub const LINE_HASH_LEN: usize = 6;

pub fn compute_line_hash(line: &str) -> String {
    let hex = fnv1a_hex(line.as_bytes());
    hex[..LINE_HASH_LEN].to_owned()
}
