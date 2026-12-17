//! Pin the verbatim Velum core subset embedded in `src/velum/`.

use std::fs;
use std::path::Path;

use probatio::velum::crypto::sha256_hex;

const EXPECTED_FILES: &[(&str, &str)] = &[(
    "crypto.rs",
    "2a776531d786a0f01cc657cc6020f3a1a9c5aa1c97a8e419c0086e1bf50cebfd",
)];

fn normalize_crlf(bytes: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'\r' && i + 1 < bytes.len() && bytes[i + 1] == b'\n' {
            i += 1;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    out
}

#[test]
fn velum_subset_matches_pinned_hashes() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("src/velum");
    for &(name, expected) in EXPECTED_FILES {
        let raw = fs::read(dir.join(name)).unwrap_or_else(|e| panic!("read {name}: {e}"));
        let actual = sha256_hex(&normalize_crlf(&raw));
        assert_eq!(
            actual, expected,
            "src/velum/{name} drifted from pinned Velum core release"
        );
    }
    let mut found: Vec<String> = fs::read_dir(&dir)
        .expect("read src/velum")
        .filter_map(|entry| {
            let path = entry.ok()?.path();
            if path.extension().and_then(|e| e.to_str()) == Some("rs") {
                path.file_name()?.to_str().map(str::to_string)
            } else {
                None
            }
        })
        .collect();
    found.sort();
    assert_eq!(found, vec!["crypto.rs", "mod.rs"]);
}
