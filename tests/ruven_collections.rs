// Ruven (Rust-like, ownership) collections: list literals `[a, b, c]`, indexing `xs[i]`, and methods
// len/get/push/first/last/sum/min/max/contains/indexOf/count/reversed, all lowered to the shared SSA
// CollOp/Append builtins so the interpreter and native AOT agree. (join is interpreter-only for now —
// native has no string-join builtin yet; it is covered by a plain-language example below.)
use easy_lang_compiler::{graphite, ssa, ssa_native};

fn interp(src: &str) -> Vec<String> {
    ssa::Interp::run_program(&graphite::lower_ssa(src).expect("lower")).expect("run")
}

fn native(src: &str) -> String {
    use std::sync::atomic::{AtomicUsize, Ordering};
    static N: AtomicUsize = AtomicUsize::new(0);
    let n = N.fetch_add(1, Ordering::Relaxed);
    let p = graphite::lower_ssa(src).expect("lower");
    let elf = ssa_native::compile_program_elf_for(&p, easy_elf::Target::Linux).expect("elf");
    let path = format!("/tmp/ruven_coll_{}_{}.elf", n, elf.len());
    std::fs::write(&path, &elf).unwrap();
    std::process::Command::new("chmod").arg("+x").arg(&path).status().unwrap();
    let out = std::process::Command::new("timeout").arg("5").arg(&path).output().unwrap();
    let _ = std::fs::remove_file(&path);
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

#[test]
fn list_literal_len_and_index() {
    let src = "fn main() { let xs: [i64] = [10, 20, 30]; print(xs.len()); print(xs[1]); }";
    assert_eq!(interp(src), vec!["3", "20"]);
    assert_eq!(native(src), "3\n20");

    let src = "fn main() { let xs: [i64] = [10, 20, 30]; print(xs.get(2)); print(xs.first()); print(xs.last()); }";
    assert_eq!(interp(src), vec!["30", "10", "30"]);
    assert_eq!(native(src), "30\n10\n30");
}

#[test]
fn list_push_and_loop() {
    let src = "fn main() { let mut xs: [i64] = [1, 2]; xs.push(3); print(xs.len()); print(xs[2]); }";
    assert_eq!(interp(src), vec!["3", "3"]);
    assert_eq!(native(src), "3\n3");

    let src = "fn main() { let xs: [i64] = [1, 2, 3, 4]; let mut i: i64 = 0; let mut s: i64 = 0; while i < xs.len() { s = s + xs[i]; i = i + 1; } print(s); }";
    assert_eq!(interp(src), vec!["10"]);
    assert_eq!(native(src), "10");
}

#[test]
fn numeric_aggregates_and_search() {
    let src = "fn main() { let xs: [i64] = [5, 2, 9, 1]; print(xs.sum()); print(xs.min()); print(xs.max()); }";
    assert_eq!(interp(src), vec!["17", "1", "9"]);
    assert_eq!(native(src), "17\n1\n9");

    let src = "fn main() { let xs: [i64] = [5, 2, 9]; print(xs.contains(9)); print(xs.contains(7)); print(xs.indexOf(2)); print(xs.indexOf(7)); }";
    assert_eq!(interp(src), vec!["true", "false", "1", "-1"]);
    assert_eq!(native(src), "1\n0\n1\n-1");
}

#[test]
fn reversed_and_count() {
    let src = "fn main() { let xs: [i64] = [1, 2, 3]; let r: [i64] = xs.reversed(); print(r[0]); print(r[2]); }";
    assert_eq!(interp(src), vec!["3", "1"]);
    assert_eq!(native(src), "3\n1");

    let src = "fn main() { let xs: [i64] = [5, 2, 5, 9, 5]; print(xs.count(5)); }";
    assert_eq!(interp(src), vec!["3"]);
    assert_eq!(native(src), "3");
}

#[test]
fn join_is_interpreter_correct() {
    // join is correct on the interpreter (native lacks the string-join builtin for now).
    let src = "fn main() { let xs: [str] = [\"a\", \"b\", \"c\"]; print(xs.join(\"-\")); }";
    assert_eq!(interp(src), vec!["a-b-c"]);
}

#[test]
fn list_of_strings() {
    let src = "fn main() { let ss: [str] = [\"ab\", \"cde\"]; print(ss.len()); print(ss[1].len()); print(ss[1].upper()); }";
    assert_eq!(interp(src), vec!["2", "3", "CDE"]);
    assert_eq!(native(src), "2\n3\nCDE");
}

#[test]
fn map_literal_len_get_index_keys() {
    let src = "fn main() { let m: {str: i64} = {\"a\": 1, \"b\": 2}; print(m.len()); print(m.get(\"b\")); print(m[\"a\"]); }";
    assert_eq!(interp(src), vec!["2", "2", "1"]);
    assert_eq!(native(src), "2\n2\n1");

    let src = "fn main() { let m: {str: i64} = {\"a\": 1, \"b\": 2}; print(m.keys().len()); print(m.values().len()); }";
    assert_eq!(interp(src), vec!["2", "2"]);
    assert_eq!(native(src), "2\n2");
}

#[test]
fn map_insert() {
    let src = "fn main() { let mut m: {str: i64} = {\"a\": 1}; m.insert(\"b\", 5); print(m.get(\"b\")); print(m.len()); }";
    assert_eq!(interp(src), vec!["5", "2"]);
}

#[test]
fn combinators_distinct_take_skip_zip_enumerate() {
    let src = "fn main() { let xs: [i64] = [1, 2, 2, 3, 1]; let d: [i64] = xs.distinct(); print(d.len()); print(d[0]); print(d[2]); }";
    assert_eq!(interp(src), vec!["3", "1", "3"]);
    assert_eq!(native(src), "3\n1\n3");

    let src = "fn main() { let xs: [i64] = [10, 20, 30, 40]; let t: [i64] = xs.take(2); print(t.len()); print(t[1]); }";
    assert_eq!(interp(src), vec!["2", "20"]);
    assert_eq!(native(src), "2\n20");

    let src = "fn main() { let xs: [i64] = [10, 20, 30, 40]; let d: [i64] = xs.skip(2); print(d.len()); print(d[0]); }";
    assert_eq!(interp(src), vec!["2", "30"]);
    assert_eq!(native(src), "2\n30");

    let src = "fn main() { let a: [i64] = [1, 2, 3]; let b: [i64] = [10, 20]; let z: [[i64]] = a.zip(b); print(z.len()); print(z[0][1]); }";
    assert_eq!(interp(src), vec!["2", "10"]);
    assert_eq!(native(src), "2\n10");

    let src = "fn main() { let xs: [i64] = [7, 8]; let e: [[i64]] = xs.enumerate(); print(e.len()); print(e[1][0]); }";
    assert_eq!(interp(src), vec!["2", "1"]);
    assert_eq!(native(src), "2\n1");
}
