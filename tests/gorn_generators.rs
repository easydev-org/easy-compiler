// Gorn (Go-like) generators: a `func` containing `yield e;` is a generator; calling it returns the
// collected sequence of yielded values (a list). Uses the shared SSA GenNew/GenStep/Yield ops.
// Verified on the interpreter and native AOT.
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
    let path = format!("/tmp/gorn_gen_{}_{}.elf", n, elf.len());
    std::fs::write(&path, &elf).unwrap();
    std::process::Command::new("chmod").arg("+x").arg(&path).status().unwrap();
    let out = std::process::Command::new("timeout").arg("5").arg(&path).output().unwrap();
    let _ = std::fs::remove_file(&path);
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

#[test]
fn generator_collects_yields() {
    let src = "func counter() { yield 1; yield 2; yield 3; return 0 }\nfunc main() { let xs = counter(); print(xs.len()); print(xs[0]); print(xs[2]) }";
    assert_eq!(interp(src), vec!["3", "1", "3"]);
    assert_eq!(native(src), "3\n1\n3");
}

#[test]
fn generator_values_sum() {
    let src = "func nums() { yield 10; yield 20; return 0 }\nfunc main() { let xs = nums(); print(xs.sum()) }";
    assert_eq!(interp(src), vec!["30"]);
    assert_eq!(native(src), "30");
}

#[test]
fn generator_single_value() {
    let src = "func one() { yield 42; return 0 }\nfunc main() { let xs = one(); print(xs.len()); print(xs[0]) }";
    assert_eq!(interp(src), vec!["1", "42"]);
    assert_eq!(native(src), "1\n42");
}
