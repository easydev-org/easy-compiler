// Basalt constants and enums (with switch)
const LIMIT = 100
enum Color { RED, GREEN, BLUE = 10, YELLOW }

func classify(c: i64) -> i64 {
  switch c {
    case 0 { return 1 }
    case 1 { return 2 }
    default { return 3 }
  }
  return 0
}

func main() -> i64 {
  let ok = 0
  if classify(Color.GREEN) == 2 { ok = ok + 1 }
  if classify(Color.BLUE) == 3 { ok = ok + 2 }
  if LIMIT == 100 { ok = ok + 4 }
  if Color.YELLOW == 11 { ok = ok + 8 }
  return ok
}
