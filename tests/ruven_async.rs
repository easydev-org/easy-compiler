// Ruven (Rust-like) async/await: an `async fn` is spawned as a task and `await f(args)` runs it to
// completion, yielding its declared return value. Uses the shared SSA SpawnTask/Await ops that Kael
// uses. Verified on the interpreter and native AOT.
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
    let path = format!("/tmp/ruven_async_{}_{}.elf", n, elf.len());
    std::fs::write(&path, &elf).unwrap();
    std::process::Command::new("chmod").arg("+x").arg(&path).status().unwrap();
    let out = std::process::Command::new("timeout").arg("5").arg(&path).output().unwrap();
    let _ = std::fs::remove_file(&path);
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

#[test]
fn await_async_fn() {
    let src = "async fn work(x: i64) -> i64 { return x * 2; }\nfn main() { let r: i64 = await work(21); print(r); }";
    assert_eq!(interp(src), vec!["42"]);
    assert_eq!(native(src), "42");
}

#[test]
fn await_two_async_fns() {
    // await a(5) + await b(5) = 6 + 50 = 56
    let src = "async fn a(x: i64) -> i64 { return x + 1; }\nasync fn b(x: i64) -> i64 { return x * 10; }\nfn main() { let r: i64 = await a(5) + await b(5); print(r); }";
    assert_eq!(interp(src), vec!["56"]);
    assert_eq!(native(src), "56");
}

#[test]
fn await_in_expression() {
    let src = "async fn inc(x: i64) -> i64 { return x + 1; }\nfn main() { print(await inc(await inc(40))); }";
    assert_eq!(interp(src), vec!["42"]);
    assert_eq!(native(src), "42");
}
