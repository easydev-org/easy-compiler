// Jade: list higher-order methods map / filter / forEach taking a lambda (with trailing-lambda
// call syntax `xs.map { x -> ... }`).
use easy_lang_compiler::jade;

#[test]
fn list_map() {
    assert_eq!(jade::run("fun main() { val xs = [1,2,3]\nval ys = xs.map { x -> x * 2 }\nprint(len(ys))\nprint(ys[2]) }").unwrap(), vec!["3", "6"]);
}

#[test]
fn list_filter() {
    assert_eq!(jade::run("fun main() { val xs = [1,2,3,4,5]\nval ev = xs.filter { x -> x % 2 == 0 }\nprint(len(ev))\nprint(ev[0]) }").unwrap(), vec!["2", "2"]);
}

#[test]
fn list_for_each() {
    assert_eq!(jade::run("fun main() { val xs = [10,20,30]\nxs.forEach { x -> println(x) } }").unwrap(), vec!["10", "20", "30"]);
}

#[test]
fn chained_map_filter() {
    // [1,2,3,4] filter >2 = [3,4], map *10 = [30,40]
    let src = "fun main() { val xs = [1,2,3,4]\nval r = xs.filter { x -> x > 2 }.map { x -> x * 10 }\nprint(len(r))\nprint(r[0])\nprint(r[1]) }";
    assert_eq!(jade::run(src).unwrap(), vec!["2", "30", "40"]);
}

#[test]
fn map_needs_lambda_and_typed() {
    assert!(jade::lower_ssa("fun main() { val xs = [1,2]\nval ys = xs.map(5)\nprint(len(ys)) }").is_err(), "map needs a lambda");
    // filter lambda must return bool
    assert!(jade::lower_ssa("fun main() { val xs = [1,2]\nval ys = xs.filter { x -> x }\nprint(len(ys)) }").is_err(), "filter needs bool");
}

#[test]
fn lambda_capture_in_map() {
    assert_eq!(jade::run("fun main() { val k = 10\nval xs = [1,2,3]\nval ys = xs.map { x -> x + k }\nprint(ys[0] + ys[2]) }").unwrap(), vec!["24"]);
}
