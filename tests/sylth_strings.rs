// Sylth (Swift-like ARC/value) gains a real string value model: string literals + length and case/
// trim/find/replace methods, wired through the shared SSA builtins. Previously Sylth's lexer skipped
// string literals entirely ("strings unsupported in this core"); now `str` is a first-class value.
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
    let path = format!("/tmp/sylth_str_{}_{}.elf", n, elf.len());
    std::fs::write(&path, &elf).unwrap();
    std::process::Command::new("chmod").arg("+x").arg(&path).status().unwrap();
    let out = std::process::Command::new("timeout").arg("5").arg(&path).output().unwrap();
    let _ = std::fs::remove_file(&path);
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

#[test]
fn sylth_string_literal_and_print() {
    assert_eq!(interp("func main() { print(\"hello\"); }")[0], "hello");
    assert_eq!(native("func main() { print(\"hello\"); }"), "hello");
}

#[test]
fn sylth_string_methods() {
    assert_eq!(interp("func main() { print(\"hello\".upper()); }")[0], "HELLO");
    assert_eq!(interp("func main() { print(\"HELLO\".lower()); }")[0], "hello");
    assert_eq!(interp("func main() { print(\"  hi  \".trim()); }")[0], "hi");
    assert_eq!(interp("func main() { print(\"hello\".len()); }")[0], "5");
    assert_eq!(interp("func main() { print(\"hello world\".find(\"world\")); }")[0], "6");
    assert_eq!(interp("func main() { print(\"a-b\".replace(\"-\", \"/\")); }")[0], "a/b");
    // and on native AOT
    assert_eq!(native("func main() { print(\"hello\".upper()); }"), "HELLO");
    assert_eq!(native("func main() { print(\"hello world\".find(\"world\")); }"), "6");
}
