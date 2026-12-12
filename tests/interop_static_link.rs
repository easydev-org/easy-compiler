// All four non-systems core languages call a Faleth (systems) `export fn`, each linked into ONE static
// ELF (direct call, zero marshalling). This completes the cross-language static-link matrix
// (Gorn/Kael/Ruven/Sylth -> Faleth) from docs/language-comparison.md §6.
use easy_lang_compiler::{jade, graphite, quartz, flint_ssa, ssa_native};
use easy_elf::Target;

fn run(app_is: &str, src: &str, lib_src: &str) -> i32 {
    use std::sync::atomic::{AtomicUsize, Ordering};
    static N: AtomicUsize = AtomicUsize::new(0);
    let n = N.fetch_add(1, Ordering::Relaxed);
    let mut app = match app_is {
        "ruven" => graphite::lower_ssa(src),
        "sylth" => quartz::lower_ssa(src),
        _ => jade::lower_ssa(src),
    }.expect("app lower");
    let lib = flint_ssa::lower_ssa(lib_src).expect("faleth lib lower");
    app.link("", lib).expect("link");
    let elf = ssa_native::compile_program_elf_for(&app, Target::Linux).expect("elf");
    let path = format!("/tmp/sl_{}_{}_{}.elf", app_is, n, elf.len());
    std::fs::write(&path, &elf).unwrap();
    std::process::Command::new("chmod").arg("+x").arg(&path).status().unwrap();
    let st = std::process::Command::new("timeout").arg("5").arg(&path).status().unwrap();
    let _ = std::fs::remove_file(&path);
    st.code().unwrap_or(-1)
}

const LIB: &str = "export fn twice(x: i64) -> i64 { return x * 2; }\nexport fn add3(a: i64, b: i64, c: i64) -> i64 { return a + b + c; }\n";

#[test]
fn kael_ruven_sylth_call_faleth_in_one_elf() {
    assert_eq!(run("kael", "fun main() -> i64 { return twice(21) }", LIB), 42, "Kael -> Faleth");
    assert_eq!(run("kael", "fun main() -> i64 { return add3(10, 20, 12) }", LIB), 42, "Kael 3-arg");
    assert_eq!(run("ruven", "fn main() -> i64 { return twice(21); }", LIB), 42, "Ruven -> Faleth");
    assert_eq!(run("ruven", "fn main() -> i64 { return add3(10, 20, 12); }", LIB), 42, "Ruven 3-arg");
    assert_eq!(run("sylth", "func main() -> Int { return twice(21); }", LIB), 42, "Sylth -> Faleth");
    assert_eq!(run("sylth", "func main() -> Int { return add3(10, 20, 12); }", LIB), 42, "Sylth 3-arg");
}
