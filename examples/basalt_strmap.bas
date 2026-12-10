// Basalt string-keyed HashMap (facade over std/strmap.fl)
//   easyc --basalt examples/basalt_strmap.bas --import std/strmap.fl \
//         --import std/basalt_strmap.fl --target linux
func main() -> i64 {
  bs_heap_init()
  let m: SMap
  basalt_strmap.bsmap_new(m)
  let k1 = "go"
  bs_root_push(k1)
  let k2 = "rust"
  bs_root_push(k2)
  basalt_strmap.bsmap_put(m, k1, 10)
  basalt_strmap.bsmap_put(m, k2, 20)
  let ok = 0
  if basalt_strmap.bsmap_get(m, k1) == 10 { ok = ok + 1 }
  if basalt_strmap.bsmap_get(m, k2) == 20 { ok = ok + 2 }
  if basalt_strmap.bsmap_len(m) == 2 { ok = ok + 4 }
  basalt_strmap.bsmap_free(m)
  return ok
}
