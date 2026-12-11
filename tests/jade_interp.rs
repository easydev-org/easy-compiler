// Jade: string interpolation -- "$name" and "${expr}" (Kotlin-style).
use easy_lang_compiler::jade;

#[test]
fn interpolation_basics() {
    assert_eq!(jade::run("fun main() { val name = \"bob\"\nprint(\"hi $name!\") }").unwrap(), vec!["hi bob!"]);
    assert_eq!(jade::run("fun main() { val x = 21\nprint(\"x2 = ${x * 2}\") }").unwrap(), vec!["x2 = 42"]);
    assert_eq!(jade::run("fun main() { val a = 1\nval b = 2\nprint(\"$a+$b=${a + b}\") }").unwrap(), vec!["1+2=3"]);
}

#[test]
fn interpolation_types() {
    assert_eq!(jade::run("fun main() { val n = 42\nprint(\"n=$n\") }").unwrap(), vec!["n=42"]);
    assert_eq!(jade::run("fun main() { val b = true\nprint(\"b=$b\") }").unwrap(), vec!["b=true"]);
}

#[test]
fn plain_strings_unaffected() {
    assert_eq!(jade::run("fun main() { print(\"no interp here\") }").unwrap(), vec!["no interp here"]);
    // unknown name in interpolation is a type error
    assert!(jade::lower_ssa("fun main() { print(\"x=$nope\") }").is_err());
}
