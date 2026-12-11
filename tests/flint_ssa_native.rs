use easy_lang_compiler::{flint_ssa, ssa_native};
fn run_native(src: &str) -> i64 {
    let p = flint_ssa::lower_ssa(src).unwrap();
    let code = ssa_native::compile_program(&p).unwrap();
    let len = code.len();
    let ret: isize;
    unsafe {
        core::arch::asm!("syscall", in("rax") 9usize, in("rdi") 0usize, in("rsi") len,
            in("rdx") 7usize, in("r10") 0x22usize, in("r8") (-1i64), in("r9") 0usize, lateout("rax") ret);
        let ptr = ret as usize; assert!(ptr!=0, "mmap");
        core::ptr::copy_nonoverlapping(code.as_ptr(), ptr as *mut u8, len);
        let f: extern "C" fn() -> i64 = core::mem::transmute(ptr);
        f()
    }
}
#[test]
fn flint_ssa_native_runs() {
    assert_eq!(run_native("fn main() -> i64 { let s = 0; let i = 1; while i <= 5 { s = s + i; i = i + 1; } return s; }"), 15);
    assert_eq!(run_native("fn sq(x: i64) -> i64 { return x * x; } fn main() -> i64 { return sq(7); }"), 49);
}
