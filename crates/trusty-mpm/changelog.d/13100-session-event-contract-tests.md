Documentation
- The `SessionEvent` and `StopReason` docs no longer state a variant count (#13100, #13101). A new test lists every `SessionEvent` variant by exhaustive match and pins each variant's JSON tag, a second test round-trips every `ActivityKind` variant through JSON, and a third round-trips every `StopReason` variant. No runtime behaviour changes.
