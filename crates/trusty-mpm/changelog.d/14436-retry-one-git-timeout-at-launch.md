Fixed
- A launch outside the managed repos root no longer stops when one `git` call times out while tm works out whose owner policy applies. tm asks git once more. If the second try also fails, the launch is still refused with git's reason while an owner config exists or cannot be ruled out, and the message says a retry was made ([#14436](https://github.com/bobmatnyc/trusty-tools/issues/14436))
