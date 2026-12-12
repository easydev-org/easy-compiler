// Kael (Kotlin-like) calls a Faleth (systems) `export fn`, linked into ONE static ELF. This is the
// in-process typed boundary (docs/language-comparison.md §6): the Kael side lowers to SSA with an
// unresolved CallExtern; `Program::link` binds it to the Faleth export; one direct-call binary.
use easy_lang_compiler::{jade, flint_ssa, ssa_native};
use easy_elf::Target;

fn run(src: &str, lib_src: &str) -> i32 {
    use std::sync::atomic::{AtomicUsize, Ordering};
    static N: AtomicUsize = AtomicUsize::new(0);
    let n = N.fetch_add(1, Ordering::Relaxed);
    let mut app = jade::lower_ssa(src).expect("kael lower");
    let lib = flint_ssa::lower_ssa(lib_src).expect("faleth lower");
    app.link("", lib).expect("link");
    let elf = ssa_native::compile_program_elf_for(&app, Target::Linux).expect("elf");
    let path = format!("/tmp/kael_faleth_{}_{}.elf", n, elf.len());
    std::fs::write(&path, &elf).unwrap();
    std::process::Command::new("chmod").arg("+x").arg(&path).status().unwrap();
    let st = std::process::Command::new("timeout").arg("5").arg(&path).status().unwrap();
    let _ = std::fs::remove_file(&path);
    st.code().unwrap_or(-1)
}

const LIB: &str = "export fn twice(x: i64) -> i64 { return x * 2; }\nexport fn add3(a: i64, b: i64, c: i64) -> i64 { return a + b + c; }\n";

#[test]
fn kael_calls_faleth_export_in_one_elf() {
    assert_eq!(run("fun main() -> i64 { return twice(21) }", LIB), 42, "Kael -> Faleth twice(21)=42");
    assert_eq!(run("fun main() -> i64 { return add3(10, 20, 12) }", LIB), 42, "Kael -> Faleth add3=42");
}
