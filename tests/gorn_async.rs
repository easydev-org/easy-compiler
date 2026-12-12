// Gorn (Go-like) async/await: an `async func` returns its value as a task; `await f(args)` spawns it
// as a task and waits for the result. Uses the shared SSA SpawnTask/Await ops. Verified on the
// interpreter and native AOT.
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
    let path = format!("/tmp/gorn_async_{}_{}.elf", n, elf.len());
    std::fs::write(&path, &elf).unwrap();
    std::process::Command::new("chmod").arg("+x").arg(&path).status().unwrap();
    let out = std::process::Command::new("timeout").arg("5").arg(&path).output().unwrap();
    let _ = std::fs::remove_file(&path);
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

#[test]
fn await_async_fn() {
    let src = "async func work(x) { return x * 2 }\nfunc main() { let r = await work(21); print(r) }";
    assert_eq!(interp(src), vec!["42"]);
    assert_eq!(native(src), "42");
}

#[test]
fn await_two_async_fns() {
    let src = "async func a(x) { return x + 1 }\nasync func b(x) { return x * 10 }\nfunc main() { let r = await a(5) + await b(5); print(r) }";
    assert_eq!(interp(src), vec!["56"]);
    assert_eq!(native(src), "56");
}

#[test]
fn await_nested() {
    let src = "async func inc(x) { return x + 1 }\nfunc main() { print(await inc(await inc(40))) }";
    assert_eq!(interp(src), vec!["42"]);
    assert_eq!(native(src), "42");
}
