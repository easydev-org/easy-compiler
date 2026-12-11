use easy_lang_compiler::mica;
use easy_lang_compiler::ssa::Interp;

fn interp(src: &str) -> Vec<String> {
    let p = mica::lower_ssa(src).unwrap();
    Interp::run_program(&p).unwrap()
}

#[test]
fn mica_ssa_matches_evaluator() {
    let cases = [
        "function main() {\nlet a = 5;\nlet b = a + 3;\nconsole.log(b);\n}",
        "function main() {\nlet p = {x: 1, y: 2};\nconsole.log(p.x + p.y);\n}",
        "function main() {\nlet p: {x: Int, y: Int} = {x: 1, y: 2, z: 3};\nconsole.log(p.x + p.y);\n}",
    ];
    for src in cases {
        assert_eq!(interp(src), mica::run(src).unwrap(), "ssa == evaluator for {:?}", src);
    }
}

#[test]
fn mica_ssa_records_and_print() {
    // print a whole object -> sorted `{k: v, …}`
    let src = "function main() {\nlet p = {x: 1, y: 2};\nconsole.log(p);\n}";
    assert_eq!(interp(src), vec!["{x: 1, y: 2}".to_string()]);
    assert_eq!(interp(src), mica::run(src).unwrap());
}
