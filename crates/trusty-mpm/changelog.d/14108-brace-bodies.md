Security

- pm-guard's trust-anchor, PM Bash, delete and main-checkout git rules judge
  the commands inside a body that starts with no separator before it:
  `repeat 2 { … }`, `function f { … }`, `for x (a b) { … }`,
  `if [[ … ]] { … }`, `{ … } always { … }`, their forms with no brace, and the
  action of a `trap`. Before, a trust-anchor write was allowed in a body the
  guard did not read, such as `function f { … }` or `repeat 2 { … }`. A
  command that the PM Bash, delete or main-checkout git rules refuse when it is
  written plainly is now refused inside such a body too: 2.0.0 allowed
  `function f { make all; }`, and 2.0.2 refuses it. For git, 2.0.0 already
  refused this in function bodies. The trust-anchor rule now also
  judges the commands in a body whose form the guard does not recognise
  (#14108). pm-guard reads more shell body forms than before; some gaps remain
  (#14112).
