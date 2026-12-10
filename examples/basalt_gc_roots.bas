func main() -> i64 {
  bs_heap_init()
  let v = vec(2)
  v.push(7)
  v.push(8)
  let junk = vec(4)
  junk.push(999)
  // root only v
  let roots = bs_alloc(0, 2)
  bs_set(roots, 0, v)
  bs_collect_roots(roots, 1)
  let ok = 0
  if bs_live() == 1 { ok = ok + 1 }        // only v survives
  if v.get(0) == 7 { ok = ok + 2 }         // v data intact
  if v.sum() == 15 { ok = ok + 4 }
  return ok
}
