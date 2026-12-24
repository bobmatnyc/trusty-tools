Performance
- The daemon's disk-size index holds each cached directory's full path once: a cached entry lists its child directories by name instead of by a second full path, and one refresh shares one path allocation per directory across its walk bookkeeping (stack, visit order, seen-set) and the cached key ([#13915](https://github.com/bobmatnyc/trusty-tools/issues/13915))
