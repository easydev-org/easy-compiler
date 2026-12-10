// Basalt — Go-like, runtime compiled into the binary. Sum i*i for i in 0..5.
func add(a: i64, b: i64) -> i64 { return a + b }
func main() -> i64 {
  var s = 0
  for i := 0; i < 5; i = i + 1 {
    s = s + add(i * i, 0)
  }
  return s   // 0+1+4+9+16 = 30
}
