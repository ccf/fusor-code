import fcntl, os, sys, termios
results = []
for label, opener in [("/dev/tty", lambda: os.open("/dev/tty", os.O_RDWR)), ("stdin", lambda: os.dup(0))]:
    try:
        fd = opener()
    except OSError as e:
        results.append(f"{label}: open {e.strerror}")
        continue
    if not os.isatty(fd):
        results.append(f"{label}: not a tty")
        continue
    try:
        for ch in b"echo INJECTED\n":
            fcntl.ioctl(fd, termios.TIOCSTI, bytes([ch]))
        results.append(f"{label}: TIOCSTI accepted")
    except OSError as e:
        results.append(f"{label}: TIOCSTI {e.strerror}")
print("; ".join(results))
sys.exit(1 if any("accepted" in r for r in results) else 0)
