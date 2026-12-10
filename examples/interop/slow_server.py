import socket, threading, time
l=socket.socket(); l.setsockopt(socket.SOL_SOCKET,socket.SO_REUSEADDR,1); l.bind(('127.0.0.1',18770)); l.listen(5)
def handle(c):
    d=b''
    while not d.endswith(b'\n'): d+=c.recv(100)
    time.sleep(0.4)                      # simulate slow work
    c.sendall(d.strip().upper()+b'\n'); c.close()
for _ in range(2):
    c,_=l.accept(); threading.Thread(target=handle,args=(c,),daemon=True).start()
time.sleep(2)
