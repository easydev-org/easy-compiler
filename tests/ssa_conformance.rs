//! SSA unification conformance matrix: which languages lower to the canonical SSA IR and
//! produce correct output on the shared interpreter (same semantics as their evaluator).
//!
//! This is the objective's scoreboard. Languages are added here as they migrate from their
//! bespoke evaluator / legacy stack IR to `lower_ssa`.

use easy_lang_compiler::ssa::Interp;

fn run_ssa(p: easy_lang_compiler::ssa::Program) -> Vec<String> {
    Interp::run_program(&p).expect("ssa run")
}

// helper macro: language X, expr source, expected output
macro_rules! conforms {
    ($name:ident, $lower:path, $src:expr, $expect:expr) => {
        #[test]
        fn $name() {
            let p = $lower($src).expect("lower_ssa");
            assert_eq!(run_ssa(p), $expect);
        }
    };
}

conforms!(spinel, easy_lang_compiler::spinel::lower_ssa, "fn main() {\nval x = 6 * 7\nprintln(x)\n}", vec!["42".to_string()]);
conforms!(mica, easy_lang_compiler::mica::lower_ssa, "function main() {\nlet p = {x: 1, y: 2};\nconsole.log(p.x + p.y);\n}", vec!["3".to_string()]);
conforms!(jade, easy_lang_compiler::jade::lower_ssa, "fun main() { val x: i64 = 6 * 7\nprint(x) }", vec!["42".to_string()]);
conforms!(obsidian, easy_lang_compiler::obsidian::lower_ssa, "module M = struct let base = 40 end\nlet main u = print_int (M.base + 2)", vec!["42".to_string()]);
conforms!(diamond, easy_lang_compiler::diamond::lower_ssa, "fn main() { print(2 + 3 * 4) }", vec!["14".to_string()]);
conforms!(tourmaline, easy_lang_compiler::tourmaline::lower_ssa, "function main()\nlet a = zeros(3)\na[1] = 10\na[2] = 20\na[3] = 30\nlet b = a .+ 1\nprintln(b)\nend", vec!["[11 21 31]".to_string()]);
// Quartz needs the live= marker from the interpreter; run via run_program_full.
#[test]
fn quartz_conforms() {
    use easy_lang_compiler::ssa::Interp;
    let src = "class Box { var v: Int\n}\nfunc main() { var a: Box = Box(); a.v = 5; print(a.v); }";
    let p = easy_lang_compiler::quartz::lower_ssa(src).unwrap();
    let it = Interp::run_program_full(&p).unwrap();
    let mut out = it.output.clone();
    out.push(format!("live={}", it.live_objects()));
    assert_eq!(out, vec!["5".to_string(), "live=0".to_string()]);
}
conforms!(graphite, easy_lang_compiler::graphite::lower_ssa, "fn main() { let a: i64 = 40; let b: i64 = a; print(a + b); }", vec!["80".to_string()]);
// Amber needs the event loop (drain microtasks + minor GC) for its markers.
#[test]
fn amber_conforms() {
    use easy_lang_compiler::ssa::Interp;
    let src = "func main() { var a = new Obj(); var b = new Obj(); print(0); }";
    let p = easy_lang_compiler::amber::lower_ssa(src).unwrap();
    let it = Interp::run_event_loop(&p).unwrap();
    let mut out = it.output.clone();
    out.push(format!("young={} old={}", it.young_live(), it.old_live()));
    assert_eq!(out, vec!["0".to_string(), "young=0 old=2".to_string()]);
}
conforms!(onyx, easy_lang_compiler::onyx::lower_ssa, "def main do\nsend(self, (\"hello\", 1))\nsend(self, (\"bye\", 2))\nprint(recv {bye})\nprint(recv {hello})\nprint(recv {missing})\nend", vec!["bye=2".to_string(), "hello=1".to_string(), "none".to_string()]);
conforms!(fluorite, easy_lang_compiler::fluorite::lower_ssa, "effect Ask { question : Int -> Int }\nfun main() {\nhandle Ask { question(x, k) => { resume k (x + 1) } } in {\nlet a: Int = perform question(41)\nprint(a)\n}\n}", vec!["42".to_string()]);
conforms!(slate, easy_lang_compiler::slate::lower_ssa, "(def m (hash-map 1 10))\n(def m2 (assoc m 2 20))\n(println (count m))\n(println (count m2))", vec!["1".to_string(), "2".to_string()]);
// Basalt & Opal reach SSA via the stack->SSA converter (they already emit stack ir::Program).
#[test]
fn basalt_conforms_via_stack_to_ssa() {
    use easy_lang_compiler::ssa::Interp;
    let p = easy_lang_compiler::basalt::to_ir_program("func main() { var s = 0\nvar i = 1\nwhile i <= 5 { s = s + i\ni = i + 1 }\nprint(s) }").unwrap();
    let ssa = easy_lang_compiler::stack_to_ssa::convert(&p).unwrap();
    assert_eq!(Interp::run_program(&ssa).unwrap(), vec!["15".to_string()]);
}

#[test]
fn opal_conforms_via_stack_to_ssa() {
    use easy_lang_compiler::ssa::Interp;
    let p = easy_lang_compiler::opal::to_ir_program("print(6 * 7)").unwrap();
    let ssa = easy_lang_compiler::stack_to_ssa::convert(&p).unwrap();
    assert_eq!(Interp::run_program(&ssa).unwrap(), vec!["42".to_string()]);
}
