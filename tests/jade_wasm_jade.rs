// Jade -> wasm backend, end-to-end: compile Jade source through lower_ssa + ssa_wasm and EXECUTE the
// resulting module under node. Covers the higher-order / collection surface (map/filter/sum/chunked/
// windowed/associate/zipWithNext/groupBy/distinct/indexOf/contains) and the collection properties
// (.size/.isEmpty). Fixes exercised: static-closure resolution across blocks (pre-scan), reachability
// stubbing of unreachable higher-order helpers, and the i64.rem_s opcode (was div_u).
use easy_lang_compiler::{jade, ssa_wasm};

fn have_node() -> bool {
    std::process::Command::new("node").arg("--version").output().map(|o| o.status.success()).unwrap_or(false)
}

fn run_jade_wasm(src: &str, tag: &str) -> Option<Vec<String>> {
    let p = jade::lower_ssa(src).ok()?;
    let w = ssa_wasm::SsaWasmBackend.compile_ssa(&p).ok()?;
    let path = format!("/tmp/jade_wasm_{}.wasm", tag);
    std::fs::write(&path, &w).ok()?;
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
    std::fs::write("/tmp/jade_wasm_harness.js", js).ok()?;
    let o = std::process::Command::new("node").arg("/tmp/jade_wasm_harness.js").arg(&path).output().ok()?;
    let _ = std::fs::remove_file(&path);
    let s = String::from_utf8_lossy(&o.stdout);
    let s = s.trim();
    if !s.starts_with('[') { return None; }
    let inner = s.trim_start_matches('[').trim_end_matches(']');
    if inner.is_empty() { return Some(vec![]); }
    Some(inner.split(',').map(|x| x.trim().trim_matches('"').to_string()).collect())
}

#[test]
fn higher_order_and_collections_on_wasm() {
    if !have_node() { eprintln!("node not available; skipping wasm execution"); return; }
    // map / filter (predicate uses %), sum.
    assert_eq!(run_jade_wasm("fun main() { val m = [1,2,3].map { x -> x * 2 }\nprint(m[0])\nprint(m[1])\nprint(m[2]) }", "map").unwrap(), vec!["2","4","6"]);
    assert_eq!(run_jade_wasm("fun main() { print([1,2,3,4].filter { x -> x % 2 == 0 }.len()) }", "filter").unwrap(), vec!["2"]);
    assert_eq!(run_jade_wasm("fun main() { print([1,2,3].sum()) }", "sum").unwrap(), vec!["6"]);
    // chunked / windowed nested lists.
    assert_eq!(run_jade_wasm("fun main() { val c = [1,2,3,4,5].chunked(2)\nprint(c.size)\nprint(c[0].len())\nprint(c[2][0]) }", "chunked").unwrap(), vec!["3","2","5"]);
    assert_eq!(run_jade_wasm("fun main() { val w = [1,2,3,4].windowed(3)\nprint(w.size)\nprint(w[1][2]) }", "windowed").unwrap(), vec!["2","4"]);
    // associate / associateWith / zipWithNext / groupBy.
    assert_eq!(run_jade_wasm("fun main() { val m = [1,2,3].associateWith { x -> x * 10 }\nprint(m.getOrDefault(2, 0)) }", "assocw").unwrap(), vec!["20"]);
    assert_eq!(run_jade_wasm("fun main() { val m = [1,2].associate { x -> (x * 10, x) }\nprint(m.getOrDefault(20, 0)) }", "assoc").unwrap(), vec!["2"]);
    assert_eq!(run_jade_wasm("fun main() { print([1,2,3].zipWithNext().size) }", "zwn").unwrap(), vec!["2"]);
    assert_eq!(run_jade_wasm("fun main() { val g = [1,2,3,4].groupBy { x -> x % 2 }\nprint(g.size) }", "groupby").unwrap(), vec!["2"]);
    // distinct / indexOf / contains (IndexOf/Contains builtins + i64.rem_s fix).
    assert_eq!(run_jade_wasm("fun main() { print([1,2,2,3,1].distinct().len()) }", "distinct").unwrap(), vec!["3"]);
    assert_eq!(run_jade_wasm("fun main() { print([10,20].indexOf(20))\nprint([10,20].indexOf(99)) }", "indexof").unwrap(), vec!["1","-1"]);
    assert_eq!(run_jade_wasm("fun main() { print([1,2,3].contains(2))\nprint([1,2,3].contains(9)) }", "contains").unwrap(), vec!["1","0"]);
}

#[test]
fn flatten_zipwith_sorted_on_wasm() {
    if !have_node() { return; }
    assert_eq!(run_jade_wasm("fun main() { print([[1,2],[3,4]].flatten().len()) }", "flatten").unwrap(), vec!["4"]);
    assert_eq!(run_jade_wasm("fun main() { print([1,2,3].zipWith([10,20,30]) { a, b -> a + b }.len()) }", "zipwith").unwrap(), vec!["3"]);
    // sorted/sortedDescending now build the copy with an append loop (was [] + self, which crashed).
    assert_eq!(run_jade_wasm("import collections\nfun main() { val s: [i64] = [3,1,2].sorted()\nprint(s[0])\nprint(s[2]) }", "sorted").unwrap(), vec!["1","3"]);
    assert_eq!(run_jade_wasm("import collections\nfun main() { val d: [i64] = [3,1,4,1,5].sortedDescending()\nprint(d[0])\nprint(d[4]) }", "sorteddesc").unwrap(), vec!["5","1"]);
}

#[test]
fn nested_generators_on_wasm() {
    if !have_node() { return; }
    // Nested generator: inner's yields must not clobber outer's (per-instance buffers).
    assert_eq!(run_jade_wasm("fun inner(k: i64) -> i64 { yield(k)\nyield(k*10) }\nfun outer() -> i64 { for i in [1,2] { for v in inner(i) { yield(v) } } }\nfun main() { for v in outer() { print(v) } }", "nestgen").unwrap(), vec!["1","10","2","20"]);
    assert_eq!(run_jade_wasm("fun g(a: i64) -> i64 { yield(a)\nyield(a+1) }\nfun main() { val x = g(10)\nval y = g(20)\nfor v in x { print(v) }\nfor v in y { print(v) } }", "twogen").unwrap(), vec!["10","11","20","21"]);
}

#[test]
fn sorted_by_on_wasm() {
    if !have_node() { return; }
    // sortedBy/sortedByDescending are builtins now (inline lambda -> static CallInd), so they run on wasm.
    assert_eq!(run_jade_wasm("fun main() { val s = [3,1,2].sortedBy { x -> x }\nprint(s[0])\nprint(s[1])\nprint(s[2]) }", "sb_asc").unwrap(), vec!["1","2","3"]);
    assert_eq!(run_jade_wasm("fun main() { val s = [3,1,2].sortedByDescending { x -> x }\nprint(s[0])\nprint(s[1])\nprint(s[2]) }", "sb_desc").unwrap(), vec!["3","2","1"]);
}

#[test]
fn lazy_generator_for_loop_on_wasm() {
    if !have_node() { return; }
    assert_eq!(run_jade_wasm("fun g() -> i64 { yield(1)\nyield(2)\nyield(3) }\nfun main() { for v in g() { print(v) } }", "lazygen").unwrap(), vec!["1","2","3"]);
    assert_eq!(run_jade_wasm("fun g() -> i64 { yield(1)\nyield(2)\nyield(3)\nyield(4) }\nfun main() { var c=0\nfor v in g() { print(v)\nc=c+1\nif c>=2 { break } } }", "lazybreak").unwrap(), vec!["1","2"]);
}
