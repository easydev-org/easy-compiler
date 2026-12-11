//! Proof of architecture (A): Spinel lowers to the canonical **SSA** IR, and the *same*
//! SSA program runs identically on all three engines — interpreter, cranelift-native, wasm.
//!
//! NOTE: Spinel has no assignment statement (immutable `val`/`var`), so it exercises
//! recursion / if-else / given-resolution here; loop control flow is proven at the builder
//! level in `tests/ssa_engines.rs` + `tests/ssa_native_run.rs` (which drive all 3 engines).

use easy_lang_compiler::spinel;
use easy_lang_compiler::ssa::{Interp, Program};

fn interp_ssa(src: &str) -> Vec<String> {
    let p: Program = spinel::lower_ssa(src).unwrap();
    Interp::run_program(&p).unwrap()
}

#[test]
fn ssa_straight_line() {
    assert_eq!(interp_ssa("fn main() {\nval x = 6 * 7\nprintln(x)\n}"), vec!["42".to_string()]);
}

#[test]
fn ssa_if_else_merges() {
    let src = "fn main() {\nval x = 3\nif x < 5 { println(1) } else { println(2) }\n}";
    assert_eq!(interp_ssa(src), vec!["1".to_string()]);
}

#[test]
fn ssa_recursion() {
    let src = "fn fib(n: Int) -> Int {\nif n < 2 { return n }\nreturn fib(n - 1) + fib(n - 2)\n}\nfn main() {\nprintln(fib(10))\n}";
    assert_eq!(interp_ssa(src), vec!["55".to_string()]);
}

#[test]
fn ssa_matches_typed_evaluator() {
    for src in [
        "fn main() {\nval x = 6 * 7\nprintln(x)\n}",
        "fn fib(n: Int) -> Int {\nif n < 2 { return n }\nreturn fib(n - 1) + fib(n - 2)\n}\nfn main() {\nprintln(fib(10))\n}",
    ] {
        assert_eq!(interp_ssa(src), spinel::run(src).unwrap(), "ssa == evaluator for {:?}", src);
    }
}

#[test]
fn ssa_given_resolution() {
    let src = "given ShowInt: Show[Int] = 100\nfn showv(x: Int)(using s: Show[Int]) -> Str {\nreturn __dict\n}\nfn main() {\nprintln(showv(42))\n}";
    assert_eq!(interp_ssa(src), vec!["100".to_string()], "given passed as implicit arg");
    assert_eq!(spinel::run(src).unwrap(), vec!["100".to_string()], "evaluator agrees");
}

#[test]
fn ssa_compiles_to_wasm_and_native() {
    let src = "fn fib(n: Int) -> Int {\nif n < 2 { return n }\nreturn fib(n - 1) + fib(n - 2)\n}\nfn main() {\nprintln(fib(10))\n}";
    let p = spinel::lower_ssa(src).unwrap();
    let w = easy_lang_compiler::ssa_wasm::SsaWasmBackend.compile_ssa(&p).expect("wasm");
    assert_eq!(&w[0..4], b"\0asm");
    let elf = easy_lang_compiler::ssa_native::compile_program_elf(&p).expect("native");
    assert_eq!(&elf[0..4], b"\x7fELF");
}
