// Gorn (Go-like) first-class functions: a named function used as a value (`let f = double;`) is a
// closure (function pointer) and can be called indirectly (`f(21)`). Verified on the interpreter
// and native AOT. Go's model is first-class functions (closures via function values), which is what
// this provides; anonymous inline lambdas are covered separately by map/filter/fold.
use easy_lang_compiler::{basalt, ssa, ssa_native};

fn interp(src: &str) -> Vec<String> {
    let p = basalt::to_ssa(src).expect("gorn lower");
    ssa::Interp::run_program(&p).expect("run")
}

fn native(src: &str) -> String {
    use std::sync::atomic::{AtomicUsize, Ordering};
    static N: AtomicUsize = AtomicUsize::new(0);
    let n = N.fetch_add(1, Ordering::Relaxed);
    let p = basalt::to_ssa(src).expect("gorn lower");
    let elf = ssa_native::compile_program_elf_for(&p, easy_elf::Target::Linux).expect("elf");
    let path = format!("/tmp/gorn_clo_{}_{}.elf", n, elf.len());
    std::fs::write(&path, &elf).unwrap();
    std::process::Command::new("chmod").arg("+x").arg(&path).status().unwrap();
    let out = std::process::Command::new("timeout").arg("5").arg(&path).output().unwrap();
    let _ = std::fs::remove_file(&path);
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

#[test]
fn function_value_single_arg() {
    let src = "func double(x) { return x * 2 }\nfunc main() { let f = double; print(f(21)) }";
    assert_eq!(interp(src), vec!["42"]);
    assert_eq!(native(src), "42");
}

#[test]
fn function_value_two_args() {
    let src = "func add(a, b) { return a + b }\nfunc main() { let f = add; print(f(20, 22)) }";
    assert_eq!(interp(src), vec!["42"]);
    assert_eq!(native(src), "42");
}

#[test]
fn function_value_called_multiple_times() {
    let src = "func sq(x) { return x * x }\nfunc main() { let f = sq; print(f(6)); print(f(7)) }";
    assert_eq!(interp(src), vec!["36", "49"]);
    assert_eq!(native(src), "36\n49");
}
