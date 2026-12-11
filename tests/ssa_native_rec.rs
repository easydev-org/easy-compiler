use easy_lang_compiler::spinel;

fn run_native(src: &str) -> i64 {
    // main returns the value instead of printing, so we can observe it natively.
    let p = spinel::lower_ssa(src).expect("lower");
    let code = easy_lang_compiler::ssa_native::compile_program(&p).expect("native");
    let len = code.len();
    let ret: isize;
    unsafe {
        core::arch::asm!("syscall", in("rax") 9usize, in("rdi") 0usize, in("rsi") len,
            in("rdx") 7usize, in("r10") 0x22usize, in("r8") (-1i64), in("r9") 0usize, lateout("rax") ret);
        let ptr = ret as usize;
        assert!(ptr != 0, "mmap failed");
        core::ptr::copy_nonoverlapping(code.as_ptr(), ptr as *mut u8, len);
        let f: extern "C" fn() -> i64 = core::mem::transmute(ptr);
        f()
    }
}

#[test]
fn native_recursion_fib_10_is_55() {
    let src = "fn fib(n: Int) -> Int {\nif n < 2 { return n }\nreturn fib(n - 1) + fib(n - 2)\n}\nfn main() -> Int {\nreturn fib(10)\n}";
    assert_eq!(run_native(src), 55, "native recursion must compute fib(10)=55");
}

#[test]
fn native_call_sq() {
    let src = "fn sq(x: Int) -> Int {\nreturn x * x\n}\nfn main() -> Int {\nreturn sq(7)\n}";
    assert_eq!(run_native(src), 49);
}
