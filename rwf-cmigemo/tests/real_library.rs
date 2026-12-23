//! Runs against a real C/Migemo when one is available.
//!
//! The library and dictionary come from `RWF_MIGEMO_LIBRARY` / `RWF_MIGEMO_DICT`,
//! else Debian's `cmigemo` package locations. Without them the test is skipped,
//! unless `RWF_REQUIRE_MIGEMO=1` (set by Linux CI), which turns a skip into a failure.

use rwf_cmigemo::Migemo;
use std::path::PathBuf;

fn real_paths() -> Option<(PathBuf, PathBuf)> {
    let lib = std::env::var_os("RWF_MIGEMO_LIBRARY")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/usr/lib/x86_64-linux-gnu/libmigemo.so.1"));
    let dict = std::env::var_os("RWF_MIGEMO_DICT")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/usr/share/cmigemo/utf-8/migemo-dict"));
    if lib.is_file() && dict.is_file() {
        return Some((lib, dict));
    }
    assert!(
        std::env::var("RWF_REQUIRE_MIGEMO").as_deref() != Ok("1"),
        "RWF_REQUIRE_MIGEMO=1 but no C/Migemo at {lib:?} / {dict:?}"
    );
    eprintln!("skipped: no C/Migemo at {lib:?} / {dict:?}");
    None
}

#[test]
fn queries_a_real_dictionary() {
    let Some((lib, dict)) = real_paths() else {
        return;
    };
    let migemo = Migemo::open(&lib, &dict).unwrap();
    let pattern = migemo.query("nihon").unwrap();
    eprintln!("nihon => {pattern}");
    assert!(pattern.contains("日本"), "{pattern}");
    assert!(pattern.contains("にほ[ん"), "{pattern}");
    // Operators are the ones set for Rust's regex crate.
    assert!(!pattern.contains(r"\s*"), "{pattern}");
    for q in [
        "kensaku", "a", "ka-do", "c++", "file.txt", "[x]", "(a|b)", "<tag>", "1",
    ] {
        let p = migemo.query(q).unwrap();
        eprintln!("{q} => {p}");
    }
}
