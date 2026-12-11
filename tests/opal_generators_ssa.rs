// Opal generators and async/await/spawn run on the canonical SSA IR (no stack IR): the SSA
// interpreter models resumable coroutines (Yield/resume) and cooperative tasks.
use easy_lang_compiler::{opal, ssa::Interp};

fn run(src: &str) -> Vec<String> {
    Interp::run_program(&opal::to_ssa(src).expect("opal->ssa")).unwrap()
}

#[test]
fn generator_for_loop() {
    assert_eq!(run("fn count(n) { let i = 0\nwhile i < n { yield i\ni = i + 1 } }\nfor x in count(3) { print(x) }"),
               vec!["0", "1", "2"]);
}

#[test]
fn generator_accumulate() {
    assert_eq!(run("fn sq(n) { let i = 1\nwhile i <= n { yield i * i\ni = i + 1 } }\nlet s = 0\nfor v in sq(4) { s = s + v }\nprint(s)"),
               vec!["30"]);
}

#[test]
fn generator_next_interleaved() {
    assert_eq!(run("fn sq(n) { let i = 1\nwhile i <= n { yield i * i\ni = i + 1 } }\nlet g = sq(2)\nprint(next(g))\nprint(next(g))"),
               vec!["1", "4"]);
    assert_eq!(run("fn one() { yield 42 }\nlet g = one()\nprint(next(g))\nprint(next(g))"),
               vec!["42", "0"]);
}

#[test]
fn async_spawn_await() {
    assert_eq!(run("async fn worker() { print(1)\nprint(2) }\nlet h = spawn(worker())\nprint(0)\nawait h\nprint(3)"),
               vec!["0", "1", "2", "3"]);
    assert_eq!(run("async fn a() { print(\"a\") }\nasync fn b() { print(\"b\") }\nlet ha = spawn(a())\nlet hb = spawn(b())\nawait ha\nawait hb\nprint(\"done\")"),
               vec!["a", "b", "done"]);
}
