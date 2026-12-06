---
title: 'Install trusty-tools'
slug: install-trusty-tools
summary: 'Install trusty-tools with one command and confirm that tm and tctl run.'
kind: tutorial
status: draft
order: 1
---

Checked on tm 1.15.0 and tctl (trusty-installer) 0.17.5.

Platform checked: Debian 13 on x86_64, in a clean container, run as a normal user. Not yet checked on macOS.

## Before You Start

You need:

- A Mac with Apple Silicon, or Linux on x86_64 or arm64. Intel Macs are not supported by the installer.
- `curl`, to fetch the installer. Some minimal Linux installs ship without it.
- Claude Code (`claude`), `git` and `tmux` on your `PATH`. The installer checks for each one and prints a hint for any it cannot find.
- `cargo` and `uv` on your `PATH`.
- `rtk`, which `tm compress` uses. On a Mac, run `brew install rtk`. Without it, the installer prints a warning and carries on, and `tm` uses a slower built-in compressor.
- Network access to GitHub and crates.io.
- Your normal user account. Run the installer as yourself, not as root. As root, it skips the project `.mcp.json` change and the search-index and memory setup.

[CONFIRM: what `cargo` and `uv` are needed for. The Linux run did not call either one. trusty-summarizer has no prebuilt binary for Linux x86_64, and the installer skipped it rather than building it with `cargo`.]

[CONFIRM: how to install `rtk` on Linux. The installer prints `brew install rtk` there too. `brew install rtk` was not checked on macOS.]

Every binary goes to `~/.cargo/bin`, or `$CARGO_HOME/bin` if you set `CARGO_HOME`.

## 1. Run the Installer

```bash
curl -sSf https://raw.githubusercontent.com/bobmatnyc/trusty-tools/main/install.sh | sh
```

The script downloads `trusty-installer`, checks its SHA-256 checksum, and installs it together with its short name, `tctl`. It then asks up to three questions:

- If `~/.cargo/bin` is not on your `PATH`, it offers to add it to your shell files. Answer `y`. If you installed `cargo` with rustup, the directory is already on your `PATH` and the script does not ask.
- It lists the components and asks which to install. Type `all`.
- It reports which required tools it found, then asks you to confirm the list. Answer `y`.

It does not start a session.

What you see

The first lines name your platform, the installer version and the install directory:

```text
Resolving latest trusty-installer release...
Target:      x86_64-unknown-linux-gnu
Version:     0.17.5
Install dir: ~/.cargo/bin
```

On a Mac with Apple Silicon, the target reads `aarch64-apple-darwin`.

[CONFIRM: the Apple Silicon target line comes from the installer source. It was not checked on macOS.]

If `~/.cargo/bin` is not on your `PATH`, the next question is about your shell files:

```text
Add ~/.cargo/bin to your PATH in ~/.bashrc and ~/.bash_profile? [y/N] y
Added ~/.cargo/bin to PATH in ~/.bashrc and ~/.bash_profile. Open a new terminal, or run:
```

Then comes the component list. It ends with:

```text
  Enter numbers (e.g. 1,3), 'all', or 'none'/empty to skip.
  Selection: all
```

The installer checks the tools from Before You Start and asks you to confirm:

```text
info: ✓ claude 2.1.337 found
info: ✓ git 2.47.3 found
info: ✓ tmux 3.5a found
info: ✗ rtk not found (needed for tm compress (falls back to a slower native compressor without it))
Install 10 tool(s): trusty-search, trusty-memory, trusty-analyze, trusty-review, tga, trusty-console, trusty-architect, trusty-summarizer, trusty-mpm, trusty-installer?  [y/N] y
```

Each component reports as it lands:

```text
  ✓ trusty-search      installed
  ✓ trusty-memory      installed
  ✓ trusty-analyze     installed
  ✓ trusty-review      installed
  ✓ tga                installed
  ✓ trusty-console     installed
  ✓ trusty-architect   installed
  - trusty-summarizer  skipped (no prebuilt for this platform)
  ✓ trusty-mpm         installed
  ✓ trusty-installer   installed
```

On Linux, the installer does not start the background services. It sets them up through launchd, which only macOS has, and prints `service bootstrap skipped (launchd is macOS-only)` for each one. The check at the end finds them down, and the run ends with this box:

```text
tctl install — verify
  ensure               FAILED
  trusty-search        down (not loaded)
  trusty-memory        down (not loaded)
  trusty-analyze       down
  trusty-review        healthy
  trusty-console       down (optional, not loaded)
  trusty-mpm           down
verify: NOT VERIFIED
===================================================================
Installation incomplete: 'trusty-installer install' exited with status 2.
```

The binaries are in place even so, and steps 2 to 5 run.

[CONFIRM: what a Linux reader runs to start the services. The installer names a systemd unit for the trusty-mpm supervisor at a path inside the source repository. This run used a container without systemd. The skip message names launchd, so a Linux machine with systemd most likely shows the same result, but that was not checked.]

On a Mac, the installer sets up the services through launchd. When every part installs and passes its health check, the run ends with this box:

```text
===================================================================
Installation complete and verified (ensure + stack health passed).

Next step:
  tm architect
The Architect configures the rest.

Docs: https://github.com/bobmatnyc/trusty-tools
===================================================================
```

[CONFIRM: the full install was not run on macOS. The box text above is real output from installer 0.17.5 on Linux, printed when no components were selected. A Mac run also prints a Full Disk Access note before the box. Neither the note nor a complete Mac install was checked.]

## 2. Open a New Terminal

```bash
exec "$SHELL" -l
```

This starts a fresh login shell, so the `PATH` change from step 1 takes effect. If the installer did not ask to change your `PATH`, this step changes nothing.

What you see

```text
(a new prompt, with no output)
```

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

`tctl status` lists each installed tool, its version, and whether its service is up.

What you see

On Linux, the services from step 1 are still down, and the summary ends `degraded`:

```text
tctl status — stack summary
  trusty-search      1.2.0        down
  trusty-memory      1.1.2        down
  trusty-analyze     0.13.1       down
  trusty-review      0.42.2       healthy
  tga                10.13.0      n/a
  trusty-events      (absent)     not_installed
  trusty-console     0.14.2       down
  trusty-architect   0.4.7        n/a
  trusty-summarizer  (absent)     not_installed
  trusty-mpm         1.15.0       down
  trusty-installer   0.17.5       n/a
verdict: degraded (exit 2)
```

[CONFIRM: `tctl status` was not run on macOS, where the services should show as up.]

If a tool shows as missing, run `tctl install` to install the full set again.

Next: [All tutorials](/tutorials)
