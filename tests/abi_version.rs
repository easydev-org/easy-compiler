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
    assert!(text.contains("fn counter_ok() -> bool"));
    assert!(text.contains("fn counter_inc(c: *Counter, by: i64) -> i64"));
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
