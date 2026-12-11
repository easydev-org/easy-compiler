use easy_lang_compiler::ssa::*;

fn sum_loop() -> Program {
    let mut f = FnBuilder::new("main", &[]);
    let z = f.const_i64(0); f.define("s", z);
    let one = f.const_i64(1); f.define("i", one);
    f.while_loop(
        |b| { let i = b.load("i")?; let ten = b.const_i64(10); Ok(b.bin(BinOp::Le, i, ten)) },
        |b| {
            let s = b.load("s")?; let i = b.load("i")?; let ns = b.bin(BinOp::Add, s, i); b.define("s", ns);
            let i2 = b.load("i")?; let one = b.const_i64(1); let ni = b.bin(BinOp::Add, i2, one); b.define("i", ni);
            Ok(())
        },
    ).unwrap();
    let s = f.load("s").unwrap(); f.ret(s);
    let mut pb = ProgramBuilder::new(); pb.add(f.finish()); pb.build().unwrap()
}

#[test]
fn native_ssa_runs_loop_and_returns_55() {
    let p = sum_loop();
    // compile the function (no print wiring yet) and confirm the RETURN value is 55.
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
        let r = f();
        assert_eq!(r, 55, "native SSA loop must compute 1+..+10 = 55, got {}", r);
    }
}
