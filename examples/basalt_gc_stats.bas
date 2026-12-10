func main() -> i64 {
  bs_heap_init()
  bs_set_threshold(10)
  let v = vec(4)
  bs_root_push(v)
  let i = 0
  while i < 200 { let t = str(8); t.push(65); i = i + 1 }
  // print stats via return code is lossy; just verify accessors don't crash and live>=1
  let ok = 0
  if bs_live() >= 1 { ok = ok + 1 }
  if bs_total() >= 200 { ok = ok + 2 }
  if bs_gc_runs() >= 1 { ok = ok + 4 }
  if bs_freed() >= 1 { ok = ok + 8 }
  return ok
}
