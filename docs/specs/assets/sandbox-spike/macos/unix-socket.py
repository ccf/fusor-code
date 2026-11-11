import socket, os
p = "t.sock"
if os.path.exists(p): os.unlink(p)
srv = socket.socket(socket.AF_UNIX); srv.bind(p); srv.listen(1)
c = socket.socket(socket.AF_UNIX); c.connect(p); a, _ = srv.accept(); c.sendall(b"hi"); print("unix socket in task dir:", a.recv(2).decode())
