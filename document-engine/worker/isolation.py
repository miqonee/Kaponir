"""Linux syscall allowlist. Install after trusted startup, before reading any user bytes."""

import codecs
import ctypes as c
import errno
import sys

from policy import Rejected, require

ERROR = "document_isolation_unavailable"


def restrict():
    require(sys.platform.startswith("linux"), ERROR)
    # These lazy imports otherwise need the filesystem on the first ZIP/XML request.
    for encoding in ("cp437", "utf-8-sig", "ascii", "utf-8"):
        codecs.lookup(encoding)
    try:
        lib = c.CDLL("libseccomp.so.2")
        lib.seccomp_init.argtypes = [c.c_uint32]
        lib.seccomp_init.restype = c.c_void_p
        lib.seccomp_release.argtypes = [c.c_void_p]
        lib.seccomp_release.restype = None
        lib.seccomp_syscall_resolve_name.argtypes = [c.c_char_p]
        lib.seccomp_rule_add.argtypes = [c.c_void_p, c.c_uint32, c.c_int, c.c_uint]
        lib.seccomp_load.argtypes = [c.c_void_p]
        deny = 0x00050000 | errno.EPERM  # SCMP_ACT_ERRNO
        allow = 0x7FFF0000  # SCMP_ACT_ALLOW
        ctx = lib.seccomp_init(deny)
        require(ctx, ERROR)
        try:
            for name in [
                "read",
                "write",
                "close",
                "exit",
                "exit_group",
                "brk",
                "mmap",
                "munmap",
                "mremap",
                "madvise",
                "mprotect",
                "futex",
                "clock_gettime",
                "getrandom",
                "getpid",
                "gettid",
                "rt_sigreturn",
                "rt_sigaction",
                "rt_sigprocmask",
                "sigaltstack",
            ]:
                number = lib.seccomp_syscall_resolve_name(name.encode("ascii"))
                require(
                    number >= 0 and lib.seccomp_rule_add(ctx, allow, number, 0) == 0,
                    ERROR,
                )
            require(lib.seccomp_load(ctx) == 0, ERROR)
        finally:
            lib.seccomp_release(ctx)
    except (AttributeError, OSError) as exc:
        raise Rejected(ERROR) from exc
