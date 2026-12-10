func main() -> i64 {
  bs_heap_init()
  let v = vec(2)
  v.push(10)
  v.push(20)
  v.push(30)
  v.push(40)
  let ok = 0
  if v.len() == 4 { ok = ok + 1 }
  if v.get(0) == 10 { ok = ok + 2 }
  if v.get(3) == 40 { ok = ok + 4 }
  if v.sum() == 100 { ok = ok + 8 }
  return ok
}
