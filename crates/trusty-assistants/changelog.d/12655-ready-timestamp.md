Added

- The ask daemon writes ``ask daemon `<id>`: ready at <epoch ms> ms as pid <pid>`` to its instance log when it prints `ready`, so a live check can time the first ask against daemon readiness. The stdout `ready` line is unchanged (#12655).
