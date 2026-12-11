Fixed

- The python embedder background retry rounds now grow the readiness-probe budget by one base per attempt up to 8x (240 s at the default 30 s base), instead of reusing the 3x startup cap every round, so a cold start slower than 90 s eventually reaches Ready. A sidecar that never starts still falls back to ort each round ([#12582](https://github.com/bobmatnyc/trusty-tools/issues/12582))
