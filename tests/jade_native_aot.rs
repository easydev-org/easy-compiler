// Jade -> native (AOT) ELF smoke test. Pure-integer Jade programs (functions, calls, while, if,
// arithmetic) compile to a real Linux ELF via ssa_native and run to the expected exit code.
// (List/closure/coroutine instructions are not yet in the native subset; those run on the
// interpreter — this test pins the scalar subset that DOES lower natively.)
use easy_lang_compiler::{jade, ssa_native};

fn run_native(src: &str) -> i32 {
    let p = jade::lower_ssa(src).expect("jade lower");
    let elf = ssa_native::compile_program_elf_for(&p, easy_elf::Target::Linux).expect("elf");
    let path = format!("/tmp/jade_aot_{}.elf", elf.len());
    std::fs::write(&path, &elf).unwrap();
    std::process::Command::new("chmod").arg("+x").arg(&path).status().unwrap();
    let st = std::process::Command::new("timeout").arg("5").arg(&path).status().unwrap();
    let code = st.code().unwrap_or(-1);
    let _ = std::fs::remove_file(&path);
    code
}

fn run_native_out(src: &str) -> (i32, String) {
    let p = jade::lower_ssa(src).expect("jade lower");
    let elf = ssa_native::compile_program_elf_for(&p, easy_elf::Target::Linux).expect("elf");
    let path = format!("/tmp/jade_aot_out_{}.elf", elf.len());
    std::fs::write(&path, &elf).unwrap();
    std::process::Command::new("chmod").arg("+x").arg(&path).status().unwrap();
    let out = std::process::Command::new("timeout").arg("5").arg(&path).output().unwrap();
    let _ = std::fs::remove_file(&path);
    (out.status.code().unwrap_or(-1), String::from_utf8_lossy(&out.stdout).into_owned())
}


#[test]
fn scalar_sum_loop() {
    // sum 0..4 == 10
    let src = "fun main() -> i64 { var s = 0\nvar i = 0\nwhile i < 5 { s = s + i\ni = i + 1 }\nreturn s }";
    assert_eq!(run_native(src), 10);
}

#[test]
fn function_calls() {
    // add(add(1,2), add(3,4)) == 10
    let src = "fun add(a: i64, b: i64) -> i64 { return a + b }\nfun main() -> i64 { return add(add(1,2), add(3,4)) }";
    assert_eq!(run_native(src), 10);
}

#[test]
fn if_else_arithmetic() {
    // x=7 > 5 -> 7*2 == 14
    let src = "fun main() -> i64 { var x = 7\nif x > 5 { return x * 2 } else { return 0 } }";
    assert_eq!(run_native(src), 14);
}

#[test]
fn for_range_loop_native() {
    // `for i in 1..5` sums 1..=5 == 15. Previously this HUNG natively because ref cells
    // (RefNew/RefGet/RefSet) were 0-stubs so the loop counter never advanced; now they are
    // real stack slots.
    let src = "fun main() -> i64 { var s = 0\nfor i in 1..5 { s = s + i }\nreturn s }";
    assert_eq!(run_native(src), 15);
}

#[test]
fn nested_refcells_native() {
    // while loop with a ref-cell counter + accumulator
    let src = "fun main() -> i64 { var s = 0\nvar i = 0\nwhile i < 4 { s = s + i\ni = i + 1 }\nreturn s }";
    assert_eq!(run_native(src), 6);
}

#[test]
fn data_class_fields_native() {
    // Heap (stack-slot) record model: NewRec + FieldGet. P(3,4).x + .y == 7.
    let src = "data class P(x: i64, y: i64)\nfun main() -> i64 { val p = P(3, 4)\nreturn p.x + p.y }";
    assert_eq!(run_native(src), 7);
}

#[test]
fn struct_field_set_native() {
    // FieldSet: mutate a field then read it back. 3 + 10 == 13.
    let src = "struct P { x: i64, y: i64 }\nfun main() -> i64 { var p = P { x: 3, y: 4 }\np.y = 10\nreturn p.x + p.y }";
    assert_eq!(run_native(src), 13);
}

fn compile_native(src: &str) -> Result<Vec<u8>, String> {
    let p = jade::lower_ssa(src).expect("jade lower");
    ssa_native::compile_program_elf_for(&p, easy_elf::Target::Linux)
}

#[test]
fn zero_capture_closure_native() {
    // A zero-capture lambda `f = { x -> x*2 }; f(5)` compiles to a real ELF and returns 10, via
    // static closure-target dispatch (MakeClosure records the target; Apply emits a direct Call).
    let src = "fun main() -> i64 { val f = { x -> x * 2 }\nreturn f(5) }";
    assert_eq!(run_native(src), 10);
    let src2 = "fun main() -> i64 { val f = { x -> x + 10 }\nreturn f(32) }";
    assert_eq!(run_native(src2), 42);
}

#[test]
fn capturing_closure_native() {
    // A capturing closure passes its captured values as leading args to the statically-dispatched
    // lambda (params = [captures..., arg]). k=10; f(5) -> 15.
    let src = "fun main() -> i64 { val k = 10\nval f = { x -> x + k }\nreturn f(5) }";
    assert_eq!(run_native(src), 15);
}

#[test]
fn generator_len_native() {
    // Native generators: a function with `yield` is collected eagerly into a writable data-area
    // buffer; GenNew runs it, GenStep drains by cursor. g(5) yields 0..5 -> len 5.
    let src = "fun g(n: i64) -> i64 { var i = 0\nwhile i < n { yield(i)\ni = i + 1 }\nreturn 0 }\nfun main() -> i64 { var xs = g(5)\nreturn xs.len() }";
    assert_eq!(run_native(src), 5);
}

#[test]
fn generator_sum_native() {
    // Sum a generator's yielded values by index+len: 0+1+2 = 3.
    let src = "fun g(n: i64) -> i64 { var i = 0\nwhile i < n { yield(i)\ni = i + 1 }\nreturn 0 }\nfun main() -> i64 { var s = 0\nvar xs = g(3)\nvar i = 0\nwhile i < xs.len() { s = s + xs[i]\ni = i + 1 }\nreturn s }";
    assert_eq!(run_native(src), 3);
}

#[test]
fn generator_conditional_yields_native() {
    // Yield only even i in 0..7 -> 0,2,4,6 -> len 4.
    let src = "fun g(n: i64) -> i64 { var i = 0\nwhile i < n { if i % 2 == 0 { yield(i) }\ni = i + 1 }\nreturn 0 }\nfun main() -> i64 { var xs = g(7)\nreturn xs.len() }";
    assert_eq!(run_native(src), 4);
}

#[test]
fn list_index_len_native() {
    // Native list model: a list is a heap block [len, e0, ...]; index-get + len work natively.
    let src = "fun main() -> i64 { var xs = [10,20,30]\nreturn xs[0] + xs[1] + xs[2] }";
    assert_eq!(run_native(src), 60);
    let src2 = "fun main() -> i64 { var xs = [1,2,3,4,5]\nreturn xs.len() }";
    assert_eq!(run_native(src2), 5);
}

#[test]
fn list_loop_sum_native() {
    // Sum a list with a while loop over index-get + len (no .sum(), which uses CollOp::Sum).
    let src = "fun main() -> i64 { var xs = [1,2,3,4]\nvar s = 0\nvar i = 0\nwhile i < xs.len() { s = s + xs[i]\ni = i + 1 }\nreturn s }";
    assert_eq!(run_native(src), 10);
}

#[test]
fn list_concat_native() {
    // Jade lowers list `+` as Bin(Add); the native backend detects two list operands and concatenates
    // (copy a then b into a fresh fixed-capacity heap block).
    let src = "fun main() -> i64 { var a = [1,2]\nvar b = [3,4,5]\nvar c = a + b\nreturn c.len() }";
    assert_eq!(run_native(src), 5);
    let src2 = "fun main() -> i64 { var a = [10,20]\nvar b = [30,40]\nvar c = a + b\nreturn c[0] + c[2] + c[3] }";
    assert_eq!(run_native(src2), 80);
}

#[test]
fn list_append_build_native() {
    // Building a list via repeated `xs = xs + [i]` (concat) grows by one each iteration.
    let src = "fun main() -> i64 { var xs = []\nvar i = 0\nwhile i < 4 { xs = xs + [i]\ni = i + 1 }\nreturn xs.len() }";
    assert_eq!(run_native(src), 4);
}

#[test]
fn async_await_native() {
    // `async fun` tasks: SpawnTask runs the task now and stores its result in a heap cell (mmap);
    // Await loads it. dbl(10)+inc(5) == 26.
    let src = "async fun inc(x: i64) -> i64 { return x + 1 }\nasync fun dbl(x: i64) -> i64 { return x * 2 }\nfun main() -> i64 { var a = await dbl(10)\nvar b = await inc(5)\nreturn a + b }";
    assert_eq!(run_native(src), 26);
}

#[test]
fn async_await_loop_native() {
    // await a task containing a loop: fact(5) == 120.
    let src = "async fun fact(n: i64) -> i64 { var r = 1\nvar i = 1\nwhile i <= n { r = r * i\ni = i + 1 }\nreturn r }\nfun main() -> i64 { return await fact(5) }";
    assert_eq!(run_native(src), 120);
}

#[test]
fn map_basic_native() {
    // Map model: [count@0][cap@8][k,v pairs from 16]; lookup is a linear scan. get + len.
    let src = "fun main() -> i64 { var m = mapOf(1, 100, 2, 200)\nreturn m[2] }";
    assert_eq!(run_native(src), 200);
    let src2 = "fun main() -> i64 { var m = mapOf(1, 10, 2, 20)\nreturn len(m) }";
    assert_eq!(run_native(src2), 2);
}

#[test]
fn map_insert_and_update_native() {
    // Insert a new key, then update an existing one.
    let src = "fun main() -> i64 { var m = mapOf(1, 10)\nm[5] = 50\nreturn m[5] + len(m) }";
    assert_eq!(run_native(src), 52);
    let src2 = "fun main() -> i64 { var m = mapOf(1, 10)\nm[1] = 99\nreturn m[1] }";
    assert_eq!(run_native(src2), 99);
}

#[test]
fn boxed_capture_after_creation_native() {
    // A scalar `var` read inside a closure is boxed (reference capture), so a mutation after the
    // closure is created is observed: k=10; f={x->x+k}; k=20; f(5) == 25 (not 15).
    let src = "fun main() -> i64 { var k = 10\nval f = { x -> x + k }\nk = 20\nreturn f(5) }";
    assert_eq!(run_native(src), 25);
}

#[test]
fn boxed_capture_accumulator_native() {
    // Accumulating into a captured scalar in a forEach body (boxed cell shared across calls).
    let src = "fun main() -> i64 { var s = 0\nvar xs = [1,2,3,4]\nxs.forEach { x -> s = s + x }\nreturn s }";
    assert_eq!(run_native(src), 10);
}

#[test]
fn native_string_print_and_len() {
    // Native print now goes to stdout via the write syscall; string literals live in a data segment.
    let (code, out) = run_native_out("fun main() -> i64 { print(\"hello\")\nreturn 0 }");
    assert_eq!(code, 0);
    assert_eq!(out, "hello\n");
    let (_, out2) = run_native_out("fun main() -> i64 { print(len(\"hello\"))\nreturn 0 }");
    assert_eq!(out2, "5\n");
}

#[test]
fn native_int_print() {
    assert_eq!(run_native_out("fun main() -> i64 { print(42)\nreturn 0 }").1, "42\n");
    assert_eq!(run_native_out("fun main() -> i64 { print(0-7)\nreturn 0 }").1, "-7\n");
}

#[test]
fn native_string_concat() {
    assert_eq!(run_native_out("fun main() -> i64 { print(\"ab\" + \"cd\")\nreturn 0 }").1, "abcd\n");
    assert_eq!(run_native_out("fun main() -> i64 { print(\"a\" + \"b\" + \"c\")\nreturn 0 }").1, "abc\n");
    assert_eq!(run_native_out("fun main() -> i64 { print(len(\"ab\" + \"cde\"))\nreturn 0 }").1, "5\n");
}

#[test]
fn native_string_case_and_find() {
    assert_eq!(run_native_out("fun main() -> i64 { print(\"hello\".uppercase())\nreturn 0 }").1, "HELLO\n");
    assert_eq!(run_native_out("fun main() -> i64 { print(\"HELLO\".lowercase())\nreturn 0 }").1, "hello\n");
    assert_eq!(run_native_out("fun main() -> i64 { print(\"hello world\".find(\"world\"))\nreturn 0 }").1, "6\n");
    assert_eq!(run_native_out("fun main() -> i64 { print(\"hello\".find(\"xyz\"))\nreturn 0 }").1, "-1\n");
}

#[test]
fn native_string_compare_and_trim() {
    assert_eq!(run_native_out("fun main() -> i64 { print(\"abc\" == \"abc\")\nreturn 0 }").1, "1\n");
    assert_eq!(run_native_out("fun main() -> i64 { print(\"abc\" == \"abd\")\nreturn 0 }").1, "0\n");
    assert_eq!(run_native_out("fun main() -> i64 { print(\"abc\" < \"abd\")\nreturn 0 }").1, "1\n");
    assert_eq!(run_native_out("fun main() -> i64 { print(\"abc\" <= \"abc\")\nreturn 0 }").1, "1\n");
    assert_eq!(run_native_out("fun main() -> i64 { print(\"  hi  \".trim())\nreturn 0 }").1, "hi\n");
    assert_eq!(run_native_out("fun main() -> i64 { print(\"nospace\".trim())\nreturn 0 }").1, "nospace\n");
}

#[test]
fn native_string_replace() {
    assert_eq!(run_native_out("fun main() -> i64 { print(\"hello world\".replace(\"world\", \"there\"))\nreturn 0 }").1, "hello there\n");
    assert_eq!(run_native_out("fun main() -> i64 { print(\"aXbXc\".replace(\"X\", \"-\"))\nreturn 0 }").1, "a-b-c\n");
    assert_eq!(run_native_out("fun main() -> i64 { print(\"abc\".replace(\"b\", \"\"))\nreturn 0 }").1, "ac\n");
}

#[test]
fn native_string_split_len() {
    assert_eq!(run_native_out("fun main() -> i64 { print(len(\"a,b,c\".split(\",\")))\nreturn 0 }").1, "3\n");
    assert_eq!(run_native_out("fun main() -> i64 { print(len(\"hello\".split(\",\")))\nreturn 0 }").1, "1\n");
}

#[test]
fn native_split_elements_are_strings() {
    // split()[i] elements are tracked as strings: len/print/uppercase work on them.
    assert_eq!(run_native_out("fun main() -> i64 { var p = \"a,bb,ccc\".split(\",\")\nprint(len(p[1]))\nreturn 0 }").1, "2\n");
    assert_eq!(run_native_out("fun main() -> i64 { var p = \"x,y,z\".split(\",\")\nprint(p[0] + p[1] + p[2])\nreturn 0 }").1, "xyz\n");
    assert_eq!(run_native_out("fun main() -> i64 { var p = \"ab,cd\".split(\",\")\nprint(p[1].uppercase())\nreturn 0 }").1, "CD\n");
}


#[test]
fn native_flatten_zipwith_sorted_descending() {
    // flatten/zipWith (builtins) and sortedDescending (prelude, now append-copy based) run AOT.
    assert_eq!(run_native_out("fun main() { print([[1,2],[3,4]].flatten().len()) }").1, "4\n");
    assert_eq!(run_native_out("fun main() { print([1,2,3].zipWith([10,20,30]) { a, b -> a + b }.len()) }").1, "3\n");
    assert_eq!(run_native_out("import collections\nfun main() { val d: [i64] = [3,1,4,1,5].sortedDescending()\nprint(d[0])\nprint(d[4]) }").1, "5\n1\n");
    assert_eq!(run_native_out("import collections\nfun main() { val s: [i64] = [3,1,2].sorted()\nprint(s[0])\nprint(s[2]) }").1, "1\n3\n");
}

#[test]
fn native_chunked_windowed_associate() {
    // Nested-list operators on the native backend (real ELF stdout).
    assert_eq!(run_native_out("fun main() { val c = [1,2,3,4,5].chunked(2)\nprint(c.size)\nprint(c[0].len())\nprint(c[2][0]) }").1, "3\n2\n5\n");
    assert_eq!(run_native_out("fun main() { val w = [1,2,3,4].windowed(3)\nprint(w.size)\nprint(w[1][2]) }").1, "2\n4\n");
    assert_eq!(run_native_out("fun main() { val m = [1,2,3].associateWith { x -> x * 10 }\nprint(m.getOrDefault(2, 0)) }").1, "20\n");
    assert_eq!(run_native_out("fun main() { val m = [1,2].associate { x -> (x * 10, x) }\nprint(m.getOrDefault(20, 0)) }").1, "2\n");
    assert_eq!(run_native_out("fun main() { val p = (5, 7)\nprint(p.first + p.second) }").1, "12\n");
}

#[test]
fn native_collection_properties_and_zip_with_next() {
    // Kotlin-style properties lower to the same Len op on the native backend.
    assert_eq!(run_native_out("fun main() { print([1,2,3].size) }").1, "3\n");
    assert_eq!(run_native_out("fun main() { print([].isEmpty) }").1, "1\n");
    assert_eq!(run_native_out("fun main() { print([1].isNotEmpty) }").1, "1\n");
    assert_eq!(run_native_out("fun main() { print(\"hello\".length) }").1, "5\n");
    assert_eq!(run_native_out("fun main() { val m = [1,2,3].associateBy { x -> x }\nprint(m.size) }").1, "3\n");
    // struct field named `size` is not a property.
    assert_eq!(run_native_out("struct S { size: i64 }\nfun main() { val s = S { size: 7 }\nprint(s.size) }").1, "7\n");
    // zipWithNext adjacent pairs.
    assert_eq!(run_native_out("fun main() { print([1,2,3,4].zipWithNext().len()) }").1, "3\n");
}
