Fixed

- `ta ask` no longer says "no file … exists" for a file saved in an earlier turn when a re-save of the same text is refused as already saved: the `media/<kind>/<doc-id>.md` path the refusal names keeps its citation, and the reply is not replaced by "No document in my OKG matched that" after a search that found nothing. A cited path that no refusal or save names and that is not in the knowledge base still gets the note ([#12831](https://github.com/bobmatnyc/trusty-tools/issues/12831)).
