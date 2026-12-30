Changed

- Extend the protected field list: fields with the `autocomplete` token `cc-number`, `cc-csc`, `cc-exp`, `cc-exp-month` or `cc-exp-year` are treated like password fields by the tools that read and fill page fields. `page_select` on a protected `<select>` answers `value: null` without `changed`, as `page_type` does for a protected value field. Reload the extension to pick up the change (#14496).
