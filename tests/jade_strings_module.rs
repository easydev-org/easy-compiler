// Jade: a fourth std module `import strings` with Jade-source string helpers:
// isBlank, capitalize, repeatTimes, padStart, padEnd.
use easy_lang_compiler::jade;

#[test]
fn is_blank() {
    assert_eq!(jade::run("import strings\nfun main() { print(\"  \".isBlank())\nprint(\"x\".isBlank()) }").unwrap(), vec!["true", "false"]);
}

#[test]
fn capitalize() {
    assert_eq!(jade::run("import strings\nfun main() { print(\"hello\".capitalize()) }").unwrap(), vec!["Hello"]);
    assert_eq!(jade::run("import strings\nfun main() { print(\"\".capitalize() == \"\") }").unwrap(), vec!["true"]);
}

#[test]
fn repeat_times() {
    assert_eq!(jade::run("import strings\nfun main() { print(\"ab\".repeatTimes(3)) }").unwrap(), vec!["ababab"]);
    assert_eq!(jade::run("import strings\nfun main() { print(\"x\".repeatTimes(0)) }").unwrap(), vec![""]);
}

#[test]
fn pad_start_end() {
    assert_eq!(jade::run("import strings\nfun main() { print(\"[\" + \"7\".padStart(3) + \"]\") }").unwrap(), vec!["[  7]"]);
    assert_eq!(jade::run("import strings\nfun main() { print(\"[\" + \"7\".padEnd(3) + \"]\") }").unwrap(), vec!["[7  ]"]);
}
