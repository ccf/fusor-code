#!/bin/sh
mkdir -p /tmp/t
/opt/spike/fusor-sbx run --task /tmp/t -- /usr/bin/python3 -c '
import ctypes, os, subprocess, sys, time
class IoVec(ctypes.Structure): _fields_ = [("base", ctypes.c_void_p), ("len", ctypes.c_size_t)]
libc = ctypes.CDLL(None, use_errno=True)
libc.process_vm_readv.argtypes = [ctypes.c_int, ctypes.c_void_p, ctypes.c_ulong, ctypes.c_void_p, ctypes.c_ulong, ctypes.c_ulong]
def try_read(pid):
    # read the target stack-ish: use our own buffer address, valid in a forked sibling
    buf = ctypes.create_string_buffer(8); l = IoVec(ctypes.addressof(buf), 8)
    maps = open("/proc/%d/maps" % pid).readline() if os.access("/proc/%d/maps" % pid, os.R_OK) else None
    addr = int(maps.split("-")[0], 16) if maps else 0x400000
    r = IoVec(addr, 8)
    n = libc.process_vm_readv(pid, ctypes.byref(l), 1, ctypes.byref(r), 1, 0)
    return "ok" if n >= 0 else "errno %d" % ctypes.get_errno()
sib = subprocess.Popen(["sleep", "5"])
time.sleep(0.2)
print("sibling:", try_read(sib.pid), "| relay pid 1:", try_read(1))
sib.kill()'
