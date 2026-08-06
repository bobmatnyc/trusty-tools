Changed

- The four local `CARGO_HOME` → `~/.cargo/bin` resolvers in `sign`, `install`,
  `self_update`, and `upgrade` now all delegate to
  `trusty_common::update::canonical_bin_dir`. One behavioural consequence:
  `self_update::cargo_install_dir` used to return the relative path `bin` when
  `CARGO_HOME` was set but empty; the shared resolver treats empty as unset. No
  binary changes destination — that is #4964 Phase 3 (#4964)
