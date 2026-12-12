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
let out=[]; let inst;
const mod=new WebAssembly.Module(b);
inst=new WebAssembly.Instance(mod,{env:{
  print:(x)=>out.push(x.toString()),
  printstr:(p,l)=>{const m=new Uint8Array(inst.exports.memory.buffer);out.push(Buffer.from(m.slice(Number(p),Number(p)+Number(l))).toString());}
}});
inst.exports.main();
console.log(JSON.stringify(out));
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

#[test]
fn list_len_and_index_wasm() {
    // list = [len,cap, e0, e1, e2] in linear memory; len + index-get work.
    let mut f = FnBuilder::new("main", &[]);
    let a = f.const_i64(10); let b = f.const_i64(20); let c = f.const_i64(30);
    let xs = f.coll_op(CollOp::NewList, &[a, b, c]);
    let l = f.coll_op(CollOp::Len, &[xs]); f.print(l);
    let i0 = f.const_i64(0); let i2 = f.const_i64(2);
    let e0 = f.coll_op(CollOp::ListGet, &[xs, i0]);
    let e2 = f.coll_op(CollOp::ListGet, &[xs, i2]);
    let sum = f.bin(BinOp::Add, e0, e2); f.print(sum);
    let mut pb = ProgramBuilder::new(); pb.add(f.finish());
    let p = pb.build().unwrap();
    let w = easy_lang_compiler::ssa_wasm::SsaWasmBackend.compile_ssa(&p).expect("wasm");
    if have_node() {
        assert_eq!(run_wasm(&w, "list").expect("node run"), vec!["3", "40"]);
    }
}

#[test]
fn generator_yields_wasm() {
    // g(n) yields 0..n into GEN_SCRATCH; GenNew runs it, GenStep drains by cursor.
    let mut g = FnBuilder::new("g", &[("n", Ty::I64)]);
    let z = g.const_i64(0); g.define("i", z);
    g.while_loop(
        |b| { let i = b.load("i")?; let n = b.load("n")?; Ok(b.bin(BinOp::Lt, i, n)) },
        |b| {
            let i = b.load("i")?; b.yield_val(i);
            let i2 = b.load("i")?; let one = b.const_i64(1); let ni = b.bin(BinOp::Add, i2, one); b.define("i", ni); Ok(())
        },
    ).unwrap();
    let r0 = g.const_i64(0); g.ret(r0);
    let mut m = FnBuilder::new("main", &[]);
    let n = m.const_i64(4);
    let gen = m.gen_new(1, &[n]);
    let (v1, _) = m.gen_step(gen); m.print(v1);
    let (v2, _) = m.gen_step(gen); m.print(v2);
    let (v3, _) = m.gen_step(gen); m.print(v3);
    let s = m.bin(BinOp::Add, v1, v2); let s2 = m.bin(BinOp::Add, s, v3); m.print(s2);
    let mut pb = ProgramBuilder::new(); pb.add(m.finish()); pb.add(g.finish());
    let p = pb.build().unwrap();
    let w = easy_lang_compiler::ssa_wasm::SsaWasmBackend.compile_ssa(&p).expect("wasm");
    if have_node() {
        assert_eq!(run_wasm(&w, "gen").expect("node run"), vec!["0", "1", "2", "3"]);
    }
}

#[test]
fn async_task_await_wasm() {
    // async task: SpawnTask bump-allocates an 8-byte cell, runs the task, stores its result; Await loads.
    // inc(41) == 42.
    let mut tf = FnBuilder::new("inc", &[("x", Ty::I64)]);
    let x = tf.load("x").unwrap(); let one = tf.const_i64(1);
    let r = tf.bin(BinOp::Add, x, one); tf.ret(r);
    let mut m = FnBuilder::new("main", &[]);
    let a = m.const_i64(41);
    let h = m.spawn_task(1, &[a]);
    let v = m.await_task(h);
    m.print(v);
    let mut pb = ProgramBuilder::new(); pb.add(m.finish()); pb.add(tf.finish());
    let p = pb.build().unwrap();
    let w = easy_lang_compiler::ssa_wasm::SsaWasmBackend.compile_ssa(&p).expect("wasm");
    if have_node() {
        assert_eq!(run_wasm(&w, "async").expect("node run"), vec!["42"]);
    }
}

#[test]
fn list_concat_wasm() {
    // Jade lowers list `+` as Bin(Add); wasm detects two list operands (list_set) and concatenates.
    // [1,2] + [3,4,5] -> len 5; c[0]+c[4] == 6.
    let mut f = FnBuilder::new("main", &[]);
    let x1 = f.const_i64(1); let x2 = f.const_i64(2);
    let a = f.coll_op(CollOp::NewList, &[x1, x2]);
    let y1 = f.const_i64(3); let y2 = f.const_i64(4); let y3 = f.const_i64(5);
    let b = f.coll_op(CollOp::NewList, &[y1, y2, y3]);
    let c = f.bin(BinOp::Add, a, b);
    let l = f.coll_op(CollOp::Len, &[c]); f.print(l);
    let i0 = f.const_i64(0); let i4 = f.const_i64(4);
    let e0 = f.coll_op(CollOp::ListGet, &[c, i0]);
    let e4 = f.coll_op(CollOp::ListGet, &[c, i4]);
    let sum = f.bin(BinOp::Add, e0, e4); f.print(sum);
    let mut pb = ProgramBuilder::new(); pb.add(f.finish());
    let p = pb.build().unwrap();
    let w = easy_lang_compiler::ssa_wasm::SsaWasmBackend.compile_ssa(&p).expect("wasm");
    if have_node() {
        assert_eq!(run_wasm(&w, "cc").expect("node run"), vec!["5", "6"]);
    }
}

#[test]
fn map_basic_wasm() {
    // map = [count@0][cap@8][k,v pairs from 16]; linear-scan lookup. get + len.
    let mut f = FnBuilder::new("main", &[]);
    let k1 = f.const_i64(1); let v1 = f.const_i64(100); let k2 = f.const_i64(2); let v2 = f.const_i64(200);
    let m = f.coll_op(CollOp::NewDict, &[k1, v1, k2, v2]);
    let key = f.const_i64(2); let got = f.coll_op(CollOp::DictGet, &[m, key]); f.print(got);
    let len = f.coll_op(CollOp::Len, &[m]); f.print(len);
    let mut pb = ProgramBuilder::new(); pb.add(f.finish());
    let p = pb.build().unwrap();
    let w = easy_lang_compiler::ssa_wasm::SsaWasmBackend.compile_ssa(&p).expect("wasm");
    if have_node() {
        assert_eq!(run_wasm(&w, "mapget").expect("node run"), vec!["200", "2"]);
    }
}

#[test]
fn map_insert_update_wasm() {
    // insert new key (50, len grows to 2)
    let mut f = FnBuilder::new("main", &[]);
    let k1 = f.const_i64(1); let v1 = f.const_i64(10); let m = f.coll_op(CollOp::NewDict, &[k1, v1]);
    let k5 = f.const_i64(5); let v5 = f.const_i64(50);
    let m2 = f.coll_op(CollOp::DictSet, &[m, k5, v5]);
    let got = f.coll_op(CollOp::DictGet, &[m2, k5]); f.print(got);
    let len = f.coll_op(CollOp::Len, &[m2]); f.print(len);
    let mut pb = ProgramBuilder::new(); pb.add(f.finish());
    let p = pb.build().unwrap();
    let w = easy_lang_compiler::ssa_wasm::SsaWasmBackend.compile_ssa(&p).expect("wasm");
    if have_node() {
        assert_eq!(run_wasm(&w, "mapins").expect("node run"), vec!["50", "2"]);
    }
    // update existing key (99, len stays 1)
    let mut f = FnBuilder::new("main", &[]);
    let k1 = f.const_i64(1); let v1 = f.const_i64(10); let m = f.coll_op(CollOp::NewDict, &[k1, v1]);
    let k1b = f.const_i64(1); let v99 = f.const_i64(99);
    let m2 = f.coll_op(CollOp::DictSet, &[m, k1b, v99]);
    let got = f.coll_op(CollOp::DictGet, &[m2, k1b]); f.print(got);
    let len = f.coll_op(CollOp::Len, &[m2]); f.print(len);
    let mut pb = ProgramBuilder::new(); pb.add(f.finish());
    let p = pb.build().unwrap();
    let w = easy_lang_compiler::ssa_wasm::SsaWasmBackend.compile_ssa(&p).expect("wasm");
    if have_node() {
        assert_eq!(run_wasm(&w, "mapupd").expect("node run"), vec!["99", "1"]);
    }
}

#[test]
fn string_literal_wasm() {
    // String literals live in a data segment; print goes through the printstr import.
    let mut f = FnBuilder::new("main", &[]);
    let s = f.const_str("hello"); f.print(s);
    let mut pb = ProgramBuilder::new(); pb.add(f.finish());
    let p = pb.build().unwrap();
    let w = easy_lang_compiler::ssa_wasm::SsaWasmBackend.compile_ssa(&p).expect("wasm");
    if have_node() {
        assert_eq!(run_wasm(&w, "slit").expect("node run"), vec!["hello"]);
    }
}

#[test]
fn string_concat_wasm() {
    // "ab" ++ "cd" == "abcd"; and a three-way concat.
    let mut f = FnBuilder::new("main", &[]);
    let a = f.const_str("ab"); let b = f.const_str("cd"); let c = f.bin(BinOp::Add, a, b); f.print(c);
    let mut pb = ProgramBuilder::new(); pb.add(f.finish());
    let p = pb.build().unwrap();
    let w = easy_lang_compiler::ssa_wasm::SsaWasmBackend.compile_ssa(&p).expect("wasm");
    if have_node() {
        assert_eq!(run_wasm(&w, "scat").expect("node run"), vec!["abcd"]);
    }
    let mut f = FnBuilder::new("main", &[]);
    let x = f.const_str("x"); let y = f.const_str("y"); let z = f.const_str("z");
    let d = f.bin(BinOp::Add, x, y); let e = f.bin(BinOp::Add, d, z); f.print(e);
    let mut pb = ProgramBuilder::new(); pb.add(f.finish());
    let p = pb.build().unwrap();
    let w = easy_lang_compiler::ssa_wasm::SsaWasmBackend.compile_ssa(&p).expect("wasm");
    if have_node() {
        assert_eq!(run_wasm(&w, "scat3").expect("node run"), vec!["xyz"]);
    }
}

#[test]
fn string_len_wasm() {
    let mut f = FnBuilder::new("main", &[]);
    let s = f.const_str("hello"); let l = f.coll_op(CollOp::Len, &[s]); f.print(l);
    let mut pb = ProgramBuilder::new(); pb.add(f.finish());
    let w = easy_lang_compiler::ssa_wasm::SsaWasmBackend.compile_ssa(&pb.build().unwrap()).expect("wasm");
    if have_node() { assert_eq!(run_wasm(&w, "slen").expect("node run"), vec!["5"]); }
    // concat then len
    let mut f = FnBuilder::new("main", &[]);
    let a = f.const_str("ab"); let b = f.const_str("cde"); let c = f.bin(BinOp::Add, a, b);
    let l = f.coll_op(CollOp::Len, &[c]); f.print(l);
    let mut pb = ProgramBuilder::new(); pb.add(f.finish());
    let w = easy_lang_compiler::ssa_wasm::SsaWasmBackend.compile_ssa(&pb.build().unwrap()).expect("wasm");
    if have_node() { assert_eq!(run_wasm(&w, "slen2").expect("node run"), vec!["5"]); }
}

#[test]
fn string_compare_wasm() {
    // equality + lexicographic ordering on packed strings.
    let cases: &[(&str, &str, BinOp, &str)] = &[
        ("abc", "abc", BinOp::Eq, "1"),
        ("abc", "abd", BinOp::Eq, "0"),
        ("abc", "abd", BinOp::Lt, "1"),
        ("abd", "abc", BinOp::Gt, "1"),
        ("abc", "abc", BinOp::Le, "1"),
        ("ab", "abc", BinOp::Lt, "1"),
    ];
    for (i, (a, b, op, want)) in cases.iter().enumerate() {
        let mut f = FnBuilder::new("main", &[]);
        let x = f.const_str(a); let y = f.const_str(b); let e = f.bin(*op, x, y); f.print(e);
        let mut pb = ProgramBuilder::new(); pb.add(f.finish());
        let w = easy_lang_compiler::ssa_wasm::SsaWasmBackend.compile_ssa(&pb.build().unwrap()).expect("wasm");
        if have_node() {
            assert_eq!(run_wasm(&w, &format!("scmp{}", i)).expect("node run"), vec![*want]);
        }
    }
}

#[test]
fn string_index_and_substring_wasm() {
    // s[i] -> byte value; substring(s,start,end) -> new packed string.
    let mut f = FnBuilder::new("main", &[]);
    let s = f.const_str("abc"); let i = f.const_i64(1);
    let c = f.coll_op(CollOp::DictGet, &[s, i]); f.print(c); // 'b' = 98
    let mut pb = ProgramBuilder::new(); pb.add(f.finish());
    let w = easy_lang_compiler::ssa_wasm::SsaWasmBackend.compile_ssa(&pb.build().unwrap()).expect("wasm");
    if have_node() { assert_eq!(run_wasm(&w, "sidx").expect("node run"), vec!["98"]); }

    let mut f = FnBuilder::new("main", &[]);
    let s = f.const_str("hello"); let a = f.const_i64(1); let b = f.const_i64(4);
    let sub = f.coll_op(CollOp::Slice, &[s, a, b]); f.print(sub);
    let mut pb = ProgramBuilder::new(); pb.add(f.finish());
    let w = easy_lang_compiler::ssa_wasm::SsaWasmBackend.compile_ssa(&pb.build().unwrap()).expect("wasm");
    if have_node() { assert_eq!(run_wasm(&w, "ssub").expect("node run"), vec!["ell"]); }

    // substring then len
    let mut f = FnBuilder::new("main", &[]);
    let s = f.const_str("hello"); let a = f.const_i64(1); let b = f.const_i64(4);
    let sub = f.coll_op(CollOp::Slice, &[s, a, b]); let l = f.coll_op(CollOp::Len, &[sub]); f.print(l);
    let mut pb = ProgramBuilder::new(); pb.add(f.finish());
    let w = easy_lang_compiler::ssa_wasm::SsaWasmBackend.compile_ssa(&pb.build().unwrap()).expect("wasm");
    if have_node() { assert_eq!(run_wasm(&w, "ssublen").expect("node run"), vec!["3"]); }
}

#[test]
fn string_case_and_trim_wasm() {
    // uppercase
    let mut f = FnBuilder::new("main", &[]);
    let s = f.const_str("hello"); let u = f.builtin(easy_lang_compiler::ir::B::Upper, &[s], Ty::Str); f.print(u);
    let mut pb = ProgramBuilder::new(); pb.add(f.finish());
    let w = easy_lang_compiler::ssa_wasm::SsaWasmBackend.compile_ssa(&pb.build().unwrap()).expect("wasm");
    if have_node() { assert_eq!(run_wasm(&w, "up").expect("node run"), vec!["HELLO"]); }
    // lowercase
    let mut f = FnBuilder::new("main", &[]);
    let s = f.const_str("HELLO"); let u = f.builtin(easy_lang_compiler::ir::B::Lower, &[s], Ty::Str); f.print(u);
    let mut pb = ProgramBuilder::new(); pb.add(f.finish());
    let w = easy_lang_compiler::ssa_wasm::SsaWasmBackend.compile_ssa(&pb.build().unwrap()).expect("wasm");
    if have_node() { assert_eq!(run_wasm(&w, "lo").expect("node run"), vec!["hello"]); }
    // trim
    let mut f = FnBuilder::new("main", &[]);
    let s = f.const_str("  hi  "); let t = f.builtin(easy_lang_compiler::ir::B::Strip, &[s], Ty::Str); f.print(t);
    let mut pb = ProgramBuilder::new(); pb.add(f.finish());
    let w = easy_lang_compiler::ssa_wasm::SsaWasmBackend.compile_ssa(&pb.build().unwrap()).expect("wasm");
    if have_node() { assert_eq!(run_wasm(&w, "trim").expect("node run"), vec!["hi"]); }
    // trim of already-trimmed
    let mut f = FnBuilder::new("main", &[]);
    let s = f.const_str("nospace"); let t = f.builtin(easy_lang_compiler::ir::B::Strip, &[s], Ty::Str); f.print(t);
    let mut pb = ProgramBuilder::new(); pb.add(f.finish());
    let w = easy_lang_compiler::ssa_wasm::SsaWasmBackend.compile_ssa(&pb.build().unwrap()).expect("wasm");
    if have_node() { assert_eq!(run_wasm(&w, "trim2").expect("node run"), vec!["nospace"]); }
}

#[test]
fn string_find_wasm() {
    // find(hay, needle) -> index or -1.
    for (i, (hay, nee, want)) in [
        ("hello world", "world", "6"),
        ("abcabc", "cab", "2"),
        ("hello", "xyz", "-1"),
        ("hello", "he", "0"),
    ].iter().enumerate() {
        let mut f = FnBuilder::new("main", &[]);
        let h = f.const_str(hay); let x = f.const_str(nee);
        let idx = f.builtin(easy_lang_compiler::ir::B::Find, &[h, x], Ty::I64); f.print(idx);
        let mut pb = ProgramBuilder::new(); pb.add(f.finish());
        let w = easy_lang_compiler::ssa_wasm::SsaWasmBackend.compile_ssa(&pb.build().unwrap()).expect("wasm");
        if have_node() {
            assert_eq!(run_wasm(&w, &format!("find{}", i)).expect("node run"), vec![*want]);
        }
    }
}

#[test]
fn string_replace_wasm() {
    // replace(hay, from, to) copies hay replacing each non-overlapping `from` with `to`.
    for (i, (hay, from, to, want)) in [
        ("hello world", "world", "there", "hello there"),
        ("aXbXc", "X", "-", "a-b-c"),
        ("hello", "zzz", "Q", "hello"),
        ("abc", "b", "", "ac"),
    ].iter().enumerate() {
        let mut f = FnBuilder::new("main", &[]);
        let h = f.const_str(hay); let fr = f.const_str(from); let t = f.const_str(to);
        let res = f.builtin(easy_lang_compiler::ir::B::Replace, &[h, fr, t], Ty::Str); f.print(res);
        let mut pb = ProgramBuilder::new(); pb.add(f.finish());
        let w = easy_lang_compiler::ssa_wasm::SsaWasmBackend.compile_ssa(&pb.build().unwrap()).expect("wasm");
        if have_node() {
            assert_eq!(run_wasm(&w, &format!("repl{}", i)).expect("node run"), vec![*want]);
        }
    }
}

#[test]
fn string_split_wasm() {
    // split(hay, sep) -> [str]: verify the number of parts for several inputs.
    for (i, (hay, sep, want)) in [
        ("a,b,c", ",", "3"),
        ("hello", ",", "1"),
        ("a-b-c-d", "-", "4"),
        ("", ",", "1"),
    ].iter().enumerate() {
        let mut f = FnBuilder::new("main", &[]);
        let h = f.const_str(hay); let s = f.const_str(sep);
        let parts = f.builtin(easy_lang_compiler::ir::B::Split, &[h, s], Ty::Unit);
        let l = f.coll_op(CollOp::Len, &[parts]); f.print(l);
        let mut pb = ProgramBuilder::new(); pb.add(f.finish());
        let w = easy_lang_compiler::ssa_wasm::SsaWasmBackend.compile_ssa(&pb.build().unwrap()).expect("wasm");
        if have_node() {
            assert_eq!(run_wasm(&w, &format!("split{}", i)).expect("node run"), vec![*want]);
        }
    }
    // content check: split("hello", ",")[0] is a 1-part string equal to "hello" (same ptr+len bytes).
    let mut f = FnBuilder::new("main", &[]);
    let h = f.const_str("hello"); let s = f.const_str(",");
    let parts = f.builtin(easy_lang_compiler::ir::B::Split, &[h, s], Ty::Unit);
    let i0 = f.const_i64(0); let e = f.coll_op(CollOp::ListGet, &[parts, i0]);
    let lit = f.const_str("hello"); let eq = f.bin(BinOp::Eq, e, lit); f.print(eq);
    let mut pb = ProgramBuilder::new(); pb.add(f.finish());
    let w = easy_lang_compiler::ssa_wasm::SsaWasmBackend.compile_ssa(&pb.build().unwrap()).expect("wasm");
    if have_node() {
        assert_eq!(run_wasm(&w, "splitc").expect("node run"), vec!["1"]);
    }
}

#[test]
fn split_elements_are_strings_wasm() {
    // split()[i] elements are treated as strings (list-of-str tracking).
    let mut f = FnBuilder::new("main", &[]);
    let h = f.const_str("x,y,z"); let sep = f.const_str(",");
    let p = f.builtin(easy_lang_compiler::ir::B::Split, &[h, sep], Ty::Unit);
    let i0 = f.const_i64(0); let e0 = f.coll_op(CollOp::ListGet, &[p, i0]); f.print(e0);
    let i1 = f.const_i64(1); let e1 = f.coll_op(CollOp::ListGet, &[p, i1]); f.print(e1);
    let mut pb = ProgramBuilder::new(); pb.add(f.finish());
    let w = easy_lang_compiler::ssa_wasm::SsaWasmBackend.compile_ssa(&pb.build().unwrap()).expect("wasm");
    if have_node() {
        assert_eq!(run_wasm(&w, "splitstr").expect("node run"), vec!["x", "y"]);
    }
}
