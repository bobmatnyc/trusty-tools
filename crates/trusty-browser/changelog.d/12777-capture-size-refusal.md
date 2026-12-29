Fixed

- A `page_screenshot` refused as `CaptureTooLarge` now names the size of the image (`captured_base64_chars`) and the limit (`limit_base64_chars`), both in base64 characters. The limit is unchanged. Reload the extension to use it (#12777)
