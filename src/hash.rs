//! SHA-256 helpers backed by the embedded Velum core (`src/velum/crypto.rs`).
//! Mutant ids use the first 12 hex digits.

pub fn sha256(bytes: &[u8]) -> [u8; 32] {
    crate::velum::crypto::sha256(bytes)
}

pub fn hex12(bytes: &[u8]) -> String {
    hex_prefix(bytes, 12)
}

pub fn sha256_hex(bytes: &[u8]) -> String {
    crate::velum::crypto::sha256_hex(bytes)
}

pub fn hex_prefix(bytes: &[u8], chars: usize) -> String {
    crate::velum::crypto::sha256_hex_prefix(bytes, chars)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sha256_of_empty_and_abc() {
        let empty = sha256(b"");
        assert_eq!(
            empty,
            [
                0xe3, 0xb0, 0xc4, 0x42, 0x98, 0xfc, 0x1c, 0x14, 0x9a, 0xfb, 0xf4, 0xc8, 0x99, 0x6f,
                0xb9, 0x24, 0x27, 0xae, 0x41, 0xe4, 0x64, 0x9b, 0x93, 0x4c, 0xa4, 0x95, 0x99, 0x1b,
                0x78, 0x52, 0xb8, 0x55,
            ]
        );
        assert_eq!(hex12(b"abc"), "ba7816bf8f01");
        assert_eq!(
            sha256_hex(b""),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
    }
}
