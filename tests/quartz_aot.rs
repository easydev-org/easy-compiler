// Quartz (Swift-like ARC / value semantics). Its signature mechanism is ARC: `class` = reference
// with refcount, `struct` = VALUE type copied on assignment. The value-semantics half is observable
// on the AOT backend: struct copies must be independent, so `a.x` stays 3 while `b.x` becomes 9.
use easy_lang_compiler::{quartz, ssa_native};

fn run_native_out(src: &str) -> String {
    use std::sync::atomic::{AtomicUsize, Ordering};
    static N: AtomicUsize = AtomicUsize::new(0);
    let n = N.fetch_add(1, Ordering::Relaxed);
    let p = quartz::lower_ssa(src).expect("quartz lower_ssa");
    let elf = ssa_native::compile_program_elf_for(&p, easy_elf::Target::Linux).expect("elf");
    let path = format!("/tmp/quartz_aot_{}_{}.elf", n, elf.len());
    std::fs::write(&path, &elf).unwrap();
    std::process::Command::new("chmod").arg("+x").arg(&path).status().unwrap();
    let out = std::process::Command::new("timeout").arg("5").arg(&path).output().unwrap();
    let _ = std::fs::remove_file(&path);
    String::from_utf8_lossy(&out.stdout).into_owned()
}

#[test]
fn struct_value_copy_is_independent_on_aot() {
    // b = a copies the struct (value semantics); mutating b must not change a.
    let src = "struct P { var x: Int\n}\nfunc main() { var a: P = P(); a.x = 3; var b: P = a; b.x = 9; print(a.x); print(b.x); }";
    assert_eq!(run_native_out(src), "3\n9\n", "AOT struct copy must be independent");
    // mismatch with interpreter would be a miscompile; both agree.
    assert_eq!(quartz::run(src).unwrap(), vec!["3".to_string(), "9".to_string(), "live=0".to_string()]);
}

#[test]
fn scalar_arith_aot() {
    assert_eq!(run_native_out("func main() { print(1 + 2); }"), "3\n");
}

#[test]
fn class_arc_deinit_observable_on_aot() {
    // Native object codegen allocates a refcounted object; when the last strong ref is released at
    // function exit the object is deinitialised, and this is observable on stdout ("deinit").
    let one = "class Box { var v: Int\n}\nfunc main() { var a: Box = Box(); a.v = 5; print(a.v); }";
    assert_eq!(run_native_out(one), "5\ndeinit\n", "one object -> one deinit");
    // Two independent objects -> two deinits, field values preserved per object.
    let two = "class Box { var v: Int\n}\nfunc main() { var a: Box = Box(); a.v = 5; var b: Box = Box(); b.v = 7; print(a.v); print(b.v); }";
    assert_eq!(run_native_out(two), "5\n7\ndeinit\ndeinit\n", "two objects -> two deinits");
    // Aliasing an object (b = a) does NOT create a second object, so exactly one deinit at exit.
    let alias = "class Box { var v: Int\n}\nfunc main() { var a: Box = Box(); a.v = 5; var b: Box = a; print(b.v); }";
    assert_eq!(run_native_out(alias), "5\ndeinit\n", "alias shares one object -> one deinit");
}
