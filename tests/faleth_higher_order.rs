// Faleth (systems tier) higher-order collection methods: map/filter/fold over an inline lambda
// `|x| expr` / `|a, x| expr`, lowered as a loop so the interpreter and native AOT agree. Closes the
// last big gap vs Kael — with this, all five core languages have map/filter/fold.
use easy_lang_compiler::{flint_ssa, ssa, ssa_native};

fn interp(src: &str) -> Vec<String> {
    let p = flint_ssa::lower_ssa(src).expect("faleth lower");
    ssa::Interp::run_program(&p).expect("run")
}

fn native_exit(src: &str) -> i32 {
    use std::sync::atomic::{AtomicUsize, Ordering};
    static N: AtomicUsize = AtomicUsize::new(0);
    let n = N.fetch_add(1, Ordering::Relaxed);
    let p = flint_ssa::lower_ssa(src).expect("faleth lower");
    let elf = ssa_native::compile_program_elf_for(&p, easy_elf::Target::Linux).expect("elf");
    let path = format!("/tmp/faleth_ho_{}_{}.elf", n, elf.len());
    std::fs::write(&path, &elf).unwrap();
    std::process::Command::new("chmod").arg("+x").arg(&path).status().unwrap();
    let out = std::process::Command::new("timeout").arg("5").arg(&path).output().unwrap();
    let _ = std::fs::remove_file(&path);
    out.status.code().unwrap_or(-1)
}

#[test]
fn map_doubles() {
    // ys = [2,4,6]; return ys[0]*100 + ys[2] = 206
    assert_eq!(native_exit("fn main() -> i64 { let xs: [i64] = [1, 2, 3]; let ys: [i64] = xs.map(|x| x * 2); return ys[0] * 100 + ys[2]; }"), 206);
}

#[test]
fn filter_evens() {
    // ev = [2,4]; return ev.len()*10 + ev[0] = 22
    assert_eq!(native_exit("fn main() -> i64 { let xs: [i64] = [1, 2, 3, 4]; let ev: [i64] = xs.filter(|x| x % 2 == 0); return ev.len() * 10 + ev[0]; }"), 22);
}

#[test]
fn fold_sums() {
    assert_eq!(native_exit("fn main() -> i64 { let xs: [i64] = [1, 2, 3, 4]; let s: i64 = xs.fold(0, |a, x| a + x); return s; }"), 10);
}

#[test]
fn interpreter_agrees() {
    // print the values so the interpreter agrees with native (which returns them as the exit code)
    let v = interp("fn main() -> i64 { let xs: [i64] = [1, 2, 3]; let ys: [i64] = xs.map(|x| x * 2); print(ys[0]); print(ys[1]); print(ys[2]); return 0; }");
    assert_eq!(v, vec!["2", "4", "6"]);
}
