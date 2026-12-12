// ABI ownership pairing (docs/abi-v1.md §5): an export that returns a heap buffer by pointer (a
// struct value / fixed array) hands ownership across the boundary and MUST have a paired free export
// (`free` / `free_bytes` / `free_*` taking a pointer, returning a scalar). A `ref T` return is a
// borrowed pointer (caller does not own) and is NOT flagged. Scalars/handles are caller-owned.
use easy_lang_compiler::library;

#[test]
fn paired_free_passes() {
    let src = "
        struct Buf { n: i64 }
        export fn make_buf() -> Buf { let b: Buf; b.n = 0; return b; }
        export fn free_buf(b: ref Buf) -> i64 { return 0; }
    ";
    let p = easy_lang_compiler::frontend::parse(src).unwrap();
    assert!(library::check_ownership(&p).is_empty(), "owned buffer + paired free must pass");
}

#[test]
fn leaking_buffer_return_is_rejected() {
    let src = "
        struct Buf { n: i64 }
        export fn make_buf() -> Buf { let b: Buf; b.n = 0; return b; }
        export fn use_buf(b: ref Buf) -> i64 { return b.n; }
    ";
    let p = easy_lang_compiler::frontend::parse(src).unwrap();
    let leaks = library::check_ownership(&p);
    assert_eq!(leaks, vec!["make_buf".to_string()], "the buffer-returning export leaks");
}

#[test]
fn scalar_and_handle_returns_need_no_free() {
    let src = "export fn new_handle() -> i64 { return 0; } export fn ok() -> bool { return true; }";
    let p = easy_lang_compiler::frontend::parse(src).unwrap();
    assert!(library::check_ownership(&p).is_empty());
}

#[test]
fn borrowed_ref_return_is_not_owned() {
    // returning `ref T` is a borrow, not an owned heap buffer -> no free needed.
    let src = "struct B { n: i64 } export fn peek(b: ref B) -> ref B { return b; }";
    let p = easy_lang_compiler::frontend::parse(src).unwrap();
    assert!(library::check_ownership(&p).is_empty());
    // and it is not classified as a buffer return
    assert!(library::library_abi(&p).functions.iter().all(|f| !f.returns_buffer));
}

#[test]
fn handle_return_requires_paired_release() {
    // An opaque handle hands a live module-owned object across the boundary; it must be releasable.
    let ok = "export fn make_obj() -> handle { return 0; } export fn release_obj(h: handle) -> i64 { return 0; }";
    let p = easy_lang_compiler::frontend::parse(ok).unwrap();
    assert!(library::check_ownership(&p).is_empty(), "handle + release passes");

    let leak = "export fn make_obj() -> handle { return 0; } export fn use_obj(h: handle) -> i64 { return 0; }";
    let p2 = easy_lang_compiler::frontend::parse(leak).unwrap();
    assert_eq!(library::check_ownership(&p2), vec!["make_obj".to_string()], "handle with no release is a leak");
}

#[test]
fn handle_is_not_a_raw_buffer_return() {
    // A handle return is a u64 id, released via release_*; it must not also demand free_bytes.
    let p = easy_lang_compiler::frontend::parse(
        "export fn make_obj() -> handle { return 0; } export fn release_obj(h: handle) -> i64 { return 0; }").unwrap();
    let abi = library::library_abi(&p);
    let mk = abi.functions.iter().find(|f| f.name == "make_obj").unwrap();
    assert!(mk.returns_handle);
    assert!(!mk.returns_buffer);
    assert_eq!(mk.ret_size, 8);
}
