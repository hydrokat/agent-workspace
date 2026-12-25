//! `TANDEM_EMBED_AGENT=<folder>` puts the built agent script from that folder
//! into the executable, as release builds do.

use std::path::PathBuf;

fn main() {
    println!("cargo:rerun-if-env-changed=TANDEM_EMBED_AGENT");
    println!("cargo:rustc-check-cfg=cfg(embed_agent)");
    let Ok(folder) = std::env::var("TANDEM_EMBED_AGENT") else {
        return;
    };
    if folder.is_empty() {
        return;
    }
    let root = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").unwrap_or_default());
    let script = root.join(folder).join("tandem-agent.js");
    assert!(
        script.is_file(),
        "TANDEM_EMBED_AGENT: {} is missing",
        script.display()
    );
    println!("cargo:rerun-if-changed={}", script.display());
    println!("cargo:rerun-if-changed=sidecar/package.json");
    println!("cargo:rerun-if-changed=sidecar/bun.lock");
    println!("cargo:rustc-env=TANDEM_AGENT_SCRIPT={}", script.display());
    println!("cargo:rustc-cfg=embed_agent");
}
