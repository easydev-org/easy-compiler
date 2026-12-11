// Fluorite's defining rule: an effect performed with NO enclosing handler must be rejected —
// including when the `perform` appears inside an expression (let-init / return / call arg),
// not just as a bare statement.
use easy_lang_compiler::fluorite;

#[test]
fn unhandled_perform_in_expression_is_rejected() {
    let let_init = "effect Ask { question : Int -> Int }\nfun main() {\nlet a: Int = perform question(1)\nprint(a)\n}";
    assert!(fluorite::lower_ssa(let_init).is_err(), "let x = perform op() with no handler must be rejected");

    let ret = "effect Ask { question : Int -> Int }\nfun f() -> Int {\nreturn perform question(1)\n}";
    assert!(fluorite::lower_ssa(ret).is_err(), "return perform op() with no handler must be rejected");
}

#[test]
fn handled_perform_in_expression_is_accepted() {
    let ok = "effect Ask { question : Int -> Int }\nfun main() {\nhandle Ask { question(x, k) => { resume k (x + 1) } } in {\nlet a: Int = perform question(41)\nprint(a)\n}\n}";
    assert!(fluorite::lower_ssa(ok).is_ok(), "handled perform must be accepted");
}
