Fixed
- The PM ledger's size-bar refusal now names the done and answered records that `prune --answered-hours 0` archives now, or says that no record is prunable and names the next step, instead of naming the three largest records whether or not they could be closed; `ledger::writer::show_warning` gives the warning `show` owes once `state.json` is past the 8 KB bar (#12622).
