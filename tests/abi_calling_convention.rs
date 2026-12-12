// Calling-convention contract (docs/abi-v1.md §5): 64-bit SysV — scalars (i64/bool) by value in
// registers, structs passed BY POINTER. This exercises a real multi-arg call + a struct-by-pointer
// call through the native backend and asserts the numeric result (so a wrong convention would show).
use easy_lang_compiler::{flint_ssa, ssa_native};

fn run_native(src: &str) -> i32 {
    use std::sync::atomic::{AtomicUsize, Ordering};
    static N: AtomicUsize = AtomicUsize::new(0);
    let n = N.fetch_add(1, Ordering::Relaxed);
    let p = flint_ssa::lower_ssa(src).expect("lower");
    let elf = ssa_native::compile_program_elf_for(&p, easy_elf::Target::Linux).expect("elf");
    let path = format!("/tmp/abi_cc_{}_{}.elf", n, elf.len());
    std::fs::write(&path, &elf).unwrap();
    std::process::Command::new("chmod").arg("+x").arg(&path).status().unwrap();
    let st = std::process::Command::new("timeout").arg("5").arg(&path).status().unwrap();
    let _ = std::fs::remove_file(&path);
    st.code().unwrap_or(-1)
}

#[test]
fn scalars_by_value_and_struct_by_pointer() {
    let src = "
        struct Point { x: i64, y: i64 }
        export fn add3(a: i64, b: i64, c: i64) -> i64 { return a + b + c; }
        export fn sum_point(p: ref Point) -> i64 { return p.x + p.y; }
        export fn scale(v: i64, k: i64) -> i64 { return v * k; }
        fn main() -> i64 {
          let p: Point;
          p.x = 3; p.y = 4;
          let r = add3(1, 2, 3);
          r = r + sum_point(p);
          r = r + scale(10, 2);
          return r;
        }
    ";
    assert_eq!(run_native(src), 33, "add3=6, sum_point=7, scale=20 -> 33 (SysV scalars-by-value, struct-by-pointer)");
}
