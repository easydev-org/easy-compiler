// Basalt TCP client (Go-like). Uses std/net.fl; connects, sends "hello", prints reply.
func main() -> i64 {
  let fd = net.net_connect(18765)
  if fd < 0 { return 9 }
  let msg: [i64; 8]
  let m: ref [i64; 8] = &msg
  m[0] = 104   // 'h'
  m[1] = 101   // 'e'
  m[2] = 108   // 'l'
  m[3] = 108   // 'l'
  m[4] = 111   // 'o'
  net.net_send_line(fd, &msg, 5)
  let rb: [i64; 32]
  let rn = net.net_recv_line(fd, &rb, 256)
  net.net_close(fd)
  // reply is "5\n" -> first byte '5'=53
  let r: ref [i64; 32] = &rb
  return r[0]
}
