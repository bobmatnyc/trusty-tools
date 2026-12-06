Documentation
- The docs.rs build no longer fails on intra-doc links to feature-gated items (`update`, `mpm_rpc`, `search_index`, `uds`, the `crate-config` workspace-layout resolvers, `init_tracing_with_buffer_and_capture`). These links now name the item and its feature as plain code, so the default-feature docs.rs build resolves every link (#11455).
