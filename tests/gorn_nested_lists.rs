// Gorn (Go-like) nested-list support: a `let` bound to zip()/enumerate() is now tracked as a
// list-of-list, so `z[0]` yields a list and `z[0][1]` reads the inner element; and a list-producing
// method supports DIRECT postfix chaining (`xs.map(..).filter(..)`, `a.zip(b)[0][1]`) instead of
// requiring an intermediate variable. Verified on the interpreter and native AOT.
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
    let path = format!("/tmp/gorn_nested_{}_{}.elf", n, elf.len());
    std::fs::write(&path, &elf).unwrap();
    std::process::Command::new("chmod").arg("+x").arg(&path).status().unwrap();
    let out = std::process::Command::new("timeout").arg("5").arg(&path).output().unwrap();
    let _ = std::fs::remove_file(&path);
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

#[test]
fn zip_inner_elements_readable() {
    let src = "func main() { let a = [1, 2, 3]; let b = [10, 20]; let z = a.zip(b); print(z[0][0]); print(z[0][1]); print(z[1][1]) }";
    assert_eq!(interp(src), vec!["1", "10", "20"]);
    assert_eq!(native(src), "1\n10\n20");
}

#[test]
fn enumerate_inner_elements_readable() {
    let src = "func main() { let xs = [7, 8]; let e = xs.enumerate(); print(e[0][0]); print(e[1][0]); print(e[1][1]) }";
    assert_eq!(interp(src), vec!["0", "1", "8"]);
    assert_eq!(native(src), "0\n1\n8");
}

#[test]
fn direct_method_chaining() {
    let src = "func main() { let xs = [1, 2, 3, 4]; let r = xs.map(|x| x * 10).filter(|y| y > 20); print(r.len()); print(r[0]) }";
    assert_eq!(interp(src), vec!["2", "30"]);
    assert_eq!(native(src), "2\n30");
}

#[test]
fn chain_then_index() {
    // a.zip(b)[0][1] == 10; reversed()[0] == 3
    let src = "func main() { let a = [1, 2, 3]; let b = [10, 20]; print(a.zip(b)[0][1]); print(a.reversed()[0]) }";
    assert_eq!(interp(src), vec!["10", "3"]);
    assert_eq!(native(src), "10\n3");
}
