"""Is the other end of a loopback connection our own ta-chat? (#14093)

Why: when ta-chat is down, another account on this Mac can bind its port and
would be sent the owner token.
What: ``trusted`` asks the macOS kernel (libproc) which process of this user
holds the accepted end of one exact connection, and which script it runs. The
caller then sends on that same connection, so no other process can take over
in between. It does not stop a process of the same user: that one can copy the
script path, and can read the token file itself.
Test: ``test_upstream_peer``.
"""
import ctypes
import os
from pathlib import Path
import socket
import struct
import sys
import time

# The script ta-chat runs, wherever its checkout is.
SCRIPT = ("trusty-assistants", "prototype", "chat", "server.py")
# The kernel shows the peer only after its accept(), usually within a millisecond.
WAIT = 2.0
# Look only at the last known ta-chat this long before a scan of every process.
HINT_WAIT = 0.02

# <sys/proc_info.h> and <sys/sysctl.h>. The kernel answers with the exact structure
# size, so a changed layout fails the size check and the token stays here.
PROC_UID_ONLY, PROC_PIDLISTFDS, PROC_PIDT_SHORTBSDINFO, PROC_PIDFDSOCKETINFO = 4, 1, 13, 3
FDTYPE_SOCKET, SOCKINFO_TCP = 2, 2
SHORTBSDINFO_SIZE, UID_AT = 64, 36
SOCKET_FDINFO_SIZE, FAMILY_AT, KIND_AT = 792, 184, 256
FOREIGN_PORT_AT, LOCAL_PORT_AT, FOREIGN_ADDRESS_AT, LOCAL_ADDRESS_AT = 264, 268, 308, 324
CTL_KERN, KERN_PROCARGS2 = 1, 49

_last_pid = None  # a hint only: every use checks the process again


def _pids(libc):
    """Every process whose effective user is ours."""
    size = libc.proc_listpids(PROC_UID_ONLY, os.geteuid(), None, 0)
    pids = (ctypes.c_int * (max(size, 0) // 4 + 64))()
    size = libc.proc_listpids(PROC_UID_ONLY, os.geteuid(), pids, ctypes.sizeof(pids))
    return [pid for pid in pids[:max(size, 0) // 4] if pid > 0]


def _holds(libc, pid, local, foreign):
    """Whether ``pid`` is ours and has the TCP socket with these (address, port) ends."""
    info = ctypes.create_string_buffer(SHORTBSDINFO_SIZE)
    if (libc.proc_pidinfo(pid, PROC_PIDT_SHORTBSDINFO, ctypes.c_uint64(0), info, len(info)) != len(info)
            or struct.unpack_from("=I", info, UID_AT)[0] != os.geteuid()):
        return False
    size = libc.proc_pidinfo(pid, PROC_PIDLISTFDS, ctypes.c_uint64(0), None, 0)
    if size <= 0:
        return False
    table = ctypes.create_string_buffer(size + 64 * 8)
    size = libc.proc_pidinfo(pid, PROC_PIDLISTFDS, ctypes.c_uint64(0), table, len(table))
    entry = ctypes.create_string_buffer(SOCKET_FDINFO_SIZE)
    for at in range(0, max(size, 0) // 8 * 8, 8):
        fd, kind = struct.unpack_from("=iI", table, at)
        if kind != FDTYPE_SOCKET or libc.proc_pidfdinfo(pid, fd, PROC_PIDFDSOCKETINFO, entry, len(entry)) != len(entry):
            continue
        if (struct.unpack_from("=i", entry, FAMILY_AT)[0] != socket.AF_INET
                or struct.unpack_from("=i", entry, KIND_AT)[0] != SOCKINFO_TCP):
            continue
        ends = [(socket.inet_ntoa(entry.raw[address:address + 4]), struct.unpack_from(">H", entry, port)[0])
                for address, port in ((LOCAL_ADDRESS_AT, LOCAL_PORT_AT), (FOREIGN_ADDRESS_AT, FOREIGN_PORT_AT))]
        if ends == [local, foreign]:
            return True
    return False


def _arguments(libc, pid):
    """The argument list of ``pid``, without its environment."""
    name = (ctypes.c_int * 3)(CTL_KERN, KERN_PROCARGS2, pid)
    size = ctypes.c_size_t(0)
    if libc.sysctl(name, 3, None, ctypes.byref(size), None, 0) != 0:
        raise OSError("no process arguments")
    data = ctypes.create_string_buffer(size.value)
    if libc.sysctl(name, 3, data, ctypes.byref(size), None, 0) != 0:
        raise OSError("no process arguments")
    count = struct.unpack_from("=i", data)[0]
    # argc, the program path, NUL padding, then argc strings; the environment follows them.
    _, _, rest = data.raw[4:size.value].partition(b"\0")
    return [os.fsdecode(part) for part in rest.lstrip(b"\0").split(b"\0", count)[:count]]


def _runs_ta_chat(arguments):
    """Whether the first argument that is not an interpreter option is ta-chat's script."""
    script = Path(next((part for part in arguments[1:] if not part.startswith("-")), ""))
    return script.is_absolute() and script.parts[-len(SCRIPT):] == SCRIPT


def _refusal(sock):
    """None when ta-chat, run by this user, holds the other end of ``sock``; else the reason."""
    global _last_pid
    libc = ctypes.CDLL(None)
    peer, own = sock.getpeername(), sock.getsockname()
    started = time.monotonic()
    while True:
        waited = time.monotonic() - started
        hint = _last_pid
        pids = [hint] if hint is not None and waited < HINT_WAIT else _pids(libc)
        for pid in pids:
            if _holds(libc, pid, peer, own):  # the peer's local end is our foreign end
                if not _runs_ta_chat(_arguments(libc, pid)):
                    return "other_program"
                _last_pid = pid
                return None
        if waited >= WAIT:
            return "no_process_of_this_user"
        time.sleep(0.001 if waited < HINT_WAIT else 0.05)


def trusted(sock):
    """Whether the owner token may be sent on the connected ``sock``.

    What: False on any refusal and on any failure of the check, with one stderr
    line that holds a fixed reason only.
    Test: ``test_upstream_peer.PeerTests``, ``test_upstream_peer.GatewayTests``.
    """
    try:
        reason = _refusal(sock)
    except Exception:  # noqa: BLE001 - a check that fails for any cause must not release the token
        reason = "check_failed"
    if reason is None:
        return True
    try:
        sys.stderr.write(f"owner token withheld: reason={reason}\n")
        sys.stderr.flush()
    except (AttributeError, OSError, ValueError):
        pass  # no usable stderr; the refusal stands
    return False
