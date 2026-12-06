---
title: 'Install trusty-tools'
slug: install-trusty-tools
summary: 'Install trusty-tools with one command and confirm that tm and tctl run.'
kind: tutorial
status: draft
order: 1
---

Checked on tm 1.15.0 and tctl (trusty-installer) 0.17.5.

## Before You Start

You need:

- A Mac with Apple Silicon, or Linux on x86_64 or arm64. Intel Macs are not supported by the installer.
- Claude Code (`claude`), `git` and `tmux` on your `PATH`. The installer checks for each one and prints a hint for any it cannot find.
- `cargo` and `uv` on your `PATH`. The installer uses prebuilt binaries first and falls back to `cargo install` when your platform has none.
- `rtk`, which `tm compress` uses. On a Mac, run `brew install rtk`. Without it, `tm` uses a slower built-in compressor.
- Network access to GitHub and crates.io.

Every binary goes to `~/.cargo/bin`, or `$CARGO_HOME/bin` if you set `CARGO_HOME`.

## 1. Run the Installer

```bash
curl -sSf https://raw.githubusercontent.com/bobmatnyc/trusty-tools/main/install.sh | sh
```

The script downloads `trusty-installer`, checks its SHA-256 checksum, offers to add `~/.cargo/bin` to your `PATH`, and then installs the rest of the set: `tm`, the memory and search services, and the Architect's files. Answer `y` when it asks to change your `PATH`. It does not start a session.

What you see

The first lines name your platform, the installer version and the install directory:

```text
Resolving latest trusty-installer release...
Target:      aarch64-apple-darwin
Version:     0.17.5
Install dir: ~/.cargo/bin
```

When every part installs and passes its health check, the run ends with this box:

```text
===================================================================
Installation complete and verified (ensure + stack health passed).

Next step:
  tm architect
The Architect configures the rest.

Docs: https://github.com/bobmatnyc/trusty-tools
===================================================================
```

If a part fails, the box starts with `Installation incomplete` and names the command to retry.

[CONFIRM: the full install was not run end to end. The first three header lines were produced by the installer's own functions on 0.17.5; the final box is quoted from the installer source and the README. A Mac run also prints a Full Disk Access note before the box, not shown here.]

## 2. Open a New Terminal

```bash
exec "$SHELL" -l
```

This starts a fresh login shell, so the `PATH` change from step 1 takes effect.

What you see

```text
(a new prompt, with no output)
```

[CONFIRM: not run, because it depends on the PATH edit a full install makes.]

## 3. Check the Installer Version

```bash
tctl --version
```

`tctl` is the short name for `trusty-installer`. You use it later to upgrade and repair the set.

What you see

```text
trusty-installer 0.17.5
```

## 4. Check the tm Version

```bash
tm --version
```

What you see

```text
trusty-mpm 1.15.0
```

## 5. Check What Is Running

```bash
tctl status
```

`tctl status` lists each installed tool and whether its service is up.

What you see

```text
[CONFIRM: output not captured. This command reads the running services, and the check could not start them.]
```

If a tool shows as missing, run `tctl install` to install the full set again.

Next: [Set up a project](set-up-a-project)
