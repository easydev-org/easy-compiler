// Graphite's signature mechanism is its ownership checker. On the AOT path this is observable:
// programs that violate ownership fail `check()` BEFORE codegen; accepted programs lower to the
// canonical SSA IR and compile to a real ELF that runs with the expected result.
use easy_lang_compiler::{graphite, ssa_native};

fn run_native(src: &str) -> i32 {
    use std::sync::atomic::{AtomicUsize, Ordering};
    static N: AtomicUsize = AtomicUsize::new(0);
    let n = N.fetch_add(1, Ordering::Relaxed);
    let p = graphite::lower_ssa(src).expect("graphite lower_ssa");
    let elf = ssa_native::compile_program_elf_for(&p, easy_elf::Target::Linux).expect("elf");
    let path = format!("/tmp/graphite_aot_{}_{}.elf", n, elf.len());
    std::fs::write(&path, &elf).unwrap();
    std::process::Command::new("chmod").arg("+x").arg(&path).status().unwrap();
    let st = std::process::Command::new("timeout").arg("5").arg(&path).status().unwrap();
    let _ = std::fs::remove_file(&path);
    st.code().unwrap_or(-1)
}

#[test]
fn accepted_ownership_program_runs_natively() {
    // Copy types are freely duplicated; the program runs to completion natively.
    assert_eq!(run_native("fn main() -> i64 { let a: i64 = 40; let b: i64 = a; return a + b; }"), 80);
    assert_eq!(run_native("fn main() -> i64 { let x: i64 = 7; let y: i64 = x * 2; return y + 1; }"), 15);
}

#[test]
fn ownership_violations_rejected_before_codegen() {
    // These are rejected by the ownership checker, so there is no valid ELF to run.
    let cases = [
        ("use-after-move", "fn main() { let a: str = \"hi\"; let b: str = a; print(a); }"),
        ("double-move", "fn main() { let a: str = \"hi\"; let b: str = a; let c: str = a; print(b); }"),
        ("use-after-drop", "fn main() { let a: str = \"hi\"; drop(a); print(a); }"),
        ("move-while-borrowed", "fn main() { let a: str = \"hi\"; let r: &str = &a; let b: str = a; print(b); }"),
        ("conflicting-borrows", "fn main() { let mut a: str = \"hi\"; let r: &str = &a; let m: &mut str = &mut a; print(*r); }"),
    ];
    for (name, src) in cases {
        assert!(graphite::check(src).is_err(), "{} must be rejected by the ownership checker", name);
        assert!(graphite::lower_ssa(src).is_err(), "{} must not lower", name);
    }
}

#[test]
fn borrow_then_deref_accepted() {
    // Shared borrows + deref are accepted and compile natively (returns a value, exit fits 8 bits).
    assert_eq!(run_native("fn main() -> i64 { let a: i64 = 5; let r: &i64 = &a; return *r + *r; }"), 10);
}
