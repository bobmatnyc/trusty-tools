Security
- The GP-006 trust-anchor guard refuses a write destination whose reading is not finished ([#13033](https://github.com/bobmatnyc/trusty-tools/issues/13033))
- On the Architect's main thread, a write whose destination the guard does not read needs a presence grant, and is refused while a channel taint is live ([#13033](https://github.com/bobmatnyc/trusty-tools/issues/13033))
