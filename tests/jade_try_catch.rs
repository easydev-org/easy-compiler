// Jade: `try { expr } catch e { handler }` over the Result model -- Ok(v) yields v; Err(x) binds x
// (the error payload) to the catch variable and yields the handler's value. A bounded error-handling
// construct (Jade's error model is Result-based).
use easy_lang_compiler::jade;

#[test]
fn try_ok_branch() {
    let src = "fun f(r: i64) -> Result<i64, str> { if r > 0 { return Ok(r) } else { return Err(\"neg\") } }\nfun main() { print(try { f(5) } catch e { 0 }) }";
    assert_eq!(jade::run(src).unwrap(), vec!["5"]);
}

#[test]
fn try_err_branch() {
    let src = "fun f(r: i64) -> Result<i64, str> { if r > 0 { return Ok(r) } else { return Err(\"neg\") } }\nfun main() { print(try { f(-3) } catch e { -1 }) }";
    assert_eq!(jade::run(src).unwrap(), vec!["-1"]);
}

#[test]
fn try_catch_in_expression() {
    let src = "fun f(r: i64) -> Result<i64, str> { if r > 0 { return Ok(r) } else { return Err(\"neg\") } }\nfun main() { print(try { f(2) } catch e { 0 } + 100)\nprint(try { f(-1) } catch e { 0 } + 100) }";
    assert_eq!(jade::run(src).unwrap(), vec!["102", "100"]);
}

#[test]
fn try_requires_result() {
    assert!(jade::check("fun main() { print(try { 5 } catch e { 0 }) }").is_err());
}
