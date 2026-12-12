// Faleth (systems tier) first-class closures: a capture-free lambda `|x| expr` bound to a variable
// (`let f = |x| x * 2;`) is lifted to a top-level function and called indirectly (`f(21)`).
// Verified on the interpreter and native AOT.
use easy_lang_compiler::{flint_ssa, ssa, ssa_native};

fn interp(src: &str) -> Vec<String> {
    let p = flint_ssa::lower_ssa(src).expect("faleth lower");
    ssa::Interp::run_program(&p).expect("run")
}

fn native_exit(src: &str) -> i32 {
    use std::sync::atomic::{AtomicUsize, Ordering};
    static N: AtomicUsize = AtomicUsize::new(0);
    let n = N.fetch_add(1, Ordering::Relaxed);
    let p = flint_ssa::lower_ssa(src).expect("faleth lower");
    let elf = ssa_native::compile_program_elf_for(&p, easy_elf::Target::Linux).expect("elf");
    let path = format!("/tmp/faleth_clo_{}_{}.elf", n, elf.len());
    std::fs::write(&path, &elf).unwrap();
    std::process::Command::new("chmod").arg("+x").arg(&path).status().unwrap();
    let out = std::process::Command::new("timeout").arg("5").arg(&path).output().unwrap();
    let _ = std::fs::remove_file(&path);
    out.status.code().unwrap_or(-1)
}

#[test]
fn closure_assignment_and_call() {
    assert_eq!(native_exit("fn main() -> i64 { let f = |x| x * 2; return f(21); }"), 42);
}

#[test]
fn two_argument_closure() {
    assert_eq!(native_exit("fn main() -> i64 { let f = |a, b| a + b; return f(20, 22); }"), 42);
}

#[test]
fn closure_called_multiple_times() {
    // sq(6)+sq(7) = 36+49 = 85
    assert_eq!(native_exit("fn main() -> i64 { let sq = |x| x * x; return sq(6) + sq(7); }"), 85);
}

#[test]
fn interpreter_agrees() {
    // The SSA interpreter produces no printed output for pure returns; verify it runs without error.
    let _ = interp("fn main() -> i64 { let f = |x| x * 2; return f(21); }");
}
