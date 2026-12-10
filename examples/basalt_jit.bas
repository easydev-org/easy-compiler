func main() -> i64 {
  var s = 0
  for i := 0; i < 10; i = i + 1 {
    s = s + i
  }
  print(s)
  return s
}
