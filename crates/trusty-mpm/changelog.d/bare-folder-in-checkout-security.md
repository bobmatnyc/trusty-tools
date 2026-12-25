Security

- `tm session start`, `tm launch` and `tm connect` refuse a folder inside a checkout that has the layout of a bare git repository, `.base` included, and name the project folder to start in. Before, git could run a program named in the settings of such a folder, under your user account, when a session started there. To update, run `cargo install trusty-mpm --version 2.0.2 --locked`, then restart the `tm` background service, because it can also start sessions
