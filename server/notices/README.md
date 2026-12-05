# Notices shipped with regina-core

`scripts/server-notices.sh` writes `server/THIRD-PARTY-NOTICES` from these
texts and every registry package in `server/Cargo.lock` (target-specific and
build dependencies included), reading the LICENSE/COPYING/NOTICE files from
Cargo's downloaded sources. `--check` fails when the file is out of date. The
release tarball and the Arch packages ship it beside `LICENSE`.

Texts for what Cargo does not list are checked in, so regenerating does not
depend on a licence server:

- `ghostty.txt`: Ghostty's MIT licence, identical at the `shared/vendor/ghostty`
  pin (`291fd050b9e9c293c8adb6a140742649b7e42d3a`).
- `simdutf.txt`, `highway.txt`, `wuffs.txt`: the libraries built into
  libghostty-vt, at the versions that Ghostty pin selects (`pkg/*/build.zig.zon`).
- `uucode*.txt`: [uucode at 9d55524551411b493cca41ca06363625d90aff1e](https://github.com/jacobsandlund/uucode/tree/9d55524551411b493cca41ca06363625d90aff1e),
  its `LICENSE.md` and both files in `licenses/` (the Unicode tables and the
  Hoehrmann UTF-8 decoder), imported by libghostty-vt.
- `zig.txt`: Zig 0.16.0's compiler_rt, linked into libghostty-vt.
- `musl.txt`: [musl v1.2.5 COPYRIGHT](https://github.com/ifduyue/musl/blob/v1.2.5/COPYRIGHT),
  the libc Rust's `x86_64-unknown-linux-musl` target links statically into the
  Linux release binary.
- `lua.txt`: the notice at the end of Lua 5.4.8's `lua.h`, as vendored by the
  `lua-src` crate (550.0.0) that `mlua` builds into `rgn script`.
- `rust.txt`: the Rust standard library and compiler runtime
  (`COPYRIGHT-library.html` as plain text, then compiler-builtins' `LICENSE.txt`),
  which `Cargo.lock` does not list.
- `crates/<name>-<version>.txt`: stand-ins for registry packages that ship no
  licence file: `mlua-sys` (the MIT `LICENSE` of `mlua` 0.11.6, the same
  repository), `asn1-rs-impl` (the licence files of `asn1-rs` 0.7.2, the same
  repository), `qrcodegen` (the MIT header of its `src/lib.rs`) and `r-efi`.

When Ghostty, Rust, Zig, Lua or the release targets change, review this list
and refresh the affected texts before regenerating. A new crate with no licence
file makes the script fail until a reviewed stand-in is added here.
