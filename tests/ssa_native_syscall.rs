use easy_lang_compiler::{flint_ssa, ssa_native};
fn run_native(src: &str) -> i64 {
    let p = flint_ssa::lower_ssa(src).unwrap();
    let code = ssa_native::compile_program(&p).unwrap();
    let len = code.len();
    let ret: isize;
    unsafe {
        core::arch::asm!("syscall", in("rax") 9usize, in("rdi") 0usize, in("rsi") len,
            in("rdx") 7usize, in("r10") 0x22usize, in("r8") (-1i64), in("r9") 0usize, lateout("rax") ret);
        let ptr = ret as usize; assert!(ptr!=0,"mmap");
        core::ptr::copy_nonoverlapping(code.as_ptr(), ptr as *mut u8, len);
        let f: extern "C" fn() -> i64 = core::mem::transmute(ptr);
        f()
    }
}
#[test]
fn native_real_syscall() {
    // syscall.fl: mmap RW then munmap -> 0 (requires the real syscall trampoline)
    let src = std::fs::read_to_string("examples/syscall.fl").unwrap();
    assert_eq!(run_native(&src), 0, "real mmap+munmap via ssa_native syscall stub");
}
