func main() -> i64 {
  let m: MapI64
  hashmap.map_new(m)
  hashmap.map_insert(m, 7, 70)
  hashmap.map_insert(m, 9, 90)
  hashmap.map_insert(m, 7, 77)   // overwrite -> 77
  // 77 + 90 = 167
  return hashmap.map_lookup(m, 7) + hashmap.map_lookup(m, 9)
}
