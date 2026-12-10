func main() -> i64 {
  bs_heap_init()
  let s = str(8)
  bs_root_push(s)
  s.push(72)
  s.push(105)
  let t = str(8)
  bs_root_push(t)
  t.push(33)
  s.append(t)
  let ok = 0
  if s.bytes() == 3 { ok = ok + 1 }
  if s.len() == 3 { ok = ok + 2 }
  if t.len() == 1 { ok = ok + 4 }
  return ok
}
