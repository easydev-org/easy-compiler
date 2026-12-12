// Lazy generator consumption: `for v in gen()` drives GenStep directly instead of materialising the
// whole sequence first. On the interpreter GenStep truly suspends/resumes, so an INFINITE generator
// with `break` terminates (proving demand-driven evaluation). On native/wasm the finite yields are
// still collected at GenNew but the loop drains them lazily, and early `break` works.
use easy_lang_compiler::{jade, ssa_native};

fn nat(src: &str) -> Vec<String> {
    use std::sync::atomic::{AtomicUsize, Ordering};
    static N: AtomicUsize = AtomicUsize::new(0);
    let n = N.fetch_add(1, Ordering::Relaxed);
    let p = jade::lower_ssa(src).expect("lower");
    let elf = ssa_native::compile_program_elf_for(&p, easy_elf::Target::Linux).expect("elf");
    let path = format!("/tmp/jade_lazy_{}_{}.elf", n, elf.len());
    std::fs::write(&path, &elf).unwrap();
    std::process::Command::new("chmod").arg("+x").arg(&path).status().unwrap();
    let out = std::process::Command::new("timeout").arg("5").arg(&path).output().unwrap();
    let _ = std::fs::remove_file(&path);
    String::from_utf8_lossy(&out.stdout).lines().map(|s| s.to_string()).collect()
}

#[test]
fn infinite_generator_with_break_is_lazy_on_interpreter() {
    // This would never terminate if the generator were fully materialised.
    let src = "fun ints() -> i64 { var i = 0\nwhile true { yield(i)\ni = i + 1 } }\nfun main() { var c = 0\nfor v in ints() { print(v)\nc = c + 1\nif c >= 3 { break } } }";
    assert_eq!(jade::run(src).unwrap(), vec!["0","1","2"], "interpreter must be demand-driven");
}

#[test]
fn generator_for_loop_all_backends() {
    let src = "fun g() -> i64 { yield(1)\nyield(2)\nyield(3) }\nfun main() { for v in g() { print(v) } }";
    assert_eq!(jade::run(src).unwrap(), vec!["1","2","3"]);
    assert_eq!(nat(src), vec!["1","2","3"], "native AOT");
}

#[test]
fn generator_early_break_all_backends() {
    let src = "fun g() -> i64 { yield(1)\nyield(2)\nyield(3)\nyield(4) }\nfun main() { var c = 0\nfor v in g() { print(v)\nc = c + 1\nif c >= 2 { break } } }";
    assert_eq!(jade::run(src).unwrap(), vec!["1","2"]);
    assert_eq!(nat(src), vec!["1","2"], "native AOT early break");
}

#[test]
fn generator_value_use_still_collects() {
    // Using the generator call as a value (len/index) still materialises the whole sequence.
    let src = "fun g() -> i64 { yield(10)\nyield(20) }\nfun main() { print(g().len())\nprint(g()[1]) }";
    assert_eq!(jade::run(src).unwrap(), vec!["2","20"]);
    assert_eq!(nat(src), vec!["2","20"], "native AOT value use");
}
