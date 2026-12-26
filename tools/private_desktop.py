"""Run the Noir window tests on an independent, never activated Win32 desktop.

The driver and each child must connect to the same desktop. Check this using
a windowless probe before starting Noir. Never fall back to the active desktop.
"""
import atexit
import ctypes as c
from ctypes import wintypes as w
import mmap
import subprocess
import sys
import threading
import uuid


class Startup(c.Structure):
    _fields_ = [('cb', w.DWORD), ('reserved', w.LPWSTR), ('desktop', w.LPWSTR),
                ('title', w.LPWSTR), ('position_and_size', w.DWORD * 7),
                ('flags', w.DWORD), ('show', w.WORD), ('reserved2_size', w.WORD),
                ('reserved2', c.c_void_p), ('std_handles', w.HANDLE * 3)]


class ProcessInfo(c.Structure):
    _fields_ = [('process', w.HANDLE), ('thread', w.HANDLE),
                ('pid', w.DWORD), ('tid', w.DWORD)]


user = c.WinDLL('user32', use_last_error=True)
user.GetThreadDesktop.restype = w.HANDLE
user.GetThreadDesktop.argtypes = [w.DWORD]
user.CreateDesktopW.restype = w.HANDLE
user.CreateDesktopW.argtypes = [w.LPCWSTR, w.LPCWSTR, c.c_void_p, w.DWORD, w.DWORD, c.c_void_p]
user.GetUserObjectInformationW.argtypes = [w.HANDLE, c.c_int, c.c_void_p, w.DWORD, c.POINTER(w.DWORD)]
user.SetThreadDesktop.argtypes = [w.HANDLE]
user.CloseDesktop.argtypes = [w.HANDLE]
user.SendMessageTimeoutW.argtypes = [w.HWND, w.UINT, w.WPARAM, w.LPARAM, w.UINT, w.UINT,
                                     c.POINTER(c.c_size_t)]
kernel = c.WinDLL('kernel32', use_last_error=True)
kernel.CreateProcessW.argtypes = [w.LPCWSTR, w.LPWSTR, c.c_void_p, c.c_void_p, w.BOOL, w.DWORD,
                                 c.c_void_p, w.LPCWSTR, c.POINTER(Startup), c.POINTER(ProcessInfo)]
kernel.WaitForSingleObject.argtypes = [w.HANDLE, w.DWORD]
kernel.GetExitCodeProcess.argtypes = [w.HANDLE, c.POINTER(w.DWORD)]
kernel.TerminateProcess.argtypes = [w.HANDLE, w.UINT]
kernel.CloseHandle.argtypes = [w.HANDLE]
kernel.GetProcessAffinityMask.argtypes = [w.HANDLE, c.POINTER(c.c_size_t), c.POINTER(c.c_size_t)]
kernel.SetProcessAffinityMask.argtypes = [w.HANDLE, c.c_size_t]
kernel.ResumeThread.argtypes = [w.HANDLE]


def current():
    return user.GetThreadDesktop(threading.get_native_id())


def name():
    buffer = c.create_unicode_buffer(256)
    needed = w.DWORD()
    if not user.GetUserObjectInformationW(current(), 2, buffer, c.sizeof(buffer), c.byref(needed)):
        raise c.WinError(c.get_last_error())
    return buffer.value


class Desktop:
    def __init__(self):
        self.original = current()
        self.name = 'Noir-test-' + uuid.uuid4().hex
        # Read/write objects, create windows/menus and enumerate. No switch right.
        self.handle = user.CreateDesktopW(self.name, None, None, 0, 0xC7, None)
        if not self.handle:
            raise c.WinError(c.get_last_error())
        atexit.register(self.close)
        if not user.SetThreadDesktop(self.handle):
            raise c.WinError(c.get_last_error())
        probe = self.start([sys.executable, __file__, self.name])
        if probe.wait(10) or name() != self.name:
            raise RuntimeError('Desktop isolation failed, refusing to start Noir')

    def start(self, command, env=None):
        startup = Startup(cb=c.sizeof(Startup), desktop=self.name, flags=0x80)
        process = ProcessInfo()
        # CREATE_UNICODE_ENVIRONMENT | CREATE_SUSPENDED. Limit only this
        # driver's own children, before any of their decode workers start.
        flags = subprocess.BELOW_NORMAL_PRIORITY_CLASS | subprocess.CREATE_NO_WINDOW | 0x404
        block = None
        if env is not None:
            env = dict(env, NOIR_TEST_FRAME=self.name)
            block = c.create_unicode_buffer(''.join(f'{k}={v}\0' for k, v in sorted(env.items())))
        line = c.create_unicode_buffer(subprocess.list2cmdline(command))
        if not kernel.CreateProcessW(str(command[0]), line, None, None, False, flags, block, None,
                                     c.byref(startup), c.byref(process)):
            raise c.WinError(c.get_last_error())
        child = Child(process)
        try:
            allowed, system = c.c_size_t(), c.c_size_t()
            if not kernel.GetProcessAffinityMask(process.process, c.byref(allowed), c.byref(system)):
                raise c.WinError(c.get_last_error())
            cores = [1 << i for i in range(allowed.value.bit_length()) if (1 << i) & allowed.value]
            mask = cores[-1] | cores[max(0, len(cores) - 3)]
            if not kernel.SetProcessAffinityMask(process.process, mask):
                raise c.WinError(c.get_last_error())
            if kernel.ResumeThread(process.thread) == -1:
                raise c.WinError(c.get_last_error())
            return child
        except BaseException:
            child.terminate()
            child.wait(5)
            raise
        finally:
            kernel.CloseHandle(process.thread)

    def close(self):
        if user.SetThreadDesktop(self.original):
            user.CloseDesktop(self.handle)


def state(hwnd):
    """Query what actually reached the target without scheduling a repaint."""
    result = c.c_size_t()
    if not user.SendMessageTimeoutW(hwnd, 0x8072, 0, 0, 2, 5000, c.byref(result)):
        raise c.WinError(c.get_last_error())
    if not result.value & 256:
        raise RuntimeError('State queries require a build with --features window-tests')
    return result.value


def capture(hwnd, width, height):
    """Read Noir's render target in memory, never the screen or another window."""
    from PIL import Image
    result = c.c_size_t()
    with mmap.mmap(-1, width * height * 4, tagname=name()) as pixels:
        if not user.SendMessageTimeoutW(hwnd, 0x8071, 0, 0, 2, 5000, c.byref(result)):
            raise c.WinError(c.get_last_error())
        if result.value != (height << 16) | width:
            raise RuntimeError('Isolated capture requires a build with --features window-tests')
        return Image.frombytes('RGB', (width, height), pixels[:], 'raw', 'BGRX')


class Child:
    def __init__(self, process):
        self.pid = process.pid
        self.handle = process.process
        self.returncode = None

    def poll(self):
        try:
            return self.wait(0)
        except subprocess.TimeoutExpired:
            return None

    def wait(self, timeout=None):
        if self.returncode is not None:
            return self.returncode
        result = kernel.WaitForSingleObject(self.handle, -1 if timeout is None else int(timeout * 1000))
        if result == 258:
            raise subprocess.TimeoutExpired('Noir', timeout)
        code = w.DWORD()
        if result or not kernel.GetExitCodeProcess(self.handle, c.byref(code)):
            raise c.WinError(c.get_last_error())
        kernel.CloseHandle(self.handle)
        self.returncode = code.value
        return self.returncode

    def terminate(self):
        if self.poll() is None:
            kernel.TerminateProcess(self.handle, 1)


if __name__ == '__main__':
    sys.exit(int(name() != sys.argv[1]))
