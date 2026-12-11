// Jade: closures capture container (list) variables by reference -- since lists are cell-backed,
// mutating a captured list inside a lambda/higher-order body propagates to the outer variable.
// This unlocks reference-style side effects (e.g. forEach writing into a captured list) and `also`
// element mutations on the receiver.
use easy_lang_compiler::jade;

#[test]
fn mutate_captured_list_in_for_each() {
    let src = "fun main() { var xs = [0,0,0]\nval idx = [0,1,2]\nidx.forEach { i -> xs[i] = (i+1)*10 }\nprint(xs.join(\"-\")) }";
    assert_eq!(jade::run(src).unwrap(), vec!["10-20-30"]);
}

#[test]
fn also_mutates_receiver_list() {
    let src = "fun main() { var xs = [0, 0]\nxs.also { l -> l[0] = 9 }\nprint(xs.join(\"-\")) }";
    assert_eq!(jade::run(src).unwrap(), vec!["9-0"]);
}

#[test]
fn also_returns_receiver_after_mutation() {
    let src = "fun main() { var xs = [1,2,3]\nval r = xs.also { l -> l[0] = 100 }\nprint(r.join(\"-\")) }";
    assert_eq!(jade::run(src).unwrap(), vec!["100-2-3"]);
}

#[test]
fn captured_list_accumulator() {
    let src = "fun main() { var acc = [0,0,0]\nval src2 = [10,20,30]\nsrc2.forEach { v -> acc[0] = acc[0] + v }\nprint(acc[0]) }";
    // (mutating acc[0] inside the lambda writes the shared cell)
    assert_eq!(jade::run(src).unwrap(), vec!["60"]);
}
