//! The shared language-level **builtin enum** (`ir::B`) and the in-language `CORE_STDLIB`.
//!
//! Historically this module also held a stack `Instr` IR and its `Interp`. That pipeline is
//! gone: every language now lowers directly to the canonical SSA IR (`crate::ssa`) and runs
//! on `ssa::Interp`. What remains here is only the shared *builtin vocabulary* that the SSA
//! `Builtin` instruction names (implemented in `ssa::eval_builtin`) and the standard library
//! written in the language itself.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum B {
    // strings (argc: the receiver is the first popped arg)
    Upper, Lower, Strip,         // 1
    Split, Join, Find, StartsWith, EndsWith, Replace, // 2-3
    Format, // [fmt, args-list] -> formatted string
    // collections
    Keys, Values, Items, Sum, Sorted, Enumerate, Reversed, SetNew, Copy, TypeOf, Abs, Pop, // 1
    Min, Max, MinList, MaxList, Zip, SetAdd, SetUnion, SetIntersection, SetDifference, Count, Any, All, // 2
    Append, // 2: (list, value) -> in-place push, returns list
    IndexOf, // 2: (list, value) -> index or -1
    Replace3, // 3
    Range, // 2: (start, end) -> list
    Contains, // 2: (list, value) -> bool
    DictPop, // 2: (dict, key) -> value (removes), or 3: (dict,key,default)
    DictUpdate, // 2: (dict, other) -> dict
    SetDefault, // 3: (dict, key, default) -> value
    // Result<T,E> — the family error channel (no exceptions)
    OkNew, ErrNew, // 1
    Unwrap, UnwrapErr, IsOk, IsErr, OkVal, ErrVal, UnwrapOr, // 1-2
    Expect, // 2: (result, msg)
    MapOk, MapErr, AndThen, // 2
    Str, // 1: stringify a value (Opal `str(x)`)
    StrToInt, // 1: parse a str as i64 (0 on failure) — `"123".to_int()`
    ToTuple, // 1: retag a list as a tuple (distinct kind)
    Pow, FloorDiv, // 2: integer ** and // (Python semantics)
    ListIndexStrict, // 2: list.index(x) -> index or Err
    Range1, // 1: range(n) -> [0..n)
    // network host builtins (via Interp.host; None => Err/-1)
    NetConnect, NetClose, NetRecvLine, NetTryRecv, // 1
    NetSend, // 2
}

pub const CORE_STDLIB: &str = r#"
func abs(x) { if x < 0 { return 0 - x }
  return x }
func min(a, b) { if a < b { return a }
  return b }
func max(a, b) { if a > b { return a }
  return b }
func gcd(a, b) { while b != 0 { let t = b
    b = a % b
    a = t }
  return a }
func pow(base, exp) { let r = 1
  let i = 0
  while i < exp { r = r * base
    i = i + 1 }
  return r }
func fib(n) { if n < 2 { return n }
  return fib(n - 1) + fib(n - 2) }
func clamp(x, lo, hi) { if x < lo { return lo }
  if x > hi { return hi }
  return x }
func sum_squares(n) { let a: [i64; 64]
  let i = 0
  while i < n { a[i] = i * i
    i = i + 1 }
  let s = 0
  i = 0
  while i < n { s = s + a[i]
    i = i + 1 }
  return s }
func sort_demo() { let a: [i64; 8]
  a[0] = 5
  a[1] = 3
  a[2] = 8
  a[3] = 1
  a[4] = 9
  a[5] = 2
  a[6] = 7
  a[7] = 4
  let i = 0
  while i < 7 { let m = i
    let j = i + 1
    while j < 8 { if a[j] < a[m] { m = j }
      j = j + 1 }
    let t = a[i]
    a[i] = a[m]
    a[m] = t
    i = i + 1 }
  // sorted ascending 1..9(minus 6): first=1, last=9 -> 109
  return a[0] * 100 + a[7] }
func vec_sum(n) { let v = vec_new(0)
  let i = 0
  while i < n { v.push(i)
    i = i + 1 }
  let s = 0
  i = 0
  while i < v.len() { s = s + v.get(i)
    i = i + 1 }
  return s }
func vec_sort_check() { let v = vec_new(0)
  v.push(5)
  v.push(3)
  v.push(8)
  v.push(1)
  v.push(9)
  let i = 0
  while i < v.len() { let j = i + 1
    while j < v.len() { if v.get(j) < v.get(i) { let t = v.get(i)
        v.set(i, v.get(j))
        v.set(j, t) }
      j = j + 1 }
    i = i + 1 }
  // sorted 1,3,5,8,9 -> first*100+last = 109
  return v.get(0) * 100 + v.get(v.len() - 1) }
func greet(name) { return "Hello, " + name + "!" }
func str_len_of(s) { return s.len() }
func repeat_str(s, n) { let acc = ""
  let i = 0
  while i < n { acc = acc + s
    i = i + 1 }
  return acc }
"#;

