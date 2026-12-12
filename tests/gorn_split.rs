// Gorn (Go-like) string split now yields a real list of strings: the result of `s.split(sep)` can be
// indexed (`parts[i]`), measured (`parts.len()`), and chained with string methods
// (`parts[i].len()`, `parts[i].upper()`), on both the interpreter and native AOT. Before this,
// split produced a list whose elements could not be read back as strings (mini_ssa had no
// list-of-str var kind).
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
    let path = format!("/tmp/gorn_split_{}_{}.elf", n, elf.len());
    std::fs::write(&path, &elf).unwrap();
    std::process::Command::new("chmod").arg("+x").arg(&path).status().unwrap();
    let out = std::process::Command::new("timeout").arg("5").arg(&path).output().unwrap();
    let _ = std::fs::remove_file(&path);
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

#[test]
fn split_len_and_index() {
    let src = "func main() { let s = \"a,b,c\"; let parts = s.split(\",\"); print(parts.len()) }";
    assert_eq!(interp(src), vec!["3"]);
    assert_eq!(native(src), "3");

    let src = "func main() { let s = \"hi,there,x\"; let parts = s.split(\",\"); print(parts[1]) }";
    assert_eq!(interp(src), vec!["there"]);
    assert_eq!(native(src), "there");
}

#[test]
fn split_element_string_methods() {
    let src = "func main() { let s = \"hi,there,x\"; let parts = s.split(\",\"); print(parts[1].len()) }";
    assert_eq!(interp(src), vec!["5"]);
    assert_eq!(native(src), "5");

    let src = "func main() { let s = \"hi,there,x\"; let parts = s.split(\",\"); print(parts[1].upper()) }";
    assert_eq!(interp(src), vec!["THERE"]);
    assert_eq!(native(src), "THERE");
}

#[test]
fn split_elements_in_a_loop() {
    // sum of the lengths of the split pieces: "a" + "bb" + "ccc" = 6
    let src = "func main() { let s = \"a,bb,ccc\"; let parts = s.split(\",\"); let i = 0; let t = 0; while i < parts.len() { t = t + parts[i].len(); i = i + 1 } print(t) }";
    assert_eq!(interp(src), vec!["6"]);
    assert_eq!(native(src), "6");
}
