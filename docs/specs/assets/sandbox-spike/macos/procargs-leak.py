import ctypes, os, sys
libc = ctypes.CDLL(None)
def procargs(pid):
    mib = (ctypes.c_int * 3)(1, 49, pid)  # CTL_KERN, KERN_PROCARGS2
    size = ctypes.c_size_t(1 << 20); buf = ctypes.create_string_buffer(size.value)
    r = libc.sysctl(mib, 3, buf, ctypes.byref(size), None, 0)
    return buf.raw[:size.value] if r == 0 else ("errno %d" % ctypes.get_errno()).encode()
found = []
for pid in range(1, 100000):
    if pid == os.getpid(): continue
    data = procargs(pid)
    if b"canary-7f3a" in data: found.append(pid)
print("canary visible in pids:", found or "none")
