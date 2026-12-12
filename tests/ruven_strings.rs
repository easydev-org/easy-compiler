// Ruven (Rust-like, ownership) gains method-call syntax + string methods (upper/lower/trim/find/
// replace) wired to the shared SSA builtins — closing the "no method syntax" gap so Ruven's string
// breadth catches up. Verified on the owning interpreter, the SSA pipeline, and native AOT.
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
    let path = format!("/tmp/ruven_str_{}_{}.elf", n, elf.len());
    std::fs::write(&path, &elf).unwrap();
    std::process::Command::new("chmod").arg("+x").arg(&path).status().unwrap();
    let out = std::process::Command::new("timeout").arg("5").arg(&path).output().unwrap();
    let _ = std::fs::remove_file(&path);
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

#[test]
fn ruven_string_case_trim_len() {
    assert_eq!(native("fn main() -> i64 { let s: str = \"hello\"; print(s.upper()); return 0; }"), "HELLO");
    assert_eq!(interp("fn main() -> i64 { let s: str = \"HELLO\"; print(s.lower()); return 0; }"), vec!["hello"]);
    assert_eq!(native("fn main() -> i64 { let s: str = \"  hi  \"; print(s.trim()); return 0; }"), "hi");
    assert_eq!(interp("fn main() -> i64 { let s: str = \"hello\"; print(s.len()); return 0; }"), vec!["5"]);
}

#[test]
fn ruven_string_find_replace() {
    assert_eq!(native("fn main() -> i64 { let s: str = \"hello world\"; print(s.find(\"world\")); return 0; }"), "6");
    assert_eq!(interp("fn main() -> i64 { let s: str = \"hello\"; print(s.find(\"xyz\")); return 0; }"), vec!["-1"]);
    assert_eq!(interp("fn main() -> i64 { let s: str = \"a-b-c\"; print(s.replace(\"-\", \"/\")); return 0; }"), vec!["a/b/c"]);
}
