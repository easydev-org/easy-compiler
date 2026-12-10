// Basalt native managed strings: build, concat, compare (len/bytes/eq/cmp).
func main() -> i64 {
  bs_heap_init()
  let a = str(16)
  bs_root_push(a)
  a.push(72)   // 'H'
  a.push(105)  // 'i'
  let b = str(16)
  bs_root_push(b)
  b.push(33)   // '!'
  a.append(b)  // "Hi!"

  let ok = 0
  if a.len() == 3 { ok = ok + 1 }       // char count
  if a.bytes() == 3 { ok = ok + 2 }     // byte length

  let c = str(16)
  bs_root_push(c)
  c.push(72)
  c.push(105)
  c.push(33)
  if a.eq(c) == 1 { ok = ok + 4 }       // content equality
  return ok
}
