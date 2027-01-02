Fixed

- `trusty-browser check`, and the check at the end of `setup`, call the extension current only when the code that Chrome runs is the one this program installs. Otherwise they ask for **Reload**, then **Connect**, as the popup does; while the broker or the extension folder is an earlier one, they ask for `trusty-browser setup` first. The popup's "Out of date" line now asks for **Connect** after the reload too (#15003)
