// Jade: object singletons -- `object Config { val x = ..; fun f().. }` with static member
// access `Config.x` / `Config.f(...)`. `val`s are inlined at use; `fun`s lower to top-level
// `__obj_<obj>_<name>` functions.
use easy_lang_compiler::jade;

#[test]
fn object_val_members() {
    assert_eq!(jade::run("object Config { val port = 8080 }\nfun main() { print(Config.port) }").unwrap(), vec!["8080"]);
    assert_eq!(jade::run("object Name { val first = \"Jade\" }\nfun main() { print(Name.first) }").unwrap(), vec!["Jade"]);
    // val participates in expressions
    assert_eq!(jade::run("object C { val base = 100 }\nfun main() { print(C.base + 1)\nprint(C.base * 2) }").unwrap(), vec!["101", "200"]);
}

#[test]
fn object_methods() {
    assert_eq!(jade::run("object Math { fun square(x: i64) -> i64 { return x * x } }\nfun main() { print(Math.square(7)) }").unwrap(), vec!["49"]);
    // methods can call sibling object methods
    let src = "object M { fun sq(x: i64) -> i64 { return x * x }\nfun quad(x: i64) -> i64 { return M.sq(x) * M.sq(x) } }\nfun main() { print(M.quad(3)) }";
    assert_eq!(jade::run(src).unwrap(), vec!["81"]);
}

#[test]
fn object_method_with_defaults() {
    assert_eq!(jade::run("object Math { fun inc(x: i64, by: i64 = 1) -> i64 { return x + by } }\nfun main() { print(Math.inc(10))\nprint(Math.inc(10, 5)) }").unwrap(), vec!["11", "15"]);
}

#[test]
fn object_val_in_loop_and_lambda() {
    assert_eq!(jade::run("object Cfg { val amount = 5 }\nfun main() { var s = 0\nfor i in 0 until 3 { s = s + Cfg.amount }\nprint(s) }").unwrap(), vec!["15"]);
    assert_eq!(jade::run("object C { val k = 10 }\nfun main() { val xs = [1,2,3]\nprint(xs.map { x -> x * C.k }.sum()) }").unwrap(), vec!["60"]);
}
