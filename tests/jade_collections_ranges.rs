// Jade: list first/last/isEmpty/count + ranges downTo/step + repeat(n){...}.
use easy_lang_compiler::jade;

#[test]
fn list_first_last_isempty() {
    assert_eq!(jade::run("fun main() { print([10,20,30].first())\nprint([10,20,30].last()) }").unwrap(), vec!["10", "30"]);
    assert_eq!(jade::run("fun main() { val e: [i64] = []\nprint(e.first() ?: -1) }").unwrap(), vec!["-1"]);
    assert_eq!(jade::run("fun main() { print([].isEmpty())\nprint([1].isEmpty()) }").unwrap(), vec!["true", "false"]);
}

#[test]
fn list_count() {
    assert_eq!(jade::run("fun main() { print([1,2,3,4,5].count { x -> x % 2 == 0 }) }").unwrap(), vec!["2"]);
    assert_eq!(jade::run("fun main() { print([1,2,3].count()) }").unwrap(), vec!["3"]);
}

#[test]
fn down_to_and_step() {
    assert_eq!(jade::run("fun main() { var s = 0\nfor i in 3 downTo 1 { s = s * 10 + i }\nprint(s) }").unwrap(), vec!["321"]);
    assert_eq!(jade::run("fun main() { var s = 0\nfor i in 0..10 step 2 { s = s + i }\nprint(s) }").unwrap(), vec!["30"]);
    assert_eq!(jade::run("fun main() { var s = 0\nfor i in 10 downTo 0 step 5 { s = s + i }\nprint(s) }").unwrap(), vec!["15"]);
}

#[test]
fn repeat_n() {
    assert_eq!(jade::run("fun main() { var s = 0\nrepeat(5) { s = s + it }\nprint(s) }").unwrap(), vec!["10"]);
    assert_eq!(jade::run("fun main() { repeat(3) { print(it) } }").unwrap(), vec!["0", "1", "2"]);
}
