Fixed

- When several documents have the title a `ta ask` request names, the assistant lists each one by its path and asks which one is meant; the model does not run, so none is opened or changed. Before, the first match was taken without a word. A path given with the title picks that document, and copies that stand for one source file are no tie. On a scheduled or event turn, where nobody can answer, the reply is kept and names every match. A title that fits one document works as before ([#14319](https://github.com/bobmatnyc/trusty-tools/issues/14319))
