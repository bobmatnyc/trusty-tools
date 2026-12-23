Security

- pm-guard's trust-anchor, PM Bash, delete and main-checkout git rules judge
  the commands inside a body that starts with no separator before it:
  `repeat 2 { … }`, `for x (a b) { … }`, `if [[ … ]] { … }`,
  `{ … } always { … }`, `f() { … }`, their forms with no brace, and the action
  of a `trap`. Before, a trust-anchor write there was allowed. A write that
  names a protected file inside a body the guard does not recognise is refused
  too (#14108).
