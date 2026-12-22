//! Build script: hashes js/musickit_runtime.js into TONEARM_RUNTIME_HASH so
//! the embedded runtime and the CDP hash probe can never drift apart.

use std::fs;
use std::path::Path;

/// FNV-1a 64-bit hash of `bytes`.
fn fnv1a_64(bytes: &[u8]) -> u64 {
    const OFFSET: u64 = 0xcbf2_9ce4_8422_2325;
    const PRIME: u64 = 0x0000_0100_0000_01b3;
    let mut hash = OFFSET;
    for b in bytes {
        hash ^= u64::from(*b);
        hash = hash.wrapping_mul(PRIME);
    }
    hash
}

fn main() {
    println!("cargo:rerun-if-changed=js/musickit_runtime.js");
    let path = Path::new("js/musickit_runtime.js");
    let bytes = match fs::read(path) {
        Ok(b) => b,
        Err(e) => {
            println!("cargo:warning=could not read {}: {e}", path.display());
            println!("cargo:rustc-env=TONEARM_RUNTIME_HASH=0000000000000000");
            return;
        }
    };
    println!(
        "cargo:rustc-env=TONEARM_RUNTIME_HASH={:016x}",
        fnv1a_64(&bytes)
    );
}
