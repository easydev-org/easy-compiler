// Basalt user-defined structs: declare, construct, read/write fields.
struct Point { x: i64, y: i64 }
struct Rect { w: i64, h: i64 }

func area(r: ref Rect) -> i64 { return r.w * r.h }

func main() -> i64 {
  let p: Point
  p.x = 3
  p.y = 4
  let r: Rect
  r.w = 6
  r.h = 7
  let ok = 0
  if p.x * 10 + p.y == 34 { ok = ok + 1 }
  if area(r) == 42 { ok = ok + 2 }
  return ok
}
