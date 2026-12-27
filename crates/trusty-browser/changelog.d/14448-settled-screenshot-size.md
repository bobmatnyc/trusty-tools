Fixed

- The first `page_click_at` or `page_type_at` after the first `page_screenshot` is no longer refused `StaleCapture` because Chrome's debugging bar made the page lower. After its own debugger attach, a screenshot waits until the page size holds, at most 0.8 s, and a coordinate action whose page size differs waits the same way before it compares. A real size change is still refused. Reload the extension to use it (#14448)
