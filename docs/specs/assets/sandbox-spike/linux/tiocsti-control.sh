#!/bin/sh
echo "dev.tty.legacy_tiocsti = $(cat /proc/sys/dev/tty/legacy_tiocsti 2>&1)"
printf 'unsandboxed, stdin is the controlling pty: '
python3 -c '
import fcntl, termios
try:
    fcntl.ioctl(0, termios.TIOCSTI, b"#"); print("TIOCSTI accepted")
except OSError as e:
    print("TIOCSTI", e.strerror)'
