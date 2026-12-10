// Basalt Result error facade (over std/result.fl)
//   easyc --basalt examples/basalt_result.bas --import std/result.fl \
//         --import std/basalt_result.fl --target linux
func main() -> i64 {
  let ok = 0
  let r = basalt_result.bres_ok(42)
  if basalt_result.bres_is_ok(r) == 1 { ok = ok + 1 }
  if basalt_result.bres_unwrap(r) == 42 { ok = ok + 2 }
  let e = basalt_result.bres_err(5)
  if basalt_result.bres_is_err(e) == 1 { ok = ok + 4 }
  if basalt_result.bres_unwrap_or(e, 99) == 99 { ok = ok + 8 }
  if basalt_result.bres_unwrap_err(e) == 5 { ok = ok + 16 }
  return ok
}
