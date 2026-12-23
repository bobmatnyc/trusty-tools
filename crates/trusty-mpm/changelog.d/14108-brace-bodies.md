Security

- pm-guard's trust-anchor, PM Bash, delete and main-checkout git rules judge
  the commands inside a body that starts with no separator before it:
  `repeat 2 { … }`, `function f { … }`, `for x (a b) { … }`,
  `if [[ … ]] { … }`, `{ … } always { … }`, their forms with no brace, and the
  action of a `trap`. Before, a trust-anchor write was allowed in a body the
  guard did not read, such as `function f { … }` or `repeat 2 { … }`. A
  command that the PM Bash, delete or main-checkout git rules refuse when it is
  written plainly is now refused inside such a body too: 2.0.0 allowed
  `function f { make all; }`, and 2.0.1 refuses it. Two cases keep their 2.0.0
  verdict: an in-place `sed`, and, in the PM Bash rule, a command that follows
  `do`, `then`, `else` or a `case` pattern (#14112). A write that names a
  protected file inside a body the guard does not recognise is refused too
  (#14108). In the trust-anchor rule, reading a body refuses a write only when
  its destination resolves to a protected file or is a literal path into a
  protected directory; other writes keep their 2.0.0 verdict there (#14112).
