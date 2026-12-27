Changed

- pm-guard refuses a relative write in or after a loop body that runs `eval`. It also refuses a relative write or delete after a trap or alias body it does not read as harmless, and anywhere in such a command when that holds a loop or a function body. Use a literal absolute path, or run the write in its own command, which keeps no variable that code set (refs [#13972](https://github.com/bobmatnyc/trusty-tools/issues/13972), [#14108](https://github.com/bobmatnyc/trusty-tools/issues/14108)).
