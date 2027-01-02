"""動いているプログラムの作成時刻を書く: process_time.py <番号>

Python を使っていた版が控えのファイルに残した数と同じもの
(Windows は FILETIME、ほかは起動からの刻み)。exe が読む数と比べる。
"""
import sys


def created(pid: int) -> int:
    if sys.platform != "win32":
        with open(f"/proc/{pid}/stat", encoding="utf-8") as f:
            return int(f.read().rpartition(")")[2].split()[19])
    import ctypes
    from ctypes import wintypes
    k32 = ctypes.WinDLL("kernel32", use_last_error=True)
    k32.OpenProcess.argtypes = [wintypes.DWORD, wintypes.BOOL, wintypes.DWORD]
    k32.OpenProcess.restype = wintypes.HANDLE
    k32.GetProcessTimes.argtypes = [wintypes.HANDLE] + [ctypes.POINTER(wintypes.FILETIME)] * 4
    times = [wintypes.FILETIME() for _ in range(4)]
    if not k32.GetProcessTimes(k32.OpenProcess(0x1000, False, pid), *map(ctypes.byref, times)):
        raise ctypes.WinError(ctypes.get_last_error())
    return times[0].dwHighDateTime << 32 | times[0].dwLowDateTime


if __name__ == "__main__":
    print(created(int(sys.argv[1])))
