// ABI v1 version handshake — the library descriptor carries `abi_version: MAJOR.MINOR`, return
// types are honored (not hard-coded i64), and a host can verify compatibility before linking
// (same data-layout MAJOR required; minor is additive). See docs/abi-v1.md §5/§6.
use easy_lang_compiler::library::{self, ABI_MAJOR, ABI_MINOR, AbiCompatError, AbiTy};

const LIB: &str = "
    struct Counter { n: i64 }
    export fn counter_new() -> i64 { return 0; }
    export fn counter_inc(c: ref Counter, by: i64) -> i64 { c.n = c.n + by; return c.n; }
    export fn counter_ok() -> bool { return true; }
    fn hidden() -> i64 { return 42; }
";

#[test]
fn descriptor_has_version_and_sizes_types() {
    let prog = easy_lang_compiler::frontend::parse(LIB).unwrap();
    let abi = library::library_abi(&prog);
    let text = abi.render("counter");
    // version line present and parseable
    assert!(text.contains(&format!("abi_version: {}.{}", ABI_MAJOR, ABI_MINOR)));
    assert_eq!(library::parse_descriptor_version(&text), Some((ABI_MAJOR, ABI_MINOR)));
    // internal fn excluded; return types honored
    assert!(!text.contains("hidden"));
    assert!(text.contains("fn counter_ok() -> bool@1"), "bool ret @1: {}", text);
    assert!(text.contains("fn counter_inc(c: *Counter@8, by: i64@8) -> i64@8"), "inc sig+size: {}", text);
}

#[test]
fn abi_ty_classifies_return_types() {
    let prog = easy_lang_compiler::frontend::parse(LIB).unwrap();
    let abi = library::library_abi(&prog);
    let ok = abi.functions.iter().find(|f| f.name == "counter_ok").unwrap();
    assert_eq!(ok.ret, AbiTy::Bool);
    let inc = abi.functions.iter().find(|f| f.name == "counter_inc").unwrap();
    assert_eq!(inc.ret, AbiTy::I64);
    assert_eq!(inc.params[0].1, AbiTy::Ptr("Counter".into()));
}

#[test]
fn host_accepts_same_major_and_rejects_different_major() {
    let prog = easy_lang_compiler::frontend::parse(LIB).unwrap();
    let abi = library::library_abi(&prog);
    // host on any minor of the same major is compatible
    assert!(abi.check_compatible(ABI_MAJOR, 0).is_ok());
    assert!(abi.check_compatible(ABI_MAJOR, 7).is_ok());
    // a different major is a hard reject (byte layouts may differ)
    assert_eq!(
        abi.check_compatible(ABI_MAJOR + 1, 0),
        Err(AbiCompatError::MajorMismatch { host: ABI_MAJOR + 1, lib: ABI_MAJOR })
    );
}

#[test]
fn descriptor_carries_per_value_sizes() {
    let prog = easy_lang_compiler::frontend::parse(LIB).unwrap();
    let abi = library::library_abi(&prog);
    let text = abi.render("counter");
    // i64 and Counter{n:i64} are both 8 bytes; bool is 1.
    let sizes = library::parse_descriptor_sizes(&text);
    // counter_inc(c: *Counter@8, by: i64@8) -> i64@8
    assert_eq!(sizes.get("counter_inc"), Some(&vec![8usize, 8, 8]));
    // counter_ok() -> bool@1
    assert_eq!(sizes.get("counter_ok"), Some(&vec![1usize]));
}

#[test]
fn size_drift_is_detected_before_link() {
    // Descriptor from the original Counter { n: i64 }.
    let orig = easy_lang_compiler::frontend::parse(LIB).unwrap();
    let desc = library::library_abi(&orig).render("counter");
    // Same source -> no drift.
    assert!(library::check_size_drift(&desc, &orig).is_empty());
    // A changed struct (adds a field) -> the *Counter param size drifts 8 -> 16.
    let changed_src = "
        struct Counter { n: i64, extra: i64 }
        export fn counter_new() -> i64 { return 0; }
        export fn counter_inc(c: ref Counter, by: i64) -> i64 { c.n = c.n + by; return c.n; }
        export fn counter_ok() -> bool { return true; }
    ";
    let changed = easy_lang_compiler::frontend::parse(changed_src).unwrap();
    let drift = library::check_size_drift(&desc, &changed);
    assert!(!drift.is_empty(), "must detect struct-layout change");
    assert!(drift.iter().any(|d| d.contains("counter_inc") && d.contains("@16")),
            "drift should report 16-byte Counter: {:?}", drift);
}
