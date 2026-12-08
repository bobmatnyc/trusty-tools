# trusty-okf

Builds and maintains OKF (Open Knowledge Format) bundles: format, profiles, bundle operations, the build pipeline and import.

Set it up and configure it through the Architect: run the installer, then `tm architect`.

## What it contains

A library that is network-free at its core and takes a bundle root for every
entry point, plus the `trusty-okf` command line, a thin shell over the library.
The `feed` and `retrieve` modules sit behind the `search-feed` cargo feature,
and the extraction-worker client behind `extract-worker`. Authenticated
acquisition runs in a separate program; see
[trusty-connectors](../trusty-connectors).

## Status

Version 0.1.0, not published to crates.io (`publish = false`).
