React 18.3.1 UMD production builds, a test fixture for `tests/extension/test_native_values.py` (#14340).

- `react.production.min.js`: from `package/umd/` of the npm tarball react-18.3.1.tgz.
- `react-dom.production.min.js`: from `package/umd/` of the npm tarball react-dom-18.3.1.tgz.
- `LICENSE`: the MIT license both packages ship (the two files are identical).

Both tarballs matched the sha512 integrity the npm registry lists. The tests load these files from
disk; nothing is fetched at test time.
