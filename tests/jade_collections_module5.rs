// Jade: more Kotlin collection operators that select a Kotlin-grade surface —
//   * flatten()        : [[T]] -> [T]
//   * zipWith(other,f) : combine pairwise into [R] (len = min)
//   * sortedDescending / sortedByDescending (collections module)
// Plus a fix: the prelude's sort/copy helpers no longer do `[] + self` (list concat with a function
// *parameter*), which crashed on the native/wasm backends; they build the copy with an append loop
// instead, so `sorted`/`sortedDescending`/`reversed` now run correctly AOT, not just in the interpreter.
use easy_lang_compiler::jade;

fn run(src: &str) -> Vec<String> { jade::run(src).unwrap() }

#[test]
fn flatten_and_zip_with() {
    assert_eq!(run("fun main() { val f: [i64] = [[1,2],[3,4,5]].flatten()\nprint(f.join(\"-\")) }"), vec!["1-2-3-4-5"]);
    assert_eq!(run("fun main() { print([[1,2],[3]].flatten().len()) }"), vec!["3"]);
    assert_eq!(run("fun main() { val z: [i64] = [1,2,3].zipWith([10,20,30]) { a, b -> a + b }\nprint(z.join(\"-\")) }"), vec!["11-22-33"]);
    assert_eq!(run("fun main() { print([1,2,3].zipWith([10,20]) { a, b -> a * b }.len()) }"), vec!["2"]);
}

#[test]
fn sorted_variants() {
    assert_eq!(run("import collections\nfun main() { print([3,1,2].sorted().join(\"-\")) }"), vec!["1-2-3"]);
    assert_eq!(run("import collections\nfun main() { print([3,1,4,1,5].sortedDescending().join(\"-\")) }"), vec!["5-4-3-1-1"]);
    assert_eq!(run("import collections\nfun main() { print([3,1,2].sortedBy { x -> x }.join(\"-\")) }"), vec!["1-2-3"]);
    assert_eq!(run("import collections\nfun main() { print([3,1,2].sortedByDescending { x -> x }.join(\"-\")) }"), vec!["3-2-1"]);
    assert_eq!(run("fun main() { print([1,2,3].reversed().join(\"-\")) }"), vec!["3-2-1"]);
}
