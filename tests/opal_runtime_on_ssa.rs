// Opal's own `run` now executes on the canonical SSA pipeline (ssa::Interp) for everything
// except network I/O. All 51 Opal unit tests exercise it; this pins a representative slice
// with Opal/Python-style display (True/False, quoted container strings, tuple parens).
use easy_lang_compiler::opal;

fn out(src: &str) -> Vec<String> { opal::run(src, 5_000_000).unwrap().stdout }

#[test]
fn display_matches_opal() {
    assert_eq!(out("print(True)\nprint(False)"), vec!["True", "False"]);
    assert_eq!(out("print([\"a\",\"b\"])"), vec!["[\"a\", \"b\"]"]);
    assert_eq!(out("print({\"x\":1})"), vec!["{\"x\": 1}"]);
    assert_eq!(out("print((1,2,3))"), vec!["(1, 2, 3)"]);
    assert_eq!(out("print(type((1,2)))"), vec!["tuple"]);
}

#[test]
fn builtins_and_mutation_on_ssa() {
    assert_eq!(out("let xs=[1,2,3]\nxs.append(4)\nprint(len(xs))\nprint(xs.pop())\nprint(len(xs))"), vec!["4","4","3"]);
    assert_eq!(out("let d={\"b\":2}\nd.update({\"b\":20,\"x\":5})\nprint(d[\"b\"])\nprint(d[\"x\"])"), vec!["20","5"]);
    assert_eq!(out("let s=set([1])\ns.add(2)\ns.add(2)\nprint(len(s))"), vec!["2"]);
    assert_eq!(out("print(\"%s is %d years\" % [\"Bob\", 30])"), vec!["Bob is 30 years"]);
}

#[test]
fn generators_and_async_on_ssa() {
    assert_eq!(out("fn count(n) { let i = 0\nwhile i < n { yield i\ni = i + 1 } }\nfor x in count(3) { print(x) }"), vec!["0","1","2"]);
    assert_eq!(out("async fn w() { print(1)\nprint(2) }\nlet h = spawn(w())\nprint(0)\nawait h\nprint(3)"), vec!["0","1","2","3"]);
}
