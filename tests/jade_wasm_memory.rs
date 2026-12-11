// Jade/wasm backend: linear-memory support for ref cells and records.
// RefNew/RefGet/RefSet and NewRec/FieldGet/FieldSet lower to i64.load/store against a bump
// allocator (global0 = stack pointer). If `node` is available we EXECUTE the wasm and check the
// printed output; otherwise we at least assert the module compiles.
use easy_lang_compiler::ssa::*;

fn run_wasm(w: &[u8], tag: &str) -> Option<Vec<String>> {
    let path = format!("/tmp/wasm_mem_{}.wasm", tag);
    std::fs::write(&path, w).ok()?;
    // Harness: instantiate with env.print collecting outputs; print JSON {"ret":..,"out":[..]}.
    let js = r#"
const fs=require('fs');
const b=fs.readFileSync(process.argv[2]);
let out=[];
WebAssembly.instantiate(b,{env:{print:(x)=>out.push(x.toString())}}).then(({instance})=>{
  instance.exports.main();
  console.log(JSON.stringify(out));
}).catch(e=>{console.log("ERR:"+e.message)});
"#;
    std::fs::write("/tmp/wasm_mem_harness.js", js).ok()?;
    let o = std::process::Command::new("node")
        .arg("/tmp/wasm_mem_harness.js").arg(&path).output().ok()?;
    let _ = std::fs::remove_file(&path);
    let s = String::from_utf8_lossy(&o.stdout);
    let s = s.trim();
    if !s.starts_with('[') { return None; }
    // crude JSON string array parse
    let inner = s.trim_start_matches('[').trim_end_matches(']');
    if inner.is_empty() { return Some(vec![]); }
    Some(inner.split(',').map(|x| x.trim().trim_matches('"').to_string()).collect())
}

fn have_node() -> bool {
    std::process::Command::new("node").arg("--version").output().map(|o| o.status.success()).unwrap_or(false)
}

#[test]
fn ref_cells_sum_loop() {
    // ref-cell counter 0..5 summed -> 10
    let mut f = FnBuilder::new("main", &[]);
    let z = f.const_i64(0);
    let cell = f.ref_new(z);
    let s0 = f.const_i64(0); f.define("sum", s0);
    f.while_loop(
        |b| { let i = b.ref_get(cell); let five = b.const_i64(5); Ok(b.bin(BinOp::Lt, i, five)) },
        |b| {
            let i = b.ref_get(cell); let s = b.load("sum")?; let ns = b.bin(BinOp::Add, s, i); b.define("sum", ns);
            let i2 = b.ref_get(cell); let one = b.const_i64(1); let ni = b.bin(BinOp::Add, i2, one); b.ref_set(cell, ni); Ok(())
        },
    ).unwrap();
    let s = f.load("sum").unwrap(); f.print(s);
    let mut pb = ProgramBuilder::new(); pb.add(f.finish()); let p = pb.build().unwrap();
    let w = easy_lang_compiler::ssa_wasm::SsaWasmBackend.compile_ssa(&p).expect("wasm");
    if have_node() {
        assert_eq!(run_wasm(&w, "refs").expect("node run"), vec!["10"]);
    }
}

#[test]
fn records_field_get_set() {
    // record {x:3,y:4}; set y=10; x+y -> 13
    let mut f = FnBuilder::new("main", &[]);
    let a = f.const_i64(3); let b = f.const_i64(4);
    let rec = f.new_rec(&[("x", a), ("y", b)]);
    let ten = f.const_i64(10);
    f.field_set(rec, "y", ten);
    let x = f.field_get(rec, "x");
    let y = f.field_get(rec, "y");
    let sum = f.bin(BinOp::Add, x, y);
    f.print(sum);
    let mut pb = ProgramBuilder::new(); pb.add(f.finish()); let p = pb.build().unwrap();
    let w = easy_lang_compiler::ssa_wasm::SsaWasmBackend.compile_ssa(&p).expect("wasm");
    if have_node() {
        assert_eq!(run_wasm(&w, "rec").expect("node run"), vec!["13"]);
    }
}

#[test]
fn refs_and_records_are_in_wasm_subset() {
    // sanity: a program using ref cells + records reports supported.
    let mut f = FnBuilder::new("main", &[]);
    let z = f.const_i64(0);
    let cell = f.ref_new(z);
    let rec = f.new_rec(&[("v", cell)]);
    let _ = f.field_get(rec, "v");
    let mut pb = ProgramBuilder::new(); pb.add(f.finish()); let p = pb.build().unwrap();
    assert!(easy_lang_compiler::ssa_wasm::ssa_wasm_supported(&p));
}

#[test]
fn zero_capture_closure_wasm() {
    // lambda (x)->x*2 ; main: f = closure(lam); apply(f,[5]) -> 10
    let mut lam = FnBuilder::new("lam", &[("x", Ty::I64)]);
    let x = lam.load("x").unwrap(); let two = lam.const_i64(2);
    let r = lam.bin(BinOp::Mul, x, two); lam.ret(r);
    let mut main = FnBuilder::new("main", &[]);
    let f = main.make_closure(1, &[]);
    let arg = main.const_i64(5);
    let out = main.apply(f, &[arg]);
    main.print(out);
    let mut pb = ProgramBuilder::new(); pb.add(main.finish()); pb.add(lam.finish());
    let p = pb.build().unwrap();
    let w = easy_lang_compiler::ssa_wasm::SsaWasmBackend.compile_ssa(&p).expect("wasm");
    if have_node() {
        assert_eq!(run_wasm(&w, "clo0").expect("node run"), vec!["10"]);
    }
}

#[test]
fn capturing_closure_wasm() {
    // lambda (k,x)->x+k ; main: k=10; f=closure(lam,[k]); apply(f,[5]) -> 15
    let mut lam = FnBuilder::new("lam", &[("k", Ty::I64), ("x", Ty::I64)]);
    let k = lam.load("k").unwrap(); let x = lam.load("x").unwrap();
    let r = lam.bin(BinOp::Add, x, k); lam.ret(r);
    let mut main = FnBuilder::new("main", &[]);
    let k = main.const_i64(10);
    let f = main.make_closure(1, &[k]);
    let arg = main.const_i64(5);
    let out = main.apply(f, &[arg]);
    main.print(out);
    let mut pb = ProgramBuilder::new(); pb.add(main.finish()); pb.add(lam.finish());
    let p = pb.build().unwrap();
    let w = easy_lang_compiler::ssa_wasm::SsaWasmBackend.compile_ssa(&p).expect("wasm");
    if have_node() {
        assert_eq!(run_wasm(&w, "clo1").expect("node run"), vec!["15"]);
    }
}
