func main() -> i64 {
  bs_heap_init()
  bs_set_threshold(50)
  let v = vec(4)
  bs_root_push(v)
  v.push(1)
  let i = 0
  while i < 200000 {
    let k = str(16)
    k.push(65)
    i = i + 1
  }
  // If free-list reuses, we never OOM despite 200k allocations in a 16MiB heap.
  let ok = 0
  if v.get(0) == 1 { ok = ok + 1 }
  if bs_live() >= 1 { ok = ok + 2 }
  return ok
}
