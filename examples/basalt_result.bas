func main() -> i64 {
  let ok = 0
  let r = result.ok(42)
  if result.is_ok(r) == 1 { ok = ok + 1 }
  if result.unwrap(r) == 42 { ok = ok + 2 }
  let e = result.err(7)
  if result.is_err(e) == 1 { ok = ok + 4 }
  if result.unwrap_err(e) == 7 { ok = ok + 8 }
  return ok
}
