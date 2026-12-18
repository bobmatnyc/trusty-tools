Fixed
- The Linux glibc 2.17 release builds link again: OS randomness now comes from `getrandom` instead of `getentropy`, which glibc has only from 2.25. An entropy error still fails closed and mints no token (#13675).
- The `trusty-browser-v0.13.0` tag is dead: it has no crates.io publish and no GitHub release. 0.13.1 supersedes it (#13675).
