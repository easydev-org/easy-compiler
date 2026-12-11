use easy_lang_compiler::fluorite;
use easy_lang_compiler::ssa::Interp;

fn interp(src: &str) -> Vec<String> {
    let p = fluorite::lower_ssa(src).unwrap();
    Interp::run_program(&p).unwrap()
}

#[test]
fn fluorite_resume() {
    let resume = "effect Ask { question : Int -> Int }\nfun main() {\nhandle Ask { question(x, k) => { resume k (x + 1) } } in {\nlet a: Int = perform question(41)\nprint(a)\n}\n}";
    assert_eq!(interp(resume), fluorite::run(resume).unwrap());
    assert_eq!(interp(resume), vec!["42".to_string()]);
}

#[test]
fn fluorite_no_resume() {
    let noresume = "effect Ask { question : Int -> Int }\nfun main() {\nhandle Ask { question(x, k) => { print(x) } } in {\nlet a: Int = perform question(7)\nprint(999)\n}\nprint(0)\n}";
    assert_eq!(interp(noresume), fluorite::run(noresume).unwrap());
    assert_eq!(interp(noresume), vec!["7".to_string(), "0".to_string()]);
}
