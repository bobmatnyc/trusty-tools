Documentation
- The `SessionEvent` doc no longer states a variant count (#13100). A new test lists every `SessionEvent` variant by exhaustive match and pins each variant's JSON tag, and a second test round-trips every `ActivityKind` variant through JSON. No runtime behaviour changes.
