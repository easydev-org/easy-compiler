// Basalt fixed-size arrays: declare, index read/write, sum.
func main() -> i64 {
  let a: [i64; 5]
  let i = 0
  while i < 5 {
    a[i] = i * i
    i = i + 1
  }
  let ok = 0
  if a[0] == 0 { ok = ok + 1 }
  if a[4] == 16 { ok = ok + 2 }
  let s = 0
  i = 0
  while i < 5 { s = s + a[i]; i = i + 1 }
  if s == 30 { ok = ok + 4 }
  return ok
}
