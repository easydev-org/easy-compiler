// Real cross-language calls in ONE static ELF (zero marshalling, direct call): a caller in one core
// language calls an `export fn` from another. This is the documented in-process path of
// docs/language-comparison.md §6 (the typed boundary: scalars by value, structs by pointer).
use easy_lang_compiler::{compile_source_for, compile_source_with_modules, basalt};
use easy_elf::Target;

fn run_main(src: &str, mods: &[(&str, &str)]) -> i32 {
    use std::sync::atomic::{AtomicUsize, Ordering};
    static N: AtomicUsize = AtomicUsize::new(0);
    let n = N.fetch_add(1, Ordering::Relaxed);
    let sources: Vec<(String, String)> = mods.iter().map(|(a, b)| ((*a).to_string(), (*b).to_string())).collect();
    let elf = if sources.is_empty() { compile_source_for(src, Target::Linux).unwrap() }
              else { compile_source_with_modules(src, &sources, Target::Linux).unwrap() };
    let path = format!("/tmp/xlang_{}_{}.elf", n, elf.len());
    std::fs::write(&path, &elf).unwrap();
    std::process::Command::new("chmod").arg("+x").arg(&path).status().unwrap();
    let st = std::process::Command::new("timeout").arg("5").arg(&path).status().unwrap();
    let _ = std::fs::remove_file(&path);
    st.code().unwrap_or(-1)
}

const FALETH_LIB: &str = "export fn twice(x: i64) -> i64 { return x * 2; }\nexport fn add3(a: i64, b: i64, c: i64) -> i64 { return a + b + c; }\n";

#[test]
fn gorn_calls_faleth_in_one_elf() {
    // Gorn caller -> Faleth library, one static binary, direct call.
    let gorn = "func main() -> i64 { return lib.twice(21) }";
    let flint_src = basalt::to_flint(gorn).unwrap();
    assert_eq!(run_main(&flint_src, &[("lib", FALETH_LIB)]), 42, "Gorn -> Faleth twice(21)=42");
    // and a 3-arg call
    let gorn2 = "func main() -> i64 { return lib.add3(10, 20, 12) }";
    let flint_src2 = basalt::to_flint(gorn2).unwrap();
    assert_eq!(run_main(&flint_src2, &[("lib", FALETH_LIB)]), 42, "Gorn -> Faleth add3=42");
}

#[test]
fn faleth_calls_faleth_module_in_one_elf() {
    // baseline: a Faleth caller importing a Faleth module (control for the test above).
    let main = "fn main() -> i64 { return lib.twice(21); }";
    assert_eq!(run_main(main, &[("lib", FALETH_LIB)]), 42);
}
