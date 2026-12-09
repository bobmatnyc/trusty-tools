Fixed
- `tm doctor` now kills a hung `tmux show-options` child of the `tmux_options` row and a hung `ps` child of the `session_names` row at the probe budget. Before, the row was abandoned at its budget but the child kept running after `tm doctor` returned. `tm paths set` and the pm-guard pane listing pass the tmux binary to the shared bounded tmux runner; their behaviour is unchanged (#12689).
