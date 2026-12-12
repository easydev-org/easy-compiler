// Cross-language ABI consistency: the SAME signature expressed in Flint, Jade, Graphite and Quartz
// must yield an IDENTICAL ABI function (name, param types by value/ptr, sizes, return). This is the
// final acceptance of "one ABI, many languages" — systems, GC, ownership and ARC languages all lower
// onto the same canonical descriptor via `library_abi_from_surface`.
use easy_lang_compiler::library::{library_abi, library_abi_from_surface, AbiFn, LibraryAbi};

fn flint_abi(src: &str) -> LibraryAbi {
    library_abi(&easy_lang_compiler::frontend::parse(src).expect("flint parse"))
}
fn jade_abi(src: &str) -> LibraryAbi {
    library_abi_from_surface(&easy_lang_compiler::jade::abi_surface(src).expect("jade surface"))
}
fn graphite_abi(src: &str) -> LibraryAbi {
    library_abi_from_surface(&easy_lang_compiler::graphite::abi_surface(src).expect("graphite surface"))
}
fn gorn_abi(src: &str) -> LibraryAbi {
    library_abi_from_surface(&easy_lang_compiler::basalt::abi_surface(src).expect("gorn surface"))
}
fn quartz_abi(src: &str) -> LibraryAbi {
    library_abi_from_surface(&easy_lang_compiler::quartz::abi_surface(src).expect("quartz surface"))
}

fn find<'a>(abi: &'a LibraryAbi, name: &str) -> &'a AbiFn {
    abi.functions.iter().find(|f| f.name == name).unwrap_or_else(|| panic!("{} not exported", name))
}

#[test]
fn same_signature_identical_across_four_languages() {
    // Flint:  export fn add(a: i64, b: i64) -> i64
    // Jade:   fun export_add(a: i64, b: i64) -> i64
    // Graphite: fn export_add(a: i64, b: i64) -> i64
    // Quartz: func export_add(a: Int, b: Int) -> Int
    let flint = flint_abi("export fn add(a: i64, b: i64) -> i64 { return a + b; }\nfn main() -> i64 { return 0; }");
    let jade = jade_abi("fun export_add(a: i64, b: i64) -> i64 { return a + b }\nfun main() { print(1) }");
    let graphite = graphite_abi("fn export_add(a: i64, b: i64) -> i64 { return a + b; }\nfn main() -> i64 { return 0; }");
    let quartz = quartz_abi("func export_add(a: Int, b: Int) -> Int { return a + b; }\nfunc main() { print(1); }");
    let gorn = gorn_abi("func export_add(a: i64, b: i64) -> i64 { return a + b }\nfunc main() -> i64 { return 0 }");

    let f = find(&flint, "add");
    for (lang, abi) in [("jade", &jade), ("graphite", &graphite), ("quartz", &quartz), ("gorn", &gorn)] {
        let g = find(abi, "add");
        assert_eq!(g, f, "{} `add` ABI must be byte-identical to Flint's:\n  flint={:?}\n  {}={:?}", lang, f, lang, g);
    }
    // and concretely: two i64 by value in, i64 out, all 8 bytes.
    assert_eq!(f.params, vec![("a".to_string(), easy_lang_compiler::library::AbiTy::I64),
                              ("b".to_string(), easy_lang_compiler::library::AbiTy::I64)]);
    assert_eq!(f.param_sizes, vec![8, 8]);
    assert_eq!(f.ret_size, 8);
}

#[test]
fn all_four_agree_on_version_and_ownership() {
    let srcs = [
        flint_abi("export fn f() -> i64 { return 0; }\nfn main() -> i64 { return 0; }"),
        jade_abi("fun export_f() -> i64 { return 0 }\nfun main() { print(1) }"),
        graphite_abi("fn export_f() -> i64 { return 0; }\nfn main() -> i64 { return 0; }"),
        quartz_abi("func export_f() -> Int { return 0; }\nfunc main() { print(1); }"),
    ];
    let (maj, min) = (easy_lang_compiler::library::ABI_MAJOR, easy_lang_compiler::library::ABI_MINOR);
    for abi in &srcs {
        assert_eq!((abi.major, abi.minor), (maj, min), "same abi_version everywhere");
        assert!(abi.check_ownership().is_empty(), "scalar export -> no ownership leak");
    }
}
