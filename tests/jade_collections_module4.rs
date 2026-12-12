// Jade: nested-list construction and the operators it unlocks — chunked / windowed / associate /
// associateWith — plus tuple (pair) literals. Written as ordinary language surface lowering onto the
// existing Len/ListGet/Append/NewDict ops, so interpreter and native AOT agree.
use easy_lang_compiler::jade;

fn run(src: &str) -> Vec<String> { jade::run(src).unwrap() }

#[test]
fn nested_list_construction() {
    // A declared [[T]] can start empty and be built with `+ [ inner ]`; nesting indexes all levels.
    assert_eq!(run("fun main() { var out: [[i64]] = []\nvar g: [i64] = [1,2]\nout = out + [g]\nprint(out.len())\nprint(out[0].len())\nprint(out[0][1]) }"),
               vec!["1", "2", "2"]);
    assert_eq!(run("fun main() { val x = [[1,2],[3,4]]\nprint(x.size)\nprint(x[1][0]) }"), vec!["2", "3"]);
}

#[test]
fn chunked() {
    assert_eq!(run("fun main() { print([1,2,3,4,5].chunked(2).size) }"), vec!["3"]);
    let src = "fun main() { val c = [1,2,3,4,5].chunked(2)\nprint(c[0].len())\nprint(c[1].len())\nprint(c[2].len())\nprint(c[2][0]) }";
    assert_eq!(run(src), vec!["2", "2", "1", "5"]);
}

#[test]
fn windowed() {
    assert_eq!(run("fun main() { print([1,2,3,4].windowed(2).size) }"), vec!["3"]);
    let src = "fun main() { val w = [1,2,3,4].windowed(3)\nprint(w.size)\nprint(w[0][0])\nprint(w[1][2]) }";
    assert_eq!(run(src), vec!["2", "1", "4"]);
}

#[test]
fn associate_variants() {
    assert_eq!(run("fun main() { val m = [1,2,3].associateWith { x -> x * 10 }\nprint(m.getOrDefault(2, 0)) }"), vec!["20"]);
    assert_eq!(run("fun main() { val m = [1,2].associate { x -> (x * 10, x) }\nprint(m.getOrDefault(20, 0)) }"), vec!["2"]);
    assert_eq!(run("fun main() { print([1,2,3].associate { x -> (x, x*x) }.size) }"), vec!["3"]);
}

#[test]
fn pair_literals() {
    assert_eq!(run("fun main() { val p = (1, 2)\nprint(p.first)\nprint(p.second) }"), vec!["1", "2"]);
    assert_eq!(run("fun main() { val p = (5, 7)\nprint(p.first + p.second) }"), vec!["12"]);
}
