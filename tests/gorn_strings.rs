// Gorn (Go-like) string methods — the shared SSA string builtins (upper/lower/trim/find/replace/split)
// exposed on Gorn's surface, so its stdlib breadth catches up. Verified on the interpreter and native
// AOT (same B:: builtins as every language).
use easy_lang_compiler::{basalt, ssa, ssa_native};

fn run_interp(src: &str) -> Vec<String> {
    let p = basalt::to_ssa(src).expect("gorn lower");
    ssa::Interp::run_program(&p).expect("run")
}

fn run_native(src: &str) -> String {
    use std::sync::atomic::{AtomicUsize, Ordering};
    static N: AtomicUsize = AtomicUsize::new(0);
    let n = N.fetch_add(1, Ordering::Relaxed);
    let p = basalt::to_ssa(src).expect("gorn lower");
    let elf = ssa_native::compile_program_elf_for(&p, easy_elf::Target::Linux).expect("elf");
    let path = format!("/tmp/gorn_str_{}_{}.elf", n, elf.len());
    std::fs::write(&path, &elf).unwrap();
    std::process::Command::new("chmod").arg("+x").arg(&path).status().unwrap();
    let out = std::process::Command::new("timeout").arg("5").arg(&path).output().unwrap();
    let _ = std::fs::remove_file(&path);
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

#[test]
fn string_case_and_trim() {
    assert_eq!(run_interp("func main() { let s = \"hello\"; print(s.upper()) }"), vec!["HELLO"]);
    assert_eq!(run_interp("func main() { let s = \"HELLO\"; print(s.lower()) }"), vec!["hello"]);
    assert_eq!(run_interp("func main() { let s = \"  hi  \"; print(s.trim()) }"), vec!["hi"]);
    assert_eq!(run_native("func main() { let s = \"hello\"; print(s.upper()) }"), "HELLO");
    assert_eq!(run_native("func main() { let s = \"  hi  \"; print(s.trim()) }"), "hi");
}

#[test]
fn string_find_and_replace() {
    assert_eq!(run_interp("func main() { let s = \"hello world\"; print(s.find(\"world\")) }"), vec!["6"]);
    assert_eq!(run_interp("func main() { let s = \"hello\"; print(s.find(\"xyz\")) }"), vec!["-1"]);
    assert_eq!(run_interp("func main() { let s = \"a-b-c\"; print(s.replace(\"-\", \"/\")) }"), vec!["a/b/c"]);
    assert_eq!(run_native("func main() { let s = \"hello world\"; print(s.find(\"world\")) }"), "6");
}
