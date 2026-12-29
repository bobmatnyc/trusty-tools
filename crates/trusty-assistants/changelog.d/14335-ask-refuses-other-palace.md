Security

- An ask now refuses to read, save, list or forget memory when another assistant's home is bound to the same memory palace, also when that home has no agent config. It refuses too when the memory binding of another assistant cannot be known; the log then names that assistant and the fault. The rest of the ask still works ([#14335](https://github.com/bobmatnyc/trusty-tools/issues/14335)).
- A home with a fault outside its memory settings, a stored memory binding that disagrees with its configuration, or one copied from another assistant no longer stops `ta settings memory` for every other assistant ([#14335](https://github.com/bobmatnyc/trusty-tools/issues/14335)).
