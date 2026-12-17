Fixed
- The GP-006 trust-anchor guard no longer refuses a write to `"${D:?}/x"`, `"${D:?msg}/x"`, `"${D:-word}/x"` or `"${D-word}/x"` that the plain `"${D}/x"` form passes; a default word is judged as its own write, so one naming a trust anchor is still refused ([#13033](https://github.com/bobmatnyc/trusty-tools/issues/13033))
- A `for f in "$@"` (or `$*`, `$1`..`$9`, `${N}`) loop value is now an unknown variable, not the literal text `$@`, so `: > "$t/$f"` inside it gets the verdict a plain `$f` gets ([#13033](https://github.com/bobmatnyc/trusty-tools/issues/13033))
