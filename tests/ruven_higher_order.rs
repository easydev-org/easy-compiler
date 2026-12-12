// Ruven (Rust-like) higher-order collection methods: map/filter/fold/each over a literal lambda
// `|x| expr` / `|acc, x| expr`, lowered INLINE (a loop) rather than through closure machinery, so
// both the interpreter and native AOT agree. This closes the last big gap vs Kael (which had
// map/filter/fold only).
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
    let path = format!("/tmp/ruven_ho_{}_{}.elf", n, elf.len());
    std::fs::write(&path, &elf).unwrap();
    std::process::Command::new("chmod").arg("+x").arg(&path).status().unwrap();
    let out = std::process::Command::new("timeout").arg("5").arg(&path).output().unwrap();
    let _ = std::fs::remove_file(&path);
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

#[test]
fn map_doubles_elements() {
    let src = "fn main() { let xs: [i64] = [1, 2, 3]; let ys: [i64] = xs.map(|x: i64| x * 2); print(ys[0]); print(ys[1]); print(ys[2]); }";
    assert_eq!(interp(src), vec!["2", "4", "6"]);
    assert_eq!(native(src), "2\n4\n6");
}

#[test]
fn filter_keeps_evens() {
    let src = "fn main() { let xs: [i64] = [1, 2, 3, 4, 5, 6]; let ev: [i64] = xs.filter(|x: i64| x % 2 == 0); print(ev.len()); print(ev[0]); print(ev[2]); }";
    assert_eq!(interp(src), vec!["3", "2", "6"]);
    assert_eq!(native(src), "3\n2\n6");
}

#[test]
fn fold_sums() {
    let src = "fn main() { let xs: [i64] = [1, 2, 3, 4]; let s: i64 = xs.fold(0, |a: i64, x: i64| a + x); print(s); }";
    assert_eq!(interp(src), vec!["10"]);
    assert_eq!(native(src), "10");
}

#[test]
fn map_then_filter_chain() {
    let src = "fn main() { let xs: [i64] = [1, 2, 3, 4]; let r: [i64] = xs.map(|x: i64| x * 10).filter(|y: i64| y > 20); print(r.len()); print(r[0]); }";
    assert_eq!(interp(src), vec!["2", "30"]);
    assert_eq!(native(src), "2\n30");
}

#[test]
fn plain_loop_still_works() {
    let src = "fn main() { let xs: [i64] = [1, 2, 3, 4]; let mut i: i64 = 0; let mut s: i64 = 0; while i < xs.len() { s = s + xs[i]; i = i + 1; } print(s); }";
    assert_eq!(interp(src), vec!["10"]);
    assert_eq!(native(src), "10");
}
