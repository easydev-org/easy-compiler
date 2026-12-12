// Sylth (Swift-like) async/await: an `async func` returns its value as a task; `await f(args)` spawns
// it as a task and waits for the result. Uses the shared SSA SpawnTask/Await ops. Verified on the ARC
// interpreter and native AOT.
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
    let path = format!("/tmp/sylth_async_{}_{}.elf", n, elf.len());
    std::fs::write(&path, &elf).unwrap();
    std::process::Command::new("chmod").arg("+x").arg(&path).status().unwrap();
    let out = std::process::Command::new("timeout").arg("5").arg(&path).output().unwrap();
    let _ = std::fs::remove_file(&path);
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

#[test]
fn await_async_fn() {
    let src = "async func work(x: Int) -> Int { return x * 2; }\nfunc main() { let r: Int = await work(21); print(r); }";
    assert_eq!(interp(src)[0], "42");
    assert_eq!(native(src), "42");
}

#[test]
fn await_two_async_fns() {
    let src = "async func a(x: Int) -> Int { return x + 1; }\nasync func b(x: Int) -> Int { return x * 10; }\nfunc main() { let r: Int = await a(5) + await b(5); print(r); }";
    assert_eq!(interp(src)[0], "56");
    assert_eq!(native(src), "56");
}

#[test]
fn await_nested() {
    let src = "async func inc(x: Int) -> Int { return x + 1; }\nfunc main() { print(await inc(await inc(40))); }";
    assert_eq!(interp(src)[0], "42");
    assert_eq!(native(src), "42");
}
