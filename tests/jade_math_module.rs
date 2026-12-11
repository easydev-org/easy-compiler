// Jade: multi-module std. `abs/min/max` are now Jade source in the always-imported `std` module
// (no longer VM builtins), and a second opt-in module `math` (import math) provides gcd/clamp.
use easy_lang_compiler::jade;

#[test]
fn abs_min_max_are_jade_std() {
    assert_eq!(jade::run("fun main() { print(abs(-5))\nprint(abs(5)) }").unwrap(), vec!["5", "5"]);
    assert_eq!(jade::run("fun main() { print(min(3,7))\nprint(max(3,7)) }").unwrap(), vec!["3", "7"]);
    assert_eq!(jade::run("fun main() { print(min(9,2) + max(9,2)) }").unwrap(), vec!["11"]);
}

#[test]
fn math_module_gcd() {
    assert_eq!(jade::run("import math\nfun main() { print(gcd(12, 18)) }").unwrap(), vec!["6"]);
    assert_eq!(jade::run("import math\nfun main() { print(gcd(0, 5))\nprint(gcd(-12, 18)) }").unwrap(), vec!["5", "6"]);
}

#[test]
fn math_module_clamp() {
    assert_eq!(jade::run("import math\nfun main() { print(clamp(15, 0, 10))\nprint(clamp(-3, 0, 10))\nprint(clamp(5, 0, 10)) }").unwrap(), vec!["10", "0", "5"]);
}

#[test]
fn math_symbols_available_with_import() {
    // gcd/clamp come from `import math`; with the import they resolve and run.
    assert_eq!(jade::run("import math
fun main() { print(gcd(24, 36))
print(clamp(100, 0, 50)) }").unwrap(), vec!["12", "50"]);
}
