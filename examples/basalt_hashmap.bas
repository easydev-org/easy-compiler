func main() -> i64 {
  let m: GMap
  basalt_containers.bmap_new(m)
  basalt_containers.bmap_put(m, 3, 30)
  basalt_containers.bmap_put(m, 5, 50)
  let ok = 0
  if basalt_containers.bmap_len(m) == 2 { ok = ok + 1 }
  if basalt_containers.bmap_get(m, 3) == 30 { ok = ok + 2 }
  if basalt_containers.bmap_has(m, 5) == 1 { ok = ok + 4 }
  basalt_containers.bmap_free(m)
  return ok
}
