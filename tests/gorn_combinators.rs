// Gorn (Go-like) collection combinators: distinct/take/drop/zip/enumerate, aligned with the other
// core languages, wired to the shared SSA builtins + inline loops so interpreter and native AOT
// agree. (Gorn's untyped IR does not yet track list-of-list element types, so zip/enumerate results
// are covered here via len(); reading a pair's inner element is a documented follow-up.)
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
    let path = format!("/tmp/gorn_comb_{}_{}.elf", n, elf.len());
    std::fs::write(&path, &elf).unwrap();
    std::process::Command::new("chmod").arg("+x").arg(&path).status().unwrap();
    let out = std::process::Command::new("timeout").arg("5").arg(&path).output().unwrap();
    let _ = std::fs::remove_file(&path);
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

#[test]
fn distinct_dedups() {
    let src = "func main() { let xs = [1, 2, 2, 3, 1]; let d = xs.distinct(); print(d.len()); print(d[0]); print(d[2]) }";
    assert_eq!(interp(src), vec!["3", "1", "3"]);
    assert_eq!(native(src), "3\n1\n3");
}

#[test]
fn take_and_drop() {
    let src = "func main() { let xs = [10, 20, 30, 40]; let t = xs.take(2); print(t.len()); print(t[1]) }";
    assert_eq!(interp(src), vec!["2", "20"]);
    assert_eq!(native(src), "2\n20");

    let src = "func main() { let xs = [10, 20, 30, 40]; let d = xs.drop(2); print(d.len()); print(d[0]) }";
    assert_eq!(interp(src), vec!["2", "30"]);
    assert_eq!(native(src), "2\n30");
}

#[test]
fn zip_and_enumerate() {
    let src = "func main() { let a = [1, 2, 3]; let b = [10, 20]; let z = a.zip(b); print(z.len()); print(z[0][1]) }";
    assert_eq!(interp(src), vec!["2", "10"]);
    assert_eq!(native(src), "2\n10");

    let src = "func main() { let xs = [7, 8]; let e = xs.enumerate(); print(e.len()); print(e[1][0]) }";
    assert_eq!(interp(src), vec!["2", "1"]);
    assert_eq!(native(src), "2\n1");
}
