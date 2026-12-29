Breaking
- The public enum `tui::home::state::View` gets the variant `Savings`, and the public struct `tui::home::state::HomeState` gets the field `savings`. Nothing outside trusty-mpm uses them; an external exhaustive `match` or struct literal must add them ([#11038](https://github.com/bobmatnyc/trusty-tools/issues/11038))
