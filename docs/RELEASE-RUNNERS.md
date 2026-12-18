# Release runners

Release packaging builds Linux x86-64 and cross-builds Linux ARM64 and Windows
x86-64 on Ubuntu 22.04. ARM64 links against the matching Ubuntu GNU sysroot;
Windows keeps its MSVC target and uses cargo-xwin rather than changing ABI.
The actual Linux ARM64 and Windows installers still run on their target OS.

The Apple Silicon binary also builds on Ubuntu, with pinned Zig and cargo-zigbuild
and no Apple SDK. The installer still runs on a native Apple Silicon macOS runner,
which first checks the cross-built binary's signature and runs the executable.
The exact Ubuntu-built v0.6.0 archive was exercised on macOS 15.8.3 in
[the cross-build probe](https://github.com/adhikasp/kelir/actions/runs/50317554836/job/155211531794).

Archive names, checksum publication, provenance, and the requirement for
installer smoke tests before publishing are unchanged.
