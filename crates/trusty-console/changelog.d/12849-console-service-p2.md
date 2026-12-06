Fixed

- `trusty-console service install` over an existing plist keeps that plist's `ProgramArguments` from `serve` on, so hand-set arguments such as `serve --tailscale --http 127.0.0.1:7788` survive a reinstall; a plist whose arguments it cannot read is refused rather than overwritten with the default (#12849)
