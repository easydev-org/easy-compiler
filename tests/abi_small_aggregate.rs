// Small-aggregate by-value rule (docs/abi-v1.md §5): a struct whose canonical size is <= 16B AND all
// fields are scalar is passed BY VALUE (register parity with the C ABI / SysV small-aggregate class);
// larger structs, aggregate-containing structs, and `ref T` are passed BY POINTER. This is additive:
// it changes only the calling-convention choice, never any data-layout byte.
use easy_lang_compiler::abi::{self, Passing};
use easy_lang_compiler::types::TypeEnv;

#[test]
fn passing_classification() {
    let env = easy_lang_compiler::schema::parse(
        "struct Small { a: i64, b: i64 } struct Big { a: i64, b: i64, c: i64 } \
         struct Mixed { a: i64, s: str } enum E { P, Q }").unwrap();
    // 16B, all-scalar -> by value
    assert_eq!(abi::passing(&env, &easy_lang_compiler::types::Type::Named("Small".into())), Passing::ByValue);
    // 24B -> by pointer
    assert_eq!(abi::passing(&env, &easy_lang_compiler::types::Type::Named("Big".into())), Passing::ByRef);
    // contains a str field (2-word, not "scalar") -> by pointer
    assert_eq!(abi::passing(&env, &easy_lang_compiler::types::Type::Named("Mixed".into())), Passing::ByRef);
    // scalars / enum / str by value
    assert_eq!(abi::passing(&env, &easy_lang_compiler::types::Type::I64), Passing::ByValue);
    assert_eq!(abi::passing(&env, &easy_lang_compiler::types::Type::Named("E".into())), Passing::ByValue);
    assert_eq!(abi::passing(&env, &easy_lang_compiler::types::Type::Str), Passing::ByValue);
}

#[test]
fn descriptor_shows_by_value_vs_ptr() {
    let src = "
        struct Small { a: i64, b: i64 }
        struct Big { a: i64, b: i64, c: i64 }
        export fn take_small(s: Small) -> i64 { return s.a + s.b; }
        export fn take_big(b: Big) -> i64 { return b.a; }
        export fn take_ref(r: ref Small) -> i64 { return r.a; }
    ";
    let p = easy_lang_compiler::frontend::parse(src).unwrap();
    let text = easy_lang_compiler::library::library_abi(&p).render("agg");
    // small scalar struct: by value, no pointer sigil
    assert!(text.contains("take_small(s: Small@16 by value)"), "{}", text);
    // big struct: by pointer
    assert!(text.contains("take_big(b: *Big@24 by ptr)"), "{}", text);
    // ref: by pointer even though the struct is small
    assert!(text.contains("take_ref(r: *Small@16 by ptr)"), "{}", text);
}

#[test]
fn data_layout_is_unchanged_by_passing() {
    // The passing class must not alter the memory layout: Small is still 16 bytes either way.
    let env = easy_lang_compiler::schema::parse("struct Small { a: i64, b: i64 }").unwrap();
    let l = abi::layout_of(&env, &easy_lang_compiler::types::Type::Named("Small".into())).unwrap();
    assert_eq!((l.size, l.align), (16, 8));
    assert_eq!(abi::SMALL_AGGREGATE_MAX, 16);
}
