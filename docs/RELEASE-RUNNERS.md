# Release runners

Release packaging builds Linux x86-64 and cross-builds Linux ARM64 and Windows
x86-64 on Ubuntu 22.04. ARM64 links against the matching Ubuntu GNU sysroot;
Windows keeps its MSVC target and uses cargo-xwin rather than changing ABI.
The actual Linux ARM64 and Windows installers still run on their target OS.

The Apple Silicon binary is built and its installer exercised in the same
macOS job, so a release needs one macOS runner allocation rather than two.
We do not use redistributed Apple SDKs on Linux. Cross-linking alone would
not replace running the installer and executable on macOS.

Archive names, checksum publication, provenance, and the requirement for
installer smoke tests before publishing are unchanged.
