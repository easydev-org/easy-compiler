// Jade: Result combinators as member methods, type-dispatched from list `.map`: a Result receiver's
// `.map{}`/`.andThen{}` lower to Result combinators; a list's `.map{}` stays the list map.
use easy_lang_compiler::jade;

#[test]
fn result_map_member() {
    assert_eq!(jade::run("fun main() { print(Ok(5).map { x -> x * 2 }.okOr(-1)) }").unwrap(), vec!["10"]);
    assert_eq!(jade::run("fun main() { val r: Result<i64, str> = Err(\"e\")\nprint(r.map { x -> x * 2 }.okOr(-1)) }").unwrap(), vec!["-1"]);
}

#[test]
fn result_and_then_member() {
    let src = "fun half(x: i64) -> Result<i64, str> { if x % 2 == 0 { return Ok(x / 2) } else { return Err(\"odd\") } }\nfun main() { print(Ok(10).andThen { x -> half(x) }.okOr(-1))\nprint(Ok(7).andThen { x -> half(x) }.okOr(-1)) }";
    assert_eq!(jade::run(src).unwrap(), vec!["5", "-1"]);
}

#[test]
fn list_map_still_works_alongside() {
    assert_eq!(jade::run("fun main() { print([1,2,3].map { x -> x * 2 }.join(\"-\")) }").unwrap(), vec!["2-4-6"]);
    // both in the same program
    let src = "fun main() { print([1,2,3].map { x -> x + 1 }.sum())\nprint(Ok(4).map { x -> x * 10 }.okOr(-1)) }";
    assert_eq!(jade::run(src).unwrap(), vec!["9", "40"]);
}

#[test]
fn get_or_else_chain() {
    let src = "fun main() { print(Ok(3).map { x -> x + 1 }.andThen { x -> Ok(x * 2) }.getOrElse(-1)) }";
    // Ok(3) -> map +1 -> 4 -> andThen Ok(8) -> getOrElse -> 8
    assert_eq!(jade::run(src).unwrap(), vec!["8"]);
}
