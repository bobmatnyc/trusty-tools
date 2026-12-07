---
title: 'Install trusty-tools'
slug: install-trusty-tools
summary: 'Install trusty-tools with one command and confirm that tm and tctl run.'
kind: tutorial
status: draft
order: 1
---

Checked on tm 1.15.0 and tctl (trusty-installer) 0.17.5.

Platform: macOS on Apple Silicon. On macOS, the version checks in steps 3 and 4 were run with the release binaries. The install in steps 1, 2 and 5 has not yet been run on macOS.

## Before You Start

You need:

- A Mac with Apple Silicon. Intel Macs are not supported by the installer.
- `curl`, to fetch the installer.
- Claude Code (`claude`), `git` and `tmux` on your `PATH`. The installer checks for each one and prints a hint for any it cannot find.
- `cargo` and `uv` on your `PATH`.
- `rtk`, which `tm compress` uses. Run `brew install rtk`. Without it, the installer prints a warning and carries on, and `tm` uses a slower built-in compressor.
- Network access to GitHub and crates.io.
- Your normal user account. Run the installer as yourself, not as root. As root, it skips the project `.mcp.json` change and the search-index and memory setup.

[CONFIRM: what `cargo` and `uv` are needed for. A Linux check of installer 0.17.5 did not call either one, and it skipped a component that had no prebuilt binary rather than building it with `cargo`.]

[CONFIRM: `brew install rtk` was not checked on macOS.]

Every binary goes to `~/.cargo/bin`, or `$CARGO_HOME/bin` if you set `CARGO_HOME`.

## 1. Run the Installer

```bash
curl -sSf https://raw.githubusercontent.com/bobmatnyc/trusty-tools/main/install.sh | sh
```

The script downloads `trusty-installer`, checks its SHA-256 checksum, and installs it together with its short name, `tctl`. Then it handles your `PATH` and asks two questions, in this order:

- If a new shell would not find `~/.cargo/bin`, the script adds it for you. With zsh, the macOS default, it writes the line to `~/.zshenv` without asking. With bash, it asks first: answer `y`. If you installed `cargo` with rustup, the directory is usually there already and the script changes nothing.
- It lists the components and asks which to install. Type `all`.
- It reports which required tools it found, then asks you to confirm the list. Answer `y`.

It does not start a session.

What you see

The first lines name your platform (`aarch64-apple-darwin` on Apple Silicon), the installer version and the install directory. With zsh, a line follows saying that `~/.cargo/bin` was added to `PATH` in `~/.zshenv`.

[CONFIRM: the target line and the zsh `PATH` lines come from the installer source. Neither was checked on macOS.]

Then comes the component list. It ends with:

```text
  Enter numbers (e.g. 1,3), 'all', or 'none'/empty to skip.
  Selection: all
```

The installer checks the tools from Before You Start and asks you to confirm. Your version numbers will differ:

```text
info: ✓ claude 2.1.337 found
info: ✓ git 2.47.3 found
info: ✓ tmux 3.5a found
info: ✗ rtk not found (needed for tm compress (falls back to a slower native compressor without it))
Install 10 tool(s): trusty-search, trusty-memory, trusty-analyze, trusty-review, tga, trusty-console, trusty-architect, trusty-summarizer, trusty-mpm, trusty-installer?  [y/N] y
```

[CONFIRM: both blocks above were seen on a Linux check of installer 0.17.5. They await the macOS capture.]

Each component then reports `installed` as it lands, and the installer sets up the services through launchd.

[CONFIRM: the component lines and the service start were not checked on macOS.]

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

[CONFIRM: the box text was seen on a Linux check of installer 0.17.5 and awaits the macOS capture. A Mac run also prints a Full Disk Access note before the box, not checked.]

## 2. Open a New Terminal

```bash
exec "$SHELL" -l
```

This starts a fresh login shell, so the `PATH` change from step 1 takes effect. If the installer did not change your `PATH`, this step changes nothing.

What you see

A new prompt, with no output.

[CONFIRM: seen on a Linux check. Awaits the macOS capture.]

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

A table with one line per tool: its name, its version and its state. After a complete install, the services show as `healthy`, and a `verdict:` line closes the summary.

[CONFIRM: `tctl status` was not run on macOS. The states and the verdict wording await the macOS capture.]

If a tool shows as missing, run `tctl install` to install the full set again.

Next: [All tutorials](/tutorials)
