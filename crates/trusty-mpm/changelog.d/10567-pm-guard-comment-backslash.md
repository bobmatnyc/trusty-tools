Fixed
- `tm hook --pm-guard` no longer refuses a script whose comment line ends in `\` followed by another comment line, such as `bash scripts/package_content.sh` (#10567 P4). A `\` outside a comment that bash joins to a following `#` line is still refused.
