// Faleth (systems tier) maps: `{k: v}` literals with get/insert/keys/values, plus the aligned list
// combinators distinct/take/drop/zip/enumerate. Verified on the interpreter and native AOT.
use easy_lang_compiler::{flint_ssa, ssa, ssa_native};

fn interp(src: &str) -> Vec<String> {
    let p = flint_ssa::lower_ssa(src).expect("faleth lower");
    ssa::Interp::run_program(&p).expect("run")
}

fn native_out(src: &str) -> String {
    use std::sync::atomic::{AtomicUsize, Ordering};
    static N: AtomicUsize = AtomicUsize::new(0);
    let n = N.fetch_add(1, Ordering::Relaxed);
    let p = flint_ssa::lower_ssa(src).expect("faleth lower");
    let elf = ssa_native::compile_program_elf_for(&p, easy_elf::Target::Linux).expect("elf");
    let path = format!("/tmp/faleth_out_{}_{}.elf", n, elf.len());
    std::fs::write(&path, &elf).unwrap();
    std::process::Command::new("chmod").arg("+x").arg(&path).status().unwrap();
    let out = std::process::Command::new("timeout").arg("5").arg(&path).output().unwrap();
    let _ = std::fs::remove_file(&path);
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

fn native_exit(src: &str) -> i32 {
    use std::sync::atomic::{AtomicUsize, Ordering};
    static N: AtomicUsize = AtomicUsize::new(0);
    let n = N.fetch_add(1, Ordering::Relaxed);
    let p = flint_ssa::lower_ssa(src).expect("faleth lower");
    let elf = ssa_native::compile_program_elf_for(&p, easy_elf::Target::Linux).expect("elf");
    let path = format!("/tmp/faleth_map_{}_{}.elf", n, elf.len());
    std::fs::write(&path, &elf).unwrap();
    std::process::Command::new("chmod").arg("+x").arg(&path).status().unwrap();
    let out = std::process::Command::new("timeout").arg("5").arg(&path).output().unwrap();
    let _ = std::fs::remove_file(&path);
    out.status.code().unwrap_or(-1)
}

#[test]
fn map_literal_len_get_keys_values() {
    assert_eq!(native_exit("fn main() -> i64 { let m = {1: 10, 2: 20, 3: 30}; return m.len(); }"), 3);
    assert_eq!(native_exit("fn main() -> i64 { let m = {1: 10, 2: 20, 3: 30}; return m.get(2); }"), 20);
    // keys().len()*10 + values().sum() = 30 + 60 = 90
    assert_eq!(native_exit("fn main() -> i64 { let m = {1: 10, 2: 20, 3: 30}; return m.keys().len() * 10 + m.values().sum(); }"), 90);
}

#[test]
fn list_combinators() {
    // distinct dedups: [1,2,2,3,1] -> [1,2,3] (len 3, sum 6)
    assert_eq!(native_exit("fn main() -> i64 { let xs: [i64] = [1, 2, 2, 3, 1]; let d: [i64] = xs.distinct(); return d.len(); }"), 3);
    assert_eq!(native_exit("fn main() -> i64 { let xs: [i64] = [1, 2, 2, 3, 1]; let d: [i64] = xs.distinct(); return d.sum(); }"), 6);
    // take(2) of [10,20,30,40] = [10,20]; sum = 30
    assert_eq!(native_exit("fn main() -> i64 { let xs: [i64] = [10, 20, 30, 40]; let t: [i64] = xs.take(2); return t.sum(); }"), 30);
    // drop(2) = [30,40]; sum = 70
    assert_eq!(native_exit("fn main() -> i64 { let xs: [i64] = [10, 20, 30, 40]; let d: [i64] = xs.drop(2); return d.sum(); }"), 70);
    // zip length = min(3,2) = 2
    assert_eq!(native_exit("fn main() -> i64 { let a: [i64] = [1, 2, 3]; let b: [i64] = [10, 20]; let z = a.zip(b); return z.len(); }"), 2);
    // enumerate length = 2
    assert_eq!(native_exit("fn main() -> i64 { let xs: [i64] = [7, 8]; let e = xs.enumerate(); return e.len(); }"), 2);
}

#[test]
fn interpreter_map_agrees() {
    let v = interp("fn main() -> i64 { let m = {1: 10, 2: 20}; print(m.get(2)); print(m.len()); return 0; }");
    assert_eq!(v, vec!["20", "2"]);
}

#[test]
fn combinator_result_read_twice_in_one_expression() {
    // A combinator result read twice in one compound expression is correct on the interpreter AND
    // native AOT. (Earlier this looked broken only because the exit code truncates to 0..=255; we
    // observe the real value via print instead.)
    let src = "fn main() -> i64 { let xs: [i64] = [1, 2, 2, 3, 1]; let d: [i64] = xs.distinct(); print(d.len() * 100 + d.sum()); return 0; }";
    assert_eq!(native_out(src), "306");
    assert_eq!(interp("fn main() -> i64 { let xs: [i64] = [1, 2, 2, 3, 1]; let d: [i64] = xs.distinct(); print(d.len() * 100 + d.sum()); return 0; }"), vec!["306"]);

    // store-then-reuse also correct
    let src = "fn main() -> i64 { let xs: [i64] = [1, 2, 2, 3, 1]; let d: [i64] = xs.distinct(); let a = d.len(); let b = d.sum(); print(a * 100 + b); return 0; }";
    assert_eq!(native_out(src), "306");
}
