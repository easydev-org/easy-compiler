// Jade generators: each generator call must get its OWN collection buffer so that nested generators
// (a generator that iterates another generator) and multiple live generator handles do not clobber
// one another. The backends previously used a single shared yield buffer, so a nested inner generator
// overwrote the outer one's yields (interpreter correct, native/wasm wrong). Verified on the
// interpreter and native AOT; wasm in tests/jade_wasm_jade.rs.
use easy_lang_compiler::{jade, ssa_native};

fn nat(src: &str) -> Vec<String> {
    use std::sync::atomic::{AtomicUsize, Ordering};
    static N: AtomicUsize = AtomicUsize::new(0);
    let n = N.fetch_add(1, Ordering::Relaxed);
    let p = jade::lower_ssa(src).expect("lower");
    let elf = ssa_native::compile_program_elf_for(&p, easy_elf::Target::Linux).expect("elf");
    let path = format!("/tmp/jade_gen_{}_{}.elf", n, elf.len());
    std::fs::write(&path, &elf).unwrap();
    std::process::Command::new("chmod").arg("+x").arg(&path).status().unwrap();
    let out = std::process::Command::new("timeout").arg("5").arg(&path).output().unwrap();
    let _ = std::fs::remove_file(&path);
    String::from_utf8_lossy(&out.stdout).lines().map(|s| s.to_string()).collect()
}

#[test]
fn nested_generator_aot() {
    // outer yields from inner for each i; a shared buffer would give "2\n20" only.
    let src = "fun inner(k: i64) -> i64 { yield(k)\nyield(k*10) }\nfun outer() -> i64 { for i in [1,2] { for v in inner(i) { yield(v) } } }\nfun main() { for v in outer() { print(v) } }";
    let want: Vec<String> = vec!["1","10","2","20"].into_iter().map(String::from).collect();
    assert_eq!(jade::run(src).unwrap(), want.clone(), "interpreter");
    assert_eq!(nat(src), want, "native AOT nested generator");
}

#[test]
fn two_independent_generators_aot() {
    let src = "fun g(a: i64) -> i64 { yield(a)\nyield(a+1) }\nfun main() { val x = g(10)\nval y = g(20)\nfor v in x { print(v) }\nfor v in y { print(v) } }";
    let want: Vec<String> = vec!["10","11","20","21"].into_iter().map(String::from).collect();
    assert_eq!(jade::run(src).unwrap(), want.clone());
    assert_eq!(nat(src), want, "native AOT two generators");
}
