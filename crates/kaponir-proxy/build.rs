// The approved Connect release ships with Community, including in offline
// and Docker builds. Refresh with scripts/stage_connect.py after review.
use sha2::{Digest, Sha256};
use std::fmt::Write;
use std::fs;

fn sha256(bytes: &[u8]) -> String {
    let mut hash = String::with_capacity(64);
    for byte in Sha256::digest(bytes) {
        write!(hash, "{byte:02x}").unwrap();
    }
    hash
}

// Both the embedded proxy and the static console use this file order.
// Concatenate byte-for-byte, just like the original include_str! bundles.
fn bundle_screens() {
    println!("cargo:rerun-if-changed=assets/screens.json");
    let manifest: std::collections::BTreeMap<String, Vec<String>> =
        serde_json::from_slice(&fs::read("assets/screens.json").unwrap()).unwrap();
    let out = std::path::PathBuf::from(std::env::var_os("OUT_DIR").unwrap());
    let mut seen = std::collections::HashSet::new();
    assert_eq!(manifest.len(), 2);
    for bundle in ["app", "panel"] {
        let mut contents = String::new();
        let name = format!("{bundle}.js");
        assert_eq!(manifest[bundle].first(), Some(&name));
        for file in &manifest[bundle] {
            assert!(
                file.ends_with(".js") && !file.contains(['/', '\\']) && seen.insert(file),
                "invalid or repeated screen {file}"
            );
            println!("cargo:rerun-if-changed=assets/{file}");
            contents.push_str(&fs::read_to_string(format!("assets/{file}")).unwrap());
        }
        fs::write(out.join(name), contents).unwrap();
    }
}

fn main() {
    bundle_screens();
    println!("cargo:rerun-if-changed=connect-release");
    let pin = fs::read_to_string("connect-release/pin").expect("missing Connect release pin");
    let (version, hash) = pin
        .trim_end()
        .split_once(' ')
        .expect("invalid Connect release pin");
    assert!(
        version.split('.').count() == 3
            && version
                .split('.')
                .all(|part| !part.is_empty() && part.bytes().all(|c| c.is_ascii_digit())),
        "invalid Connect version"
    );
    let sums = fs::read_to_string("connect-release/SHA256SUMS").expect("missing Connect checksums");
    assert_eq!(
        sha256(sums.as_bytes()),
        hash,
        "Connect release pin mismatch"
    );
    println!("cargo:rustc-env=KAPONIR_CONNECT_VERSION={version}");
    println!("cargo:rustc-env=KAPONIR_CONNECT_SUMS_SHA256={hash}");

    let mut verified = String::new();
    for (id, asset, name) in [
        (
            "CHROMIUM",
            "chromium.zip",
            format!("kaponir-connect-chromium-{version}.zip"),
        ),
        (
            "FIREFOX",
            "firefox.zip",
            format!("kaponir-connect-firefox-{version}.zip"),
        ),
        ("CLI", "cli.tgz", format!("kaponir-connect-{version}.tgz")),
    ] {
        let bytes = fs::read(format!("connect-release/{asset}")).expect("missing Connect archive");
        let digest = sha256(&bytes);
        writeln!(verified, "{digest}  {name}").unwrap();
        println!("cargo:rustc-env=KAPONIR_CONNECT_{id}_NAME={name}");
        println!("cargo:rustc-env=KAPONIR_CONNECT_{id}_SHA256={digest}");
    }
    assert_eq!(
        verified, sums,
        "bundled Connect archives do not match the reviewed release"
    );
}
