#!/usr/bin/env python3
"""The DLL closure of Windows executables, without Windows.

Walks the PE import tables of the given executables (and of every DLL it
copies), copies each imported DLL that Windows does not ship from the search
folders into OUT beside them, and fails when one is found nowhere. A
cross-built regina-core links its runtime statically and needs nothing, so
today this checks that it stays that way; a dependency that adds a DLL is
deployed (or refused) here instead of failing on a user's machine.

Usage: deploy.py OUT EXE... [--search DIR]...
"""
import os
import shutil
import struct
import sys

# What every Windows 10 and later has: the system DLLs the Rust standard
# library, tokio, ring and windows-sys import, and the UCRT API sets.
SYSTEM = {
    "advapi32.dll", "bcrypt.dll", "bcryptprimitives.dll", "comctl32.dll", "crypt32.dll", "dbghelp.dll",
    "gdi32.dll", "iphlpapi.dll", "kernel32.dll", "kernelbase.dll", "msvcrt.dll", "ncrypt.dll", "ntdll.dll",
    "ole32.dll", "oleaut32.dll", "secur32.dll", "shell32.dll", "shlwapi.dll", "ucrtbase.dll", "user32.dll",
    "userenv.dll", "version.dll", "winmm.dll", "ws2_32.dll",
}


def is_system(name):
    n = name.lower()
    return n in SYSTEM or n.startswith("api-ms-win-") or n.startswith("ext-ms-win-")


def imports(path):
    """The DLL names in a PE file's import table (and its delay-load table)."""
    with open(path, "rb") as f:
        data = f.read()
    if data[:2] != b"MZ":
        raise ValueError(f"{path}: not a PE file")
    pe = struct.unpack_from("<I", data, 0x3C)[0]
    if data[pe:pe + 4] != b"PE\0\0":
        raise ValueError(f"{path}: not a PE file")
    nsec = struct.unpack_from("<H", data, pe + 6)[0]
    opt_size = struct.unpack_from("<H", data, pe + 20)[0]
    opt = pe + 24
    magic = struct.unpack_from("<H", data, opt)[0]
    dirs = opt + (112 if magic == 0x20B else 96)
    sections = []
    for i in range(nsec):
        s = opt + opt_size + 40 * i
        vsize, va, rsize, raw = struct.unpack_from("<IIII", data, s + 8)
        sections.append((va, max(vsize, rsize), raw))

    def off(rva):
        for va, size, raw in sections:
            if va <= rva < va + size:
                return rva - va + raw
        raise ValueError(f"{path}: RVA {rva:#x} is in no section")

    def cstr(rva):
        o = off(rva)
        return data[o:data.index(b"\0", o)].decode("ascii", "replace")

    names = []
    # Directory 1: imports, 20-byte descriptors, name RVA at +12.
    # Directory 13: delay imports, 32-byte descriptors, name RVA at +4.
    for index, size, at in ((1, 20, 12), (13, 32, 4)):
        rva, _ = struct.unpack_from("<II", data, dirs + 8 * index)
        if rva == 0:
            continue
        o = off(rva)
        while True:
            desc = data[o:o + size]
            if len(desc) < size or desc == b"\0" * size:
                break
            names.append(cstr(struct.unpack_from("<I", desc, at)[0]))
            o += size
    return names


def main(argv):
    search, rest = [], []
    i = 0
    while i < len(argv):
        if argv[i] == "--search":
            search.append(argv[i + 1])
            i += 2
        else:
            rest.append(argv[i])
            i += 1
    if len(rest) < 2:
        print(__doc__, file=sys.stderr)
        return 64
    out, exes = rest[0], rest[1:]
    os.makedirs(out, exist_ok=True)
    queue, seen, copied, missing = list(exes), set(), [], []
    while queue:
        cur = queue.pop()
        for dll in imports(cur):
            key = dll.lower()
            if key in seen or is_system(dll):
                continue
            seen.add(key)
            src = next((os.path.join(d, f) for d in search for f in os.listdir(d) if f.lower() == key), None)
            if src is None:
                missing.append(f"{dll} (imported by {os.path.basename(cur)})")
                continue
            dst = os.path.join(out, os.path.basename(src))
            shutil.copy2(src, dst)
            copied.append(os.path.basename(src))
            queue.append(dst)
    for e in exes:
        print(f"{os.path.basename(e)}: imports {', '.join(sorted(set(n.lower() for n in imports(e))))}")
    if missing:
        print("not a Windows system DLL and not found to deploy: " + "; ".join(missing), file=sys.stderr)
        return 1
    print(f"deployed {len(copied)} DLL(s){': ' + ', '.join(copied) if copied else ' (only Windows system DLLs are imported)'}")
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
