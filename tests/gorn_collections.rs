// Gorn (Go-like) collections: list literals `[a, b, c]`, indexing `xs[i]`, and methods
// len/get/first/last/sum/min/max/contains/indexOf/reversed, lowered to the shared SSA
// CollOp/Builtin ops so the interpreter and native AOT agree. Previously Gorn only had
// numeric vec(n) arrays, not first-class lists.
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
    let path = format!("/tmp/gorn_coll_{}_{}.elf", n, elf.len());
    std::fs::write(&path, &elf).unwrap();
    std::process::Command::new("chmod").arg("+x").arg(&path).status().unwrap();
    let out = std::process::Command::new("timeout").arg("5").arg(&path).output().unwrap();
    let _ = std::fs::remove_file(&path);
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

#[test]
fn list_literal_len_and_index() {
    let src = "func main() { let xs = [10, 20, 30]; print(xs.len()); print(xs[1]) }";
    assert_eq!(interp(src), vec!["3", "20"]);
    assert_eq!(native(src), "3\n20");

    let src = "func main() { let xs = [10, 20, 30]; print(xs.first()); print(xs.last()) }";
    assert_eq!(interp(src), vec!["10", "30"]);
    assert_eq!(native(src), "10\n30");
}

#[test]
fn numeric_aggregates() {
    let src = "func main() { let xs = [1, 2, 3, 4]; print(xs.sum()) }";
    assert_eq!(interp(src), vec!["10"]);
    assert_eq!(native(src), "10");

    let src = "func main() { let xs = [5, 2, 9, 1]; print(xs.min()); print(xs.max()) }";
    assert_eq!(interp(src), vec!["1", "9"]);
    assert_eq!(native(src), "1\n9");
}

#[test]
fn membership_and_search() {
    let src = "func main() { let xs = [5, 2, 9]; print(xs.contains(9)); print(xs.contains(7)); print(xs.indexOf(2)) }";
    assert_eq!(interp(src), vec!["true", "false", "1"]);
    assert_eq!(native(src), "1\n0\n1");
}

#[test]
fn reversed_list() {
    let src = "func main() { let xs = [1, 2, 3]; let r = xs.reversed(); print(r[0]); print(r[2]) }";
    assert_eq!(interp(src), vec!["3", "1"]);
    assert_eq!(native(src), "3\n1");
}

#[test]
fn list_of_strings_and_split() {
    // A split result is a real list flushed with string elements (the earlier list-of-str work).
    let src = "func main() { let s = \"a,bb,ccc\"; let parts = s.split(\",\"); print(parts.len()); print(parts[2].len()) }";
    assert_eq!(interp(src), vec!["3", "3"]);
    assert_eq!(native(src), "3\n3");
}
