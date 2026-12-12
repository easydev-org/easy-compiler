// Faleth (systems tier) gains list literals `[a, b, c]` and collection methods
// len/get/first/last/sum/min/max/contains/indexOf, alongside its existing fixed arrays `[T; N]`.
// Lists are heap-backed (shared CollOp/NewList), and methods route to the shared SSA builtins.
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
    let path = format!("/tmp/faleth_coll_{}_{}.elf", n, elf.len());
    std::fs::write(&path, &elf).unwrap();
    std::process::Command::new("chmod").arg("+x").arg(&path).status().unwrap();
    let out = std::process::Command::new("timeout").arg("5").arg(&path).output().unwrap();
    let _ = std::fs::remove_file(&path);
    out.status.code().unwrap_or(-1)
}

#[test]
fn list_literal_len_index() {
    // index a list literal
    assert_eq!(native_exit("fn main() -> i64 { let xs: [i64] = [10, 20, 30]; return xs[0] + xs[1] + xs[2]; }"), 60);
    // len method
    assert_eq!(native_exit("fn main() -> i64 { let xs: [i64] = [10, 20, 30]; return xs.len(); }"), 3);
}

#[test]
fn numeric_aggregates() {
    assert_eq!(native_exit("fn main() -> i64 { let xs: [i64] = [1, 2, 3, 4]; return xs.sum(); }"), 10);
    assert_eq!(native_exit("fn main() -> i64 { let xs: [i64] = [5, 2, 9, 1]; return xs.min() * 10 + xs.max(); }"), 19);
}

#[test]
fn first_last_and_search() {
    assert_eq!(native_exit("fn main() -> i64 { let xs: [i64] = [10, 20, 30]; return xs.first() + xs.last(); }"), 40);
    assert_eq!(native_exit("fn main() -> i64 { let xs: [i64] = [5, 2, 9]; return xs.contains(9); }"), 1);
    assert_eq!(native_exit("fn main() -> i64 { let xs: [i64] = [5, 2, 9]; return xs.indexOf(9); }"), 2);
}

#[test]
fn fixed_array_still_works() {
    // The existing fixed-size array `[T; N]` semantics are unchanged.
    assert_eq!(native_exit("fn main() -> i64 { let a: [i64; 5]; let i = 0; while i < 5 { a[i] = i * i; i = i + 1; } return a[0] + a[1] + a[2] + a[3] + a[4]; }"), 30);
}

#[test]
fn interpreter_agrees() {
    // The canonical interpreter runs the same program.
    let v = interp("fn main() -> i64 { let xs: [i64] = [1, 2, 3, 4]; print(xs.sum()); return 0; }");
    assert_eq!(v.last().map(|s| s.as_str()), Some("10"));
}
