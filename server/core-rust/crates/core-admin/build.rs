//! Include only the domains that have landed their actual import plan.
//! Empty module stubs contain just their domain documentation. Never infer
//! column names from Rust source or silently skip a non-empty module.
use std::{env, fs, path::PathBuf};

fn main() {
    let mut registry = String::from("&[\n");
    for domain in [
        "runtime",
        "shared_feishu",
        "feishu",
        "memory",
        "library",
        "cli_sessions",
    ] {
        let path = format!("src/mapping/{domain}/mod.rs");
        println!("cargo:rerun-if-changed={path}");
        let source = fs::read_to_string(path).expect("read domain module");
        let stub = source
            .lines()
            .all(|s| s.trim().is_empty() || s.trim_start().starts_with("//"));
        let tables = if stub {
            "None".into()
        } else {
            format!("Some(crate::mapping::{domain}::TABLES)")
        };
        registry.push_str(&format!("    (\"{domain}\", {tables}),\n"));
    }
    registry.push(']');
    let out = PathBuf::from(env::var_os("OUT_DIR").expect("Cargo output directory"));
    fs::write(out.join("return_domains.rs"), registry).expect("write domain registry");
}
