// Sylth (Swift-like) first-class closures: a capture-free closure `{ x in expr }` bound to a variable
// (`let f: Int = { x in x * 2 };`) is lifted to a top-level function and called indirectly (`f(21)`).
// Verified on the ARC interpreter and native AOT (single, two-arg, and repeated calls).
use easy_lang_compiler::{quartz, ssa_native};

fn interp(src: &str) -> Vec<String> {
    quartz::run(src).expect("run")
}

fn native(src: &str) -> String {
    use std::sync::atomic::{AtomicUsize, Ordering};
    static N: AtomicUsize = AtomicUsize::new(0);
    let n = N.fetch_add(1, Ordering::Relaxed);
    let p = quartz::lower_ssa(src).expect("lower");
    let elf = ssa_native::compile_program_elf_for(&p, easy_elf::Target::Linux).expect("elf");
    let path = format!("/tmp/sylth_clo_{}_{}.elf", n, elf.len());
    std::fs::write(&path, &elf).unwrap();
    std::process::Command::new("chmod").arg("+x").arg(&path).status().unwrap();
    let out = std::process::Command::new("timeout").arg("5").arg(&path).output().unwrap();
    let _ = std::fs::remove_file(&path);
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

#[test]
fn closure_assignment_and_call() {
    let src = "func main() { let f: Int = { x in x * 2 }; print(f(21)); }";
    assert_eq!(interp(src)[0], "42");
    assert_eq!(native(src), "42");
}

#[test]
fn two_argument_closure() {
    let src = "func main() { let f: Int = { a, b in a + b }; print(f(20, 22)); }";
    assert_eq!(interp(src)[0], "42");
    assert_eq!(native(src), "42");
}

#[test]
fn closure_called_multiple_times() {
    let src = "func main() { let sq: Int = { x in x * x }; print(sq(6)); print(sq(7)); }";
    assert_eq!(interp(src)[0..2].to_vec(), vec!["36", "49"]);
    assert_eq!(native(src), "36\n49");
}
