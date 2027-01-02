Fixed

- `trusty-browser check`, and the check at the end of `setup`, call the extension current only when the code that Chrome runs is the one this program installs, and otherwise name the same step as the popup. When the service is older than the extension, the popup asks for `trusty-browser setup` and not for a reload (#15003)
