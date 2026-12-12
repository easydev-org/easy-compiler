// Ruven (Rust-like) first-class closures: a capture-free lambda `|x| expr` bound to a variable
// (`let f: i64 = |x: i64| x * 2;`) is lifted to a top-level function and called indirectly
// (`f(21)`), i.e. real lambda values, not just inline map/filter arguments. Verified on the
// interpreter and native AOT for local binding + call (single and two args).
//
// Known limit: passing a closure *across a function boundary* (a closure parameter invoked inside
// another function) works on the interpreter but not yet on the native backend, which only tracks
// closure targets statically within a function (a documented follow-up).
use easy_lang_compiler::{graphite, ssa, ssa_native};

fn interp(src: &str) -> Vec<String> {
    ssa::Interp::run_program(&graphite::lower_ssa(src).expect("lower")).expect("run")
}

fn native(src: &str) -> String {
    use std::sync::atomic::{AtomicUsize, Ordering};
    static N: AtomicUsize = AtomicUsize::new(0);
    let n = N.fetch_add(1, Ordering::Relaxed);
    let p = graphite::lower_ssa(src).expect("lower");
    let elf = ssa_native::compile_program_elf_for(&p, easy_elf::Target::Linux).expect("elf");
    let path = format!("/tmp/ruven_clo_{}_{}.elf", n, elf.len());
    std::fs::write(&path, &elf).unwrap();
    std::process::Command::new("chmod").arg("+x").arg(&path).status().unwrap();
    let out = std::process::Command::new("timeout").arg("5").arg(&path).output().unwrap();
    let _ = std::fs::remove_file(&path);
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

#[test]
fn closure_assignment_and_call() {
    let src = "fn main() { let f: i64 = |x: i64| x * 2; print(f(21)); }";
    assert_eq!(interp(src), vec!["42"]);
    assert_eq!(native(src), "42");
}

#[test]
fn two_argument_closure() {
    let src = "fn main() { let f: i64 = |a: i64, b: i64| a + b; print(f(20, 22)); }";
    assert_eq!(interp(src), vec!["42"]);
    assert_eq!(native(src), "42");
}

#[test]
fn closure_called_multiple_times() {
    let src = "fn main() { let sq: i64 = |x: i64| x * x; print(sq(6)); print(sq(7)); }";
    assert_eq!(interp(src), vec!["36", "49"]);
    assert_eq!(native(src), "36\n49");
}

#[test]
fn closure_passed_to_function_interpreter() {
    // Crossing a function boundary works on the interpreter (native support is a follow-up).
    let src = "fn apply(g: i64, v: i64) -> i64 { return g(v); }\nfn main() { let f: i64 = |x: i64| x + 1; print(apply(f, 41)); }";
    assert_eq!(interp(src), vec!["42"]);
}
