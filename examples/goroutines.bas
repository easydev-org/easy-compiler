// Basalt goroutine-style fibers: `go f()` spawns, yield() cooperates, run() drives.
func w0() -> i64 {
  let c: ref [i64; 64] = 268435456
  c[16] = c[16] + 1
  rt_yield()
  c[16] = c[16] + 1
  rt_yield()
  c[16] = c[16] + 1
  rt_finish()
  return 0
}
func w1() -> i64 {
  let c: ref [i64; 64] = 268435456
  c[17] = c[17] + 1
  rt_yield()
  c[17] = c[17] + 1
  rt_yield()
  c[17] = c[17] + 1
  rt_finish()
  return 0
}
func main() -> i64 {
  rt_init()
  go w0()
  go w1()
  rt_run()
  let c: ref [i64; 64] = 268435456
  return c[16] * 10 + c[17]
}
