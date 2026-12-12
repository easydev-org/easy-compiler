// The ABI descriptor is LANGUAGE-INDEPENDENT: Flint and Jade (a GC language) both produce it through
// the same `library_abi_from_surface` path. This proves the canonical ABI is not Flint/systems-only —
// any family frontend maps its types to the shared `types::Type` and gets version + @size + by-value/
// by-ptr + ownership for free.
fn jade_surface_abi(src: &str) -> easy_lang_compiler::library::LibraryAbi {
    let surface = easy_lang_compiler::jade::abi_surface(src).expect("jade surface");
    easy_lang_compiler::library::library_abi_from_surface(&surface)
}

#[test]
fn jade_language_exports_the_same_abi() {
    let src = "
        struct Point { x: i64, y: i64 }
        fun export_add(a: i64, b: i64) -> i64 { return a + b }
        fun export_distance(p: Point) -> i64 { return p.x + p.y }
        fun helper() -> i64 { return 0 }
        fun main() { print(1) }
    ";
    let abi = jade_surface_abi(src);
    let text = abi.render("jadelib");
    // exported names have the `export_` prefix stripped; non-export fns are excluded
    assert!(text.contains("fn add(a: i64@8 by value, b: i64@8 by value) -> i64@8"), "{}", text);
    // Point is a 16B all-scalar struct -> by value (same small-aggregate rule as Flint)
    assert!(text.contains("fn distance(p: Point@16 by value) -> i64@8"), "{}", text);
    assert!(!text.contains("fn helper"), "non-exported helper must be excluded");
    assert!(!text.contains("fn main"), "main must be excluded");
    // same version handshake as every language
    assert!(text.contains(&format!("abi_version: {}.{}",
        easy_lang_compiler::library::ABI_MAJOR, easy_lang_compiler::library::ABI_MINOR)));
}

#[test]
fn jade_surface_has_no_flint_dependency() {
    // A pure-Jade module with only scalar/struct exports produces a valid surface with exports.
    let src = "fun export_inc(x: i64) -> i64 { return x + 1 }\nfun main() { print(1) }";
    let surf = easy_lang_compiler::jade::abi_surface(src).unwrap();
    assert_eq!(surf.exports.len(), 1);
    assert_eq!(surf.exports[0].name, "inc");
    let abi = easy_lang_compiler::library::library_abi_from_surface(&surf);
    assert!(abi.check_ownership().is_empty(), "scalar-only exports: no leak");
}
