Fixed
- `trusty_architect::hooks::dash_footer_stop` fails permissive when no owner name is configured (`owner_name` / `ARCHITECT_OWNER_NAME` unset or blank): the turn is exempt, nothing is printed, and `Outcome::warning` carries one warning line for the caller's stderr (#12291, owner ruling). Before, the reply was blocked for a missing footer.
