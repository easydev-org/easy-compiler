// Sylth (Swift-like) gains collections: list literals `[a, b, c]`, indexing `xs[i]`, and methods
// len/get/first/last/push, lowered to the shared SSA CollOp/Append builtins so the ARC interpreter
// and native AOT agree. Previously Sylth had only Int/Bool/Str/class/struct values.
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
    let path = format!("/tmp/sylth_coll_{}_{}.elf", n, elf.len());
    std::fs::write(&path, &elf).unwrap();
    std::process::Command::new("chmod").arg("+x").arg(&path).status().unwrap();
    let out = std::process::Command::new("timeout").arg("5").arg(&path).output().unwrap();
    let _ = std::fs::remove_file(&path);
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

#[test]
fn list_literal_len_and_index() {
    let src = "func main() { let xs: [Int] = [10, 20, 30]; print(xs.len()); print(xs[1]); }";
    assert_eq!(interp(src)[0..2].to_vec(), vec!["3", "20"]);
    assert_eq!(native(src), "3\n20");

    let src = "func main() { let xs: [Int] = [10, 20, 30]; print(xs.get(2)); print(xs.first()); print(xs.last()); }";
    assert_eq!(interp(src)[0..3].to_vec(), vec!["30", "10", "30"]);
    assert_eq!(native(src), "30\n10\n30");
}

#[test]
fn list_iteration_sum() {
    let src = "func main() { let xs: [Int] = [1, 2, 3, 4]; var i: Int = 0; var s: Int = 0; while i < xs.len() { s = s + xs[i]; i = i + 1; } print(s); }";
    assert_eq!(interp(src)[0], "10");
    assert_eq!(native(src), "10");
}

#[test]
fn list_of_strings() {
    let src = "func main() { let ss: [Str] = [\"ab\", \"cde\"]; print(ss.len()); print(ss[1].len()); print(ss[1].upper()); }";
    assert_eq!(interp(src)[0..3].to_vec(), vec!["2", "3", "CDE"]);
    assert_eq!(native(src), "2\n3\nCDE");
}
