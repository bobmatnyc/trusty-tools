Fixed

- `ta plan install-agent` and `ta runner install-agent` keep the environment
  variables already in the launch agent file that the installer does not own,
  and print their names, never their values; a reinstall used to drop them
  without a message. `HOME`, `PATH`, `TA_ASSISTANTS_DIR`,
  `TRUSTY_DATA_DIR_OVERRIDE` and `TRUSTY_MPM_SOCKET` still follow the install.
  An existing file that cannot be read or parsed, whose environment block is
  not names with strings, or that is a symbolic link stops the install before
  anything is written or loaded, with a message that names the file. A replaced
  file keeps its permissions, less write access for group and others. A kept
  variable whose name says it is a credential gets a warning that names it and
  `tm doctor --fix-launchd-secrets`
  ([#13389](https://github.com/bobmatnyc/trusty-tools/issues/13389)).
