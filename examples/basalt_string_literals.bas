// Basalt string literals: "..." builds a managed string (no manual byte pushes).
func main() -> i64 {
  bs_heap_init()
  let a = "hello"
  bs_root_push(a)
  let b = " world"
  bs_root_push(b)
  a.append(b)              // "hello world"

  let ok = 0
  if a.len() == 11 { ok = ok + 1 }
  if a.bytes() == 11 { ok = ok + 2 }

  let c = "hello world"
  bs_root_push(c)
  if a.eq(c) == 1 { ok = ok + 4 }

  let x = "apple"
  bs_root_push(x)
  let y = "banana"
  bs_root_push(y)
  if x.cmp(y) == 0 - 1 { ok = ok + 8 }
  return ok
}
