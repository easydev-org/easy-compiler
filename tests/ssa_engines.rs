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
    let s = f.load("s").unwrap(); f.print(s);
    let mut pb = ProgramBuilder::new(); pb.add(f.finish()); pb.build().unwrap()
}

#[test]
fn interp_runs_ssa() {
    assert_eq!(Interp::run_program(&sum_loop()).unwrap(), vec!["55".to_string()]);
}

#[test]
fn ssa_native_compiles_to_elf() {
    let elf = easy_lang_compiler::ssa_native::compile_program_elf(&sum_loop()).expect("native");
    assert_eq!(&elf[0..4], b"\x7fELF");
}

#[test]
fn ssa_wasm_compiles() {
    let w = easy_lang_compiler::ssa_wasm::SsaWasmBackend.compile_ssa(&sum_loop()).expect("wasm");
    assert_eq!(&w[0..4], b"\0asm");
    std::fs::write("/tmp/ssa_sum.wasm", &w).unwrap();
}
